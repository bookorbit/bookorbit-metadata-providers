use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use reqwest::header::{HeaderMap, ACCEPT, AUTHORIZATION};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use tokio::sync::Semaphore;

/// A gallery answer lists every page; the longest run to a few hundred KB.
const MAX_BODY_BYTES: usize = 4 << 20;
/// Longer than this in the queue and the caller is told to come back later instead.
const MAX_QUEUE_WAIT: Duration = Duration::from_secs(15);
/// nhentai counts its limits per minute.
const WINDOW: Duration = Duration::from_secs(60);
/// The tags endpoint takes at most 100 ids a call.
const TAGS_PER_CALL: usize = 100;
/// Tags are renamed rarely; a day-old name is good enough, and the cache cannot grow for ever.
const TAG_CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const TAG_CACHE_MAX: usize = 50_000;
/// The CDN host list changes rarely, but the docs say not to hard-code it.
const CDN_TTL: Duration = Duration::from_secs(6 * 60 * 60);
const CDN_RETRY: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub enum UpstreamError {
    NotFound,
    RateLimited { retry_after_seconds: u64 },
    Failed(String),
}

/// The endpoint families nhentai limits separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bucket {
    Search,
    Gallery,
    Tags,
}

impl Bucket {
    fn index(self) -> usize {
        match self {
            Bucket::Search => 0,
            Bucket::Gallery => 1,
            Bucket::Tags => 2,
        }
    }
}

/// Requests a minute per endpoint family (0 = unlimited) and the gap between any two requests.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub search_per_minute: usize,
    pub gallery_per_minute: usize,
    pub tags_per_minute: usize,
    pub min_interval: Duration,
}

impl Limits {
    fn per_minute(&self, bucket: Bucket) -> usize {
        match bucket {
            Bucket::Search => self.search_per_minute,
            Bucket::Gallery => self.gallery_per_minute,
            Bucket::Tags => self.tags_per_minute,
        }
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct Tag {
    pub id: u64,
    /// `tag`, `category`, `language`, `artist`, `group`, `parody` or `character`.
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    /// How many galleries carry the tag.
    pub count: u64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Title {
    pub english: Option<String>,
    pub japanese: Option<String>,
    /// The English title without nhentai's bracketed event, circle, parody and language notes.
    pub pretty: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Image {
    pub path: String,
}

/// The part of `GET /api/v2/galleries/{id}` the provider reads.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Gallery {
    pub id: u64,
    pub media_id: String,
    pub title: Title,
    pub cover: Option<Image>,
    /// Unix seconds.
    pub upload_date: i64,
    pub tags: Vec<Tag>,
    pub num_pages: i64,
    pub pages: Vec<Image>,
}

/// One gallery in a search answer: tags come as ids only, and there is no upload date.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct SearchHit {
    pub id: u64,
    pub media_id: String,
    pub english_title: Option<String>,
    pub japanese_title: Option<String>,
    pub thumbnail: String,
    pub num_pages: i64,
    pub tag_ids: Vec<u64>,
}

#[derive(Deserialize)]
struct SearchPage {
    #[serde(default)]
    result: Vec<SearchHit>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct Cdn {
    pub image_servers: Vec<String>,
    pub thumb_servers: Vec<String>,
}

impl Cdn {
    /// The URL of a media path. Each gallery keeps to one host, spread across the list.
    pub fn image(&self, media_id: &str, path: &str) -> String {
        url_on(&self.image_servers, media_id, path)
    }

    pub fn thumb(&self, media_id: &str, path: &str) -> String {
        url_on(&self.thumb_servers, media_id, path)
    }
}

fn url_on(servers: &[String], media_id: &str, path: &str) -> String {
    let path = path.trim_start_matches('/');
    if servers.is_empty() || path.is_empty() {
        return String::new();
    }
    let pick = media_id.parse::<usize>().unwrap_or_default() % servers.len();
    format!("{}/{path}", servers[pick].trim_end_matches('/'))
}

pub struct Client {
    base: String,
    api_key: Option<String>,
    http: reqwest::Client,
    gate: Gate,
    tags: Mutex<TagCache>,
    cdn: Mutex<CdnCache>,
}

struct TagCache {
    filled: Instant,
    tags: HashMap<u64, Tag>,
}

#[derive(Default)]
struct CdnCache {
    config: Option<(Instant, Cdn)>,
    failed: Option<Instant>,
}

impl Client {
    pub fn new(base: &str, user_agent: &str, api_key: Option<String>, limits: Limits) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::limited(3))
            .user_agent(user_agent)
            .build()
            .expect("could not build the HTTP client");
        Self {
            base: base.trim_end_matches('/').to_string(),
            api_key,
            http,
            gate: Gate::new(limits),
            tags: Mutex::new(TagCache {
                filled: Instant::now(),
                tags: HashMap::new(),
            }),
            cdn: Mutex::new(CdnCache::default()),
        }
    }

    /// The first page of nhentai's search, most favourited first.
    pub async fn search(&self, query: &str) -> Result<Vec<SearchHit>, UpstreamError> {
        let page: SearchPage = self
            .get(
                Some(Bucket::Search),
                "/api/v2/search",
                &[("query", query), ("sort", "popular"), ("page", "1")],
            )
            .await?;
        Ok(page.result)
    }

    pub async fn gallery(&self, id: u64) -> Result<Gallery, UpstreamError> {
        self.get(
            Some(Bucket::Gallery),
            &format!("/api/v2/galleries/{id}"),
            &[],
        )
        .await
    }

    /// The tags behind a search answer's ids, from the cache where it can.
    pub async fn tags(&self, ids: &[u64]) -> Result<HashMap<u64, Tag>, UpstreamError> {
        let missing: Vec<u64> = {
            let mut cache = self.tags.lock().expect("tag cache lock poisoned");
            if cache.filled.elapsed() > TAG_CACHE_TTL || cache.tags.len() > TAG_CACHE_MAX {
                cache.tags.clear();
                cache.filled = Instant::now();
            }
            let mut missing: Vec<u64> = ids
                .iter()
                .copied()
                .filter(|id| !cache.tags.contains_key(id))
                .collect();
            missing.sort_unstable();
            missing.dedup();
            missing
        };
        for chunk in missing.chunks(TAGS_PER_CALL) {
            let ids = chunk
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let found: Vec<Tag> = self
                .get(Some(Bucket::Tags), "/api/v2/tags/ids", &[("ids", &ids)])
                .await?;
            let mut cache = self.tags.lock().expect("tag cache lock poisoned");
            for tag in found {
                cache.tags.insert(tag.id, tag);
            }
        }
        let cache = self.tags.lock().expect("tag cache lock poisoned");
        Ok(ids
            .iter()
            .filter_map(|id| cache.tags.get(id).map(|tag| (*id, tag.clone())))
            .collect())
    }

    /// The media hosts. A failure costs the covers only, so it is not an error; a stale list is
    /// better than none.
    pub async fn cdn(&self) -> Option<Cdn> {
        let stale = {
            let cache = self.cdn.lock().expect("cdn cache lock poisoned");
            match &cache.config {
                Some((at, cdn)) if at.elapsed() < CDN_TTL => return Some(cdn.clone()),
                _ => {}
            }
            let stale = cache.config.as_ref().map(|(_, cdn)| cdn.clone());
            if cache.failed.is_some_and(|at| at.elapsed() < CDN_RETRY) {
                return stale;
            }
            stale
        };
        match self.get::<Cdn>(None, "/api/v2/cdn", &[]).await {
            Ok(cdn) => {
                let mut cache = self.cdn.lock().expect("cdn cache lock poisoned");
                cache.config = Some((Instant::now(), cdn.clone()));
                cache.failed = None;
                Some(cdn)
            }
            Err(err) => {
                eprintln!("[upstream] [fail] error={err:?} - nhentai CDN list unavailable");
                self.cdn.lock().expect("cdn cache lock poisoned").failed = Some(Instant::now());
                stale
            }
        }
    }

    async fn get<T: DeserializeOwned>(
        &self,
        bucket: Option<Bucket>,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, UpstreamError> {
        let start = self.gate.reserve(bucket)?;
        tokio::time::sleep_until(tokio::time::Instant::from_std(start)).await;
        let _in_flight = self
            .gate
            .in_flight
            .acquire()
            .await
            .map_err(|error| UpstreamError::Failed(error.to_string()))?;

        let mut req = self
            .http
            .get(format!("{}{path}", self.base))
            .query(query)
            .header(ACCEPT, "application/json");
        if let Some(key) = &self.api_key {
            req = req.header(AUTHORIZATION, format!("Key {key}"));
        }
        let failed = |error: reqwest::Error| UpstreamError::Failed(describe(&error));
        let mut res = req.send().await.map_err(failed)?;

        let status = res.status().as_u16();
        if is_challenge(status, res.headers()) {
            // A bot check, not an answer. This provider does not try to get past it.
            return Err(UpstreamError::Failed(format!(
                "nhentai answered {status} with a Cloudflare challenge"
            )));
        }
        match status {
            404 => return Err(UpstreamError::NotFound),
            429 => {
                let retry_after_seconds = retry_after(res.headers());
                if let Some(bucket) = bucket {
                    self.gate
                        .hold(bucket, Duration::from_secs(retry_after_seconds));
                }
                return Err(UpstreamError::RateLimited {
                    retry_after_seconds,
                });
            }
            200..=299 => {}
            status => return Err(UpstreamError::Failed(format!("nhentai answered {status}"))),
        }

        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(failed)? {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(UpstreamError::Failed("nhentai answer too large".into()));
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body)
            .map_err(|error| UpstreamError::Failed(format!("nhentai answer unreadable: {error}")))
    }
}

/// An error with its causes, since reqwest's own message leaves out why a request failed.
fn describe(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

/// Cloudflare's bot check: a 403 page, or any answer it marks as a challenge.
pub fn is_challenge(status: u16, headers: &HeaderMap) -> bool {
    status == 403
        || headers
            .get("cf-mitigated")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case("challenge"))
}

fn retry_after(headers: &HeaderMap) -> u64 {
    headers
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .unwrap_or(60)
}

/// One request in flight, starts at least `min_interval` apart, and no more requests to an
/// endpoint family in any minute than nhentai allows. Slots are booked ahead, so a caller learns
/// at once whether its turn is too far off.
struct Gate {
    limits: Limits,
    in_flight: Semaphore,
    state: Mutex<GateState>,
}

struct GateState {
    next: Instant,
    /// Booked start times per bucket, oldest first.
    starts: [VecDeque<Instant>; 3],
    /// Set when nhentai answered 429: nothing more goes to that bucket before then.
    held_until: [Option<Instant>; 3],
}

impl Gate {
    fn new(limits: Limits) -> Self {
        Self {
            limits,
            in_flight: Semaphore::new(1),
            state: Mutex::new(GateState {
                next: Instant::now(),
                starts: Default::default(),
                held_until: [None; 3],
            }),
        }
    }

    fn reserve(&self, bucket: Option<Bucket>) -> Result<Instant, UpstreamError> {
        let now = Instant::now();
        let mut state = self.state.lock().expect("gate lock poisoned");
        let mut start = state.next.max(now);
        if let Some(bucket) = bucket {
            let index = bucket.index();
            if let Some(until) = state.held_until[index] {
                start = start.max(until);
            }
            let per_minute = self.limits.per_minute(bucket);
            let starts = &mut state.starts[index];
            while starts.front().is_some_and(|at| *at + WINDOW <= now) {
                starts.pop_front();
            }
            if per_minute > 0 && starts.len() >= per_minute {
                start = start.max(starts[starts.len() - per_minute] + WINDOW);
            }
        }
        let wait = start - now;
        if wait > MAX_QUEUE_WAIT {
            return Err(UpstreamError::RateLimited {
                retry_after_seconds: wait.as_secs_f64().ceil() as u64,
            });
        }
        if let Some(bucket) = bucket {
            state.starts[bucket.index()].push_back(start);
        }
        state.next = start + self.limits.min_interval;
        Ok(start)
    }

    fn hold(&self, bucket: Bucket, for_: Duration) {
        let mut state = self.state.lock().expect("gate lock poisoned");
        state.held_until[bucket.index()] = Some(Instant::now() + for_);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(search: usize) -> Limits {
        Limits {
            search_per_minute: search,
            gallery_per_minute: 0,
            tags_per_minute: 0,
            min_interval: Duration::ZERO,
        }
    }

    #[test]
    fn gate_books_a_minute_ahead_and_refuses_a_long_wait() {
        let gate = Gate::new(limits(2));
        let now = Instant::now();
        assert!(gate.reserve(Some(Bucket::Search)).unwrap() <= now + Duration::from_millis(50));
        assert!(gate.reserve(Some(Bucket::Search)).unwrap() <= now + Duration::from_millis(50));
        match gate.reserve(Some(Bucket::Search)) {
            Err(UpstreamError::RateLimited {
                retry_after_seconds,
            }) => assert!((59..=60).contains(&retry_after_seconds)),
            other => panic!("expected a refusal, got {other:?}"),
        }
        // Other endpoint families have their own allowance.
        assert!(gate.reserve(Some(Bucket::Gallery)).is_ok());
    }

    #[test]
    fn gate_spaces_requests_by_the_minimum_interval() {
        let gate = Gate::new(Limits {
            min_interval: Duration::from_secs(1),
            ..limits(0)
        });
        let first = gate.reserve(Some(Bucket::Gallery)).unwrap();
        let second = gate.reserve(None).unwrap();
        assert_eq!(second - first, Duration::from_secs(1));
    }

    #[test]
    fn gate_holds_a_bucket_after_a_429() {
        let gate = Gate::new(limits(0));
        gate.hold(Bucket::Search, Duration::from_secs(60));
        assert!(matches!(
            gate.reserve(Some(Bucket::Search)),
            Err(UpstreamError::RateLimited { .. })
        ));
        assert!(gate.reserve(Some(Bucket::Tags)).is_ok());
    }

    #[test]
    fn media_urls_keep_a_gallery_on_one_host() {
        let cdn: Cdn = serde_json::from_str(include_str!("../testdata/cdn.json")).unwrap();
        assert_eq!(
            cdn.thumb("1789889", "galleries/1789889/thumb.jpg"),
            "https://t2.nhentai.net/galleries/1789889/thumb.jpg"
        );
        assert_eq!(
            cdn.image("1789889", "galleries/1789889/1.jpg"),
            "https://i2.nhentai.net/galleries/1789889/1.jpg"
        );
        assert_eq!(cdn.thumb("1789889", ""), "");
        assert_eq!(Cdn::default().thumb("1", "galleries/1/thumb.jpg"), "");
    }
}
