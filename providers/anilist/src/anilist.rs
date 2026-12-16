use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::header::HeaderMap;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::json;

/// Twenty works with their staff and tags come to about 80 KB.
const MAX_BODY_BYTES: usize = 4 << 20;

/// Longer than this in the pacer's queue and the caller is told to come back later instead.
const MAX_QUEUE_WAIT: Duration = Duration::from_secs(15);

/// How long to hold off when AniList throttles without saying for how long.
const DEFAULT_BACKOFF_SECONDS: u64 = 60;

/// Everything the provider reads about a work, in one request. Staff are sorted by relevance, so
/// the story and art credits come before translators and letterers.
const MEDIA_FIELDS: &str =
    "id format countryOfOrigin isAdult siteUrl volumes averageScore meanScore \
title { romaji english native } synonyms description(asHtml: false) coverImage { extraLarge } \
startDate { year month day } genres tags { name rank isMediaSpoiler isGeneralSpoiler isAdult } \
staff(perPage: 25, sort: [RELEVANCE, ID]) { edges { role node { name { full } } } }";

#[derive(Debug)]
pub enum UpstreamError {
    NotFound,
    RateLimited { retry_after_seconds: u64 },
    Failed(String),
}

/// The part of an AniList `Media` the provider reads; serde skips the rest.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Media {
    pub id: i64,
    /// `MANGA`, `NOVEL` or `ONE_SHOT`.
    pub format: Option<String>,
    pub is_adult: Option<bool>,
    pub site_url: Option<String>,
    pub average_score: Option<f64>,
    pub mean_score: Option<f64>,
    pub title: Option<MediaTitle>,
    pub synonyms: Option<Vec<String>>,
    pub description: Option<String>,
    pub cover_image: Option<CoverImage>,
    pub start_date: Option<FuzzyDate>,
    pub genres: Option<Vec<String>>,
    pub tags: Option<Vec<Tag>>,
    pub staff: Option<StaffConnection>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct MediaTitle {
    pub romaji: Option<String>,
    pub english: Option<String>,
    pub native: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CoverImage {
    pub extra_large: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct FuzzyDate {
    pub year: Option<i32>,
    pub month: Option<u32>,
    pub day: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Tag {
    pub name: String,
    /// 0-100: how well the tag fits the work, by AniList's users' votes.
    pub rank: Option<u32>,
    pub is_media_spoiler: Option<bool>,
    pub is_general_spoiler: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct StaffConnection {
    pub edges: Vec<StaffEdge>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct StaffEdge {
    /// "Story & Art", "Story", "Art", "Translator (English)", "Lettering" and the like.
    pub role: Option<String>,
    pub node: Option<Staff>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Staff {
    pub name: Option<StaffName>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct StaffName {
    pub full: Option<String>,
}

#[derive(Deserialize)]
struct GraphQlBody<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<GraphQlError>,
}

#[derive(Deserialize)]
struct GraphQlError {
    #[serde(default)]
    message: String,
    status: Option<u16>,
}

#[derive(Deserialize)]
struct PageData {
    #[serde(rename = "Page")]
    page: Option<Page>,
}

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    media: Vec<Media>,
}

#[derive(Deserialize)]
struct MediaData {
    #[serde(rename = "Media")]
    media: Option<Media>,
}

pub struct Client {
    endpoint: String,
    http: reqwest::Client,
    pacer: Pacer,
}

impl Client {
    pub fn new(endpoint: &str, user_agent: &str, interval: Duration) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::limited(3))
            .user_agent(user_agent)
            .build()
            .expect("could not build the HTTP client");
        Self {
            endpoint: endpoint.to_string(),
            http,
            pacer: Pacer::new(interval),
        }
    }

    /// Manga, light novels and one-shots whose names match, in AniList's best-match order.
    /// `adult` is `Some(false)` to leave 18+ works out, `None` for all of them.
    pub async fn search(
        &self,
        query: &str,
        limit: usize,
        adult: Option<bool>,
    ) -> Result<Vec<Media>, UpstreamError> {
        let document = format!(
            "query ($search: String, $perPage: Int, $isAdult: Boolean) {{ Page(perPage: $perPage) \
             {{ media(search: $search, type: MANGA, isAdult: $isAdult, sort: [SEARCH_MATCH]) \
             {{ {MEDIA_FIELDS} }} }} }}"
        );
        let variables = json!({ "search": query, "perPage": limit });
        let data: PageData = self.post(&document, with_adult(variables, adult)).await?;
        Ok(data.page.map(|page| page.media).unwrap_or_default())
    }

    pub async fn media(&self, id: i64, adult: Option<bool>) -> Result<Media, UpstreamError> {
        let document = format!(
            "query ($id: Int, $isAdult: Boolean) {{ Media(id: $id, type: MANGA, isAdult: $isAdult) \
             {{ {MEDIA_FIELDS} }} }}"
        );
        let data: MediaData = self
            .post(&document, with_adult(json!({ "id": id }), adult))
            .await?;
        data.media.ok_or(UpstreamError::NotFound)
    }

    async fn post<T: DeserializeOwned>(
        &self,
        document: &str,
        variables: serde_json::Value,
    ) -> Result<T, UpstreamError> {
        self.pacer.wait().await?;
        let mut res = self
            .http
            .post(&self.endpoint)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .body(json!({ "query": document, "variables": variables }).to_string())
            .send()
            .await
            .map_err(|error| UpstreamError::Failed(error.to_string()))?;

        let status = res.status().as_u16();
        if status == 429 {
            let retry_after_seconds = retry_after(res.headers());
            self.pacer.hold(Duration::from_secs(retry_after_seconds));
            return Err(UpstreamError::RateLimited {
                retry_after_seconds,
            });
        }
        // The last request of the minute: wait for the window to reset instead of drawing a 429.
        if let Some(seconds) = exhausted_for(res.headers()) {
            self.pacer.hold(Duration::from_secs(seconds));
        }

        let mut body = Vec::new();
        while let Some(chunk) = res
            .chunk()
            .await
            .map_err(|error| UpstreamError::Failed(error.to_string()))?
        {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(UpstreamError::Failed("anilist answer too large".into()));
            }
            body.extend_from_slice(&chunk);
        }

        // AniList answers a missing work with a 404 and a GraphQL error, other problems with an
        // error status and the same shape.
        let parsed: Option<GraphQlBody<T>> = serde_json::from_slice(&body).ok();
        let first_error = parsed.as_ref().and_then(|body| body.errors.first());
        if status == 404 || first_error.and_then(|e| e.status) == Some(404) {
            return Err(UpstreamError::NotFound);
        }
        if !(200..=299).contains(&status) {
            let detail = first_error.map(|e| e.message.as_str()).unwrap_or_default();
            return Err(UpstreamError::Failed(format!(
                "anilist answered {status} {detail}"
            )));
        }
        match parsed {
            Some(GraphQlBody {
                data: Some(data), ..
            }) => Ok(data),
            Some(GraphQlBody { errors, .. }) => Err(UpstreamError::Failed(format!(
                "anilist answered with errors: {}",
                errors
                    .iter()
                    .map(|e| e.message.as_str())
                    .collect::<Vec<_>>()
                    .join("; ")
            ))),
            None => Err(UpstreamError::Failed("anilist answer unreadable".into())),
        }
    }
}

/// Sets `isAdult` only when filtering: AniList reads an explicit `null` as "not adult and not
/// all-ages" and finds nothing.
fn with_adult(mut variables: serde_json::Value, adult: Option<bool>) -> serde_json::Value {
    if let (Some(adult), Some(map)) = (adult, variables.as_object_mut()) {
        map.insert("isAdult".into(), adult.into());
    }
    variables
}

/// Seconds to wait after a 429: `Retry-After`, else until `X-RateLimit-Reset`, else a minute.
fn retry_after(headers: &HeaderMap) -> u64 {
    header_number(headers, "retry-after")
        .or_else(|| seconds_until_reset(headers))
        .filter(|seconds| *seconds > 0)
        .unwrap_or(DEFAULT_BACKOFF_SECONDS)
}

/// When `X-RateLimit-Remaining` says the window is used up, how long until it resets.
fn exhausted_for(headers: &HeaderMap) -> Option<u64> {
    (header_number(headers, "x-ratelimit-remaining")? == 0).then(|| {
        seconds_until_reset(headers)
            .filter(|seconds| *seconds > 0)
            .unwrap_or(DEFAULT_BACKOFF_SECONDS)
    })
}

fn seconds_until_reset(headers: &HeaderMap) -> Option<u64> {
    let reset = header_number(headers, "x-ratelimit-reset")?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    // A bare count of seconds rather than a time: taken as it is.
    if reset < 1_000_000_000 {
        return Some(reset);
    }
    Some(reset.saturating_sub(now).min(DEFAULT_BACKOFF_SECONDS * 5))
}

fn header_number(headers: &HeaderMap, name: &str) -> Option<u64> {
    headers.get(name)?.to_str().ok()?.trim().parse::<u64>().ok()
}

/// Spaces request starts at least `interval` apart, across all callers, and holds them all back
/// while AniList asks for a pause.
pub struct Pacer {
    interval: Duration,
    next: Mutex<Instant>,
}

impl Pacer {
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            next: Mutex::new(Instant::now()),
        }
    }

    pub async fn wait(&self) -> Result<(), UpstreamError> {
        let start = {
            let mut next = self.next.lock().expect("pacer lock poisoned");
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
        Ok(())
    }

    /// No request starts before `by` from now.
    pub fn hold(&self, by: Duration) {
        let mut next = self.next.lock().expect("pacer lock poisoned");
        *next = (*next).max(Instant::now() + by);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    #[test]
    fn reads_how_long_to_back_off() {
        assert_eq!(retry_after(&headers(&[("retry-after", "42")])), 42);
        assert_eq!(retry_after(&headers(&[])), 60);
        let soon = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 30;
        let wait = retry_after(&headers(&[("x-ratelimit-reset", &soon.to_string())]));
        assert!((29..=30).contains(&wait), "{wait}");
        assert_eq!(
            exhausted_for(&headers(&[("x-ratelimit-remaining", "12")])),
            None
        );
        assert_eq!(
            exhausted_for(&headers(&[("x-ratelimit-remaining", "0")])),
            Some(60)
        );
    }

    #[tokio::test]
    async fn pacer_turns_a_long_queue_into_a_429() {
        let pacer = Pacer::new(Duration::from_secs(10));
        assert!(pacer.wait().await.is_ok());
        pacer.hold(Duration::from_secs(20));
        assert!(matches!(
            pacer.wait().await,
            Err(UpstreamError::RateLimited { .. })
        ));
    }

    #[test]
    fn reads_the_fixtures() {
        let body: GraphQlBody<PageData> =
            serde_json::from_str(include_str!("../testdata/search-berserk.json")).unwrap();
        let media = body.data.unwrap().page.unwrap().media;
        assert_eq!(media.len(), 5);
        assert_eq!(media[0].id, 30002);
        let body: GraphQlBody<MediaData> =
            serde_json::from_str(include_str!("../testdata/not-found.json")).unwrap();
        assert!(body.data.unwrap().media.is_none());
        assert_eq!(body.errors[0].status, Some(404));
    }
}
