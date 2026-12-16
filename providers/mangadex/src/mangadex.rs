use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::de::{DeserializeOwned, Deserializer};
use serde::Deserialize;
use tokio::sync::{Semaphore, SemaphorePermit};

/// A search answer carries each series' author and cover records, about 5 KB a series.
const MAX_BODY_BYTES: usize = 8 << 20;

/// Longer than this in the queue and the caller is told to come back later instead.
const MAX_QUEUE_WAIT: Duration = Duration::from_secs(15);

/// MangaDex answers at most 100 covers a page.
const COVER_PAGE: usize = 100;
/// Three pages reach volume 100 or so even for a series with covers in several languages.
const MAX_COVER_PAGES: usize = 3;

/// When MangaDex throttles without saying for how long.
const DEFAULT_RETRY_AFTER: u64 = 30;

#[derive(Debug)]
pub enum UpstreamError {
    NotFound,
    RateLimited { retry_after_seconds: u64 },
    Failed(String),
}

/// A text in several languages, keyed by MangaDex's language code (`en`, `ja-ro`, `pt-br`).
pub type Localized = HashMap<String, String>;

/// The part of a MangaDex manga record the provider reads; serde skips the rest.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Manga {
    pub id: String,
    pub attributes: MangaAttributes,
    pub relationships: Vec<Relationship>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MangaAttributes {
    #[serde(deserialize_with = "localized")]
    pub title: Localized,
    #[serde(deserialize_with = "localized_list")]
    pub alt_titles: Vec<Localized>,
    #[serde(deserialize_with = "localized")]
    pub description: Localized,
    pub original_language: Option<String>,
    pub last_volume: Option<String>,
    pub publication_demographic: Option<String>,
    pub status: Option<String>,
    pub year: Option<i64>,
    pub content_rating: Option<String>,
    pub tags: Vec<Tag>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Tag {
    pub attributes: TagAttributes,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct TagAttributes {
    #[serde(deserialize_with = "localized")]
    pub name: Localized,
    /// `genre`, `theme`, `format` or `content`.
    pub group: String,
}

/// A record the manga links to. With `includes[]`, authors, artists and the main cover come with
/// their attributes.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Relationship {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub attributes: Option<RelationshipAttributes>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RelationshipAttributes {
    /// An author's or artist's name.
    pub name: Option<String>,
    /// A cover's file under `covers/{mangaId}/`.
    pub file_name: Option<String>,
    pub volume: Option<String>,
    pub locale: Option<String>,
}

/// One cover of a manga, of one volume in one edition's language.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Cover {
    pub attributes: RelationshipAttributes,
}

#[derive(Deserialize)]
struct Collection<T> {
    #[serde(default = "Vec::new")]
    data: Vec<T>,
    #[serde(default)]
    total: usize,
}

#[derive(Deserialize)]
struct Entity<T> {
    data: Option<T>,
}

#[derive(Deserialize)]
struct StatisticsBody {
    #[serde(default)]
    statistics: HashMap<String, Statistics>,
}

/// What MangaDex counts about a manga: its readers' rating and how many follow it.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Statistics {
    pub rating: Option<Rating>,
    pub follows: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Rating {
    /// Out of 10.
    pub bayesian: Option<f64>,
}

/// MangaDex sends an empty localized text as `[]` instead of `{}`; any non-text value reads as
/// absent, so one odd field never loses the whole record.
fn localized<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Localized, D::Error> {
    Ok(to_localized(serde_json::Value::deserialize(deserializer)?))
}

fn localized_list<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Localized>, D::Error> {
    Ok(match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Array(items) => items.into_iter().map(to_localized).collect(),
        _ => Vec::new(),
    })
}

fn to_localized(value: serde_json::Value) -> Localized {
    match value {
        serde_json::Value::Object(map) => map
            .into_iter()
            .filter_map(|(language, text)| match text {
                serde_json::Value::String(text) => Some((language, text)),
                _ => None,
            })
            .collect(),
        _ => Localized::new(),
    }
}

pub struct Client {
    base: String,
    http: reqwest::Client,
    gate: Gate,
}

impl Client {
    pub fn new(base: &str, user_agent: &str, concurrency: usize, interval: Duration) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::limited(3))
            .user_agent(user_agent)
            .build()
            .expect("could not build the HTTP client");
        Self {
            base: base.trim_end_matches('/').to_string(),
            http,
            gate: Gate::new(concurrency, interval),
        }
    }

    /// Series whose title or alternative titles match, MangaDex's best first, with their authors,
    /// artists and main cover in the same answer.
    pub async fn search(
        &self,
        title: &str,
        limit: usize,
        content_ratings: &[String],
    ) -> Result<Vec<Manga>, UpstreamError> {
        let limit = limit.to_string();
        let mut query: Vec<(&str, &str)> = vec![
            ("title", title),
            ("limit", &limit),
            ("order[relevance]", "desc"),
        ];
        query.extend(INCLUDES.iter().map(|kind| ("includes[]", *kind)));
        query.extend(
            content_ratings
                .iter()
                .map(|rating| ("contentRating[]", rating.as_str())),
        );
        let body: Collection<Manga> = self.get("/manga", &query).await?;
        Ok(body.data)
    }

    pub async fn manga(&self, id: &str) -> Result<Manga, UpstreamError> {
        let query: Vec<(&str, &str)> = INCLUDES.iter().map(|kind| ("includes[]", *kind)).collect();
        let body: Entity<Manga> = self.get(&format!("/manga/{id}"), &query).await?;
        body.data.ok_or(UpstreamError::NotFound)
    }

    /// Ratings and follower counts for several series in one request.
    pub async fn statistics(
        &self,
        ids: &[&str],
    ) -> Result<HashMap<String, Statistics>, UpstreamError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let query: Vec<(&str, &str)> = ids.iter().map(|id| ("manga[]", *id)).collect();
        let body: StatisticsBody = self.get("/statistics/manga", &query).await?;
        Ok(body.statistics)
    }

    /// The manga's covers in volume order, until one of `volume` turns up and the volumes have
    /// passed it, or the pages run out.
    pub async fn covers(&self, id: &str, volume: f64) -> Result<Vec<Cover>, UpstreamError> {
        let mut covers = Vec::new();
        let limit = COVER_PAGE.to_string();
        for page in 0..MAX_COVER_PAGES {
            let offset = (page * COVER_PAGE).to_string();
            let body: Collection<Cover> = self
                .get(
                    "/cover",
                    &[
                        ("manga[]", id),
                        ("limit", &limit),
                        ("offset", &offset),
                        ("order[volume]", "asc"),
                    ],
                )
                .await?;
            let count = body.data.len();
            let past = body
                .data
                .last()
                .and_then(|cover| parse_volume(cover.attributes.volume.as_deref()?))
                .is_some_and(|last| last > volume);
            covers.extend(body.data);
            if past || count < COVER_PAGE || covers.len() >= body.total {
                break;
            }
        }
        Ok(covers)
    }

    async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, UpstreamError> {
        let _permit = self.gate.acquire().await?;
        let mut res = self
            .http
            .get(format!("{}{path}", self.base))
            .query(query)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|error| UpstreamError::Failed(error.to_string()))?;

        match res.status().as_u16() {
            404 => return Err(UpstreamError::NotFound),
            429 => {
                let retry_after_seconds = retry_after(res.headers());
                // MangaDex bans an address that keeps asking while throttled, so every caller
                // waits, not only this one.
                self.gate.hold(Duration::from_secs(retry_after_seconds));
                return Err(UpstreamError::RateLimited {
                    retry_after_seconds,
                });
            }
            200..=299 => {}
            status => {
                let request_id = res
                    .headers()
                    .get("x-request-id")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                return Err(UpstreamError::Failed(format!(
                    "mangadex answered {status} (request {request_id})"
                )));
            }
        }

        let mut body = Vec::new();
        while let Some(chunk) = res
            .chunk()
            .await
            .map_err(|error| UpstreamError::Failed(error.to_string()))?
        {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(UpstreamError::Failed("mangadex answer too large".into()));
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body)
            .map_err(|error| UpstreamError::Failed(format!("mangadex answer unreadable: {error}")))
    }
}

const INCLUDES: [&str; 3] = ["author", "artist", "cover_art"];

/// `Retry-After` in seconds, else MangaDex's own `X-RateLimit-Retry-After`, a Unix time.
fn retry_after(headers: &reqwest::header::HeaderMap) -> u64 {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
    };
    if let Some(seconds) = header("retry-after").filter(|seconds| *seconds > 0) {
        return seconds;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    header("x-ratelimit-retry-after")
        .filter(|at| *at > now)
        .map_or(DEFAULT_RETRY_AFTER, |at| (at - now).min(3600))
}

/// A volume number as MangaDex writes it ("3", "03", "10.5"), for comparing.
pub fn parse_volume(volume: &str) -> Option<f64> {
    volume.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// At most `concurrency` requests in flight, each starting at least `interval` after the last,
/// across all callers.
pub struct Gate {
    slots: Semaphore,
    interval: Duration,
    next: Mutex<Instant>,
}

impl Gate {
    pub fn new(concurrency: usize, interval: Duration) -> Self {
        Self {
            slots: Semaphore::new(concurrency.max(1)),
            interval,
            next: Mutex::new(Instant::now()),
        }
    }

    pub async fn acquire(&self) -> Result<SemaphorePermit<'_>, UpstreamError> {
        let permit = tokio::time::timeout(MAX_QUEUE_WAIT, self.slots.acquire())
            .await
            .map_err(|_| UpstreamError::RateLimited {
                retry_after_seconds: MAX_QUEUE_WAIT.as_secs(),
            })?
            .map_err(|error| UpstreamError::Failed(error.to_string()))?;
        let start = {
            let mut next = self.next.lock().expect("gate lock poisoned");
            let now = Instant::now();
            let start = (*next).max(now);
            let wait = start - now;
            if wait > MAX_QUEUE_WAIT {
                return Err(UpstreamError::RateLimited {
                    retry_after_seconds: wait.as_secs_f64().ceil() as u64,
                });
            }
            *next = start + self.interval;
            start
        };
        tokio::time::sleep_until(tokio::time::Instant::from_std(start)).await;
        Ok(permit)
    }

    /// Lets no request start for `by`.
    pub fn hold(&self, by: Duration) {
        let mut next = self.next.lock().expect("gate lock poisoned");
        *next = (*next).max(Instant::now() + by);
    }
}
