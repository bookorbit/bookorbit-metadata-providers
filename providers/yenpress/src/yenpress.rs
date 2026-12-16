use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::mapping::{parse_page, valid_id, Hit, Page};

/// A title page is about 125 KB, a search answer about 20 KB.
const MAX_BODY_BYTES: usize = 4 << 20;

/// Longer than this in the queue and the caller is told to come back later instead.
const MAX_QUEUE_WAIT: Duration = Duration::from_secs(15);

/// Hits read per search. A volume query puts its volume at the top; the rest are the series'
/// other volumes, which a first-volume search needs to see past.
const HITS_PER_SEARCH: usize = 50;

/// Title pages kept, so a lookup after a search costs nothing.
const MAX_CACHED_PAGES: usize = 256;

/// What the site's own search box sends to its search engine: titles and ISBNs, not
/// descriptions, which name half the catalogue.
const RESULT_FIELDS: &[&str] = &["title", "url", "type", "isbn", "image", "imprint_id"];

#[derive(Debug)]
pub enum UpstreamError {
    NotFound,
    RateLimited { retry_after_seconds: u64 },
    Failed(String),
}

impl UpstreamError {
    pub fn message(&self) -> String {
        match self {
            Self::NotFound => "not found".into(),
            Self::RateLimited {
                retry_after_seconds,
            } => format!("rate limited for {retry_after_seconds}s"),
            Self::Failed(message) => message.clone(),
        }
    }
}

/// Where the site's search engine is and the public key its search page carries.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchEngine {
    pub api: String,
    pub engine: String,
    pub key: String,
}

pub struct Client {
    site: String,
    http: reqwest::Client,
    gate: Gate,
    search: RwLock<SearchEngine>,
    pages: Mutex<HashMap<String, (Instant, Arc<Page>)>>,
    page_ttl: Duration,
}

impl Client {
    pub fn new(
        site: &str,
        search: SearchEngine,
        user_agent: &str,
        gate: Gate,
        page_ttl: Duration,
    ) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::limited(3))
            .user_agent(user_agent)
            .build()
            .expect("could not build the HTTP client");
        Self {
            site: site.trim_end_matches('/').to_string(),
            http,
            gate,
            search: RwLock::new(SearchEngine {
                api: search.api.trim_end_matches('/').to_string(),
                ..search
            }),
            pages: Mutex::new(HashMap::new()),
            page_ttl,
        }
    }

    pub fn site(&self) -> &str {
        &self.site
    }

    pub fn gate(&self) -> &Gate {
        &self.gate
    }

    /// Hits for a title, best first by the engine's own score, of the given kinds.
    pub async fn search(&self, query: &str, kinds: &[&str]) -> Result<Vec<Hit>, UpstreamError> {
        self.ask(json!({
            "query": query,
            "page": { "size": HITS_PER_SEARCH, "current": 1 },
            "search_fields": { "title": { "weight": 5 }, "isbn": { "weight": 10 } },
            "filters": { "type": kinds },
            "result_fields": result_fields(),
        }))
        .await
    }

    /// The editions carrying exactly this ISBN-13: one, or none.
    pub async fn by_isbn(&self, isbn: &str) -> Result<Vec<Hit>, UpstreamError> {
        self.ask(json!({
            "query": "",
            "page": { "size": HITS_PER_SEARCH, "current": 1 },
            "filters": { "isbn": isbn },
            "result_fields": result_fields(),
        }))
        .await
    }

    async fn ask(&self, body: Value) -> Result<Vec<Hit>, UpstreamError> {
        let engine = self.engine();
        match self.post_search(&engine, &body).await {
            // The key is the one the site's search page hands every visitor. A refused key has
            // been replaced, so the page is read again for the new one.
            Err(SearchError::Refused) => {
                let fresh = self.refresh_key(&engine).await?;
                match self.post_search(&fresh, &body).await {
                    Err(SearchError::Refused) => Err(UpstreamError::Failed(
                        "yen press search refused its own key".into(),
                    )),
                    Err(SearchError::Upstream(err)) => Err(err),
                    Ok(hits) => Ok(hits),
                }
            }
            Err(SearchError::Upstream(err)) => Err(err),
            Ok(hits) => Ok(hits),
        }
    }

    fn engine(&self) -> SearchEngine {
        self.search.read().expect("search lock poisoned").clone()
    }

    async fn post_search(
        &self,
        engine: &SearchEngine,
        body: &Value,
    ) -> Result<Vec<Hit>, SearchError> {
        let url = format!(
            "{}/api/as/v1/engines/{}/search.json",
            engine.api, engine.engine
        );
        let request = self
            .http
            .post(url)
            .bearer_auth(&engine.key)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .body(body.to_string());
        let res = self.send(request).await?;
        if matches!(res.status().as_u16(), 401 | 403) {
            return Err(SearchError::Refused);
        }
        let body = read(check(res, "yen press search")?).await?;
        parse_hits(&body).map_err(|e| SearchError::Upstream(UpstreamError::Failed(e)))
    }

    async fn refresh_key(&self, used: &SearchEngine) -> Result<SearchEngine, UpstreamError> {
        let res = self
            .send(self.http.get(format!("{}/search", self.site)))
            .await?;
        let html = read(check(res, "yen press")?).await?;
        let found = search_engine_in(&String::from_utf8_lossy(&html)).ok_or_else(|| {
            UpstreamError::Failed("yen press search page names no search key".into())
        })?;
        let fresh = SearchEngine {
            api: used.api.clone(),
            engine: found.engine,
            key: found.key,
        };
        eprintln!(
            "[search] [key] engine={} changed={} - search key read from the site",
            fresh.engine,
            fresh != *used
        );
        *self.search.write().expect("search lock poisoned") = fresh.clone();
        Ok(fresh)
    }

    /// A title page, read once and kept for a while.
    pub async fn page(&self, id: &str) -> Result<Arc<Page>, UpstreamError> {
        if !valid_id(id) {
            return Err(UpstreamError::NotFound);
        }
        if let Some(page) = self.cached(id) {
            return Ok(page);
        }
        let res = self
            .send(self.http.get(format!("{}/titles/{id}", self.site)))
            .await?;
        let html = read(check(res, "yen press")?).await?;
        let page = Arc::new(
            parse_page(&String::from_utf8_lossy(&html))
                .ok_or_else(|| UpstreamError::Failed("yen press title page unreadable".into()))?,
        );
        let mut cache = self.pages.lock().expect("page cache lock poisoned");
        cache.retain(|_, (at, _)| at.elapsed() < self.page_ttl);
        if cache.len() >= MAX_CACHED_PAGES {
            if let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(id, _)| id.clone())
            {
                cache.remove(&oldest);
            }
        }
        cache.insert(id.to_string(), (Instant::now(), page.clone()));
        Ok(page)
    }

    fn cached(&self, id: &str) -> Option<Arc<Page>> {
        let cache = self.pages.lock().expect("page cache lock poisoned");
        cache
            .get(id)
            .filter(|(at, _)| at.elapsed() < self.page_ttl)
            .map(|(_, page)| page.clone())
    }

    async fn send(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, UpstreamError> {
        let _slot = self.gate.enter().await?;
        request
            .send()
            .await
            .map_err(|error| UpstreamError::Failed(error.to_string()))
    }
}

enum SearchError {
    Refused,
    Upstream(UpstreamError),
}

impl From<UpstreamError> for SearchError {
    fn from(err: UpstreamError) -> Self {
        Self::Upstream(err)
    }
}

fn result_fields() -> Value {
    RESULT_FIELDS
        .iter()
        .map(|field| (field.to_string(), json!({ "raw": {} })))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

fn check(res: reqwest::Response, who: &str) -> Result<reqwest::Response, UpstreamError> {
    match res.status().as_u16() {
        404 => Err(UpstreamError::NotFound),
        429 => {
            let retry_after_seconds = res
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<u64>().ok())
                .filter(|seconds| *seconds > 0)
                .unwrap_or(60);
            Err(UpstreamError::RateLimited {
                retry_after_seconds,
            })
        }
        200..=299 => Ok(res),
        status => Err(UpstreamError::Failed(format!("{who} answered {status}"))),
    }
}

async fn read(mut res: reqwest::Response) -> Result<Vec<u8>, UpstreamError> {
    let mut body = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|error| UpstreamError::Failed(error.to_string()))?
    {
        if body.len() + chunk.len() > MAX_BODY_BYTES {
            return Err(UpstreamError::Failed("yen press answer too large".into()));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[derive(Deserialize)]
struct SearchBody {
    results: Vec<HashMap<String, Value>>,
}

/// The search engine's answer: every field is `{"raw": value}`, the value a string or a number.
pub fn parse_hits(body: &[u8]) -> Result<Vec<Hit>, String> {
    let body: SearchBody = serde_json::from_slice(body)
        .map_err(|error| format!("yen press search answer unreadable: {error}"))?;
    Ok(body
        .results
        .iter()
        .map(|result| {
            let field = |name: &str| match result.get(name).and_then(|f| f.get("raw")) {
                Some(Value::String(s)) => s.trim().to_string(),
                Some(Value::Number(n)) => n.to_string(),
                _ => String::new(),
            };
            Hit {
                title: html_escape::decode_html_entities(&field("title")).into_owned(),
                url: field("url"),
                kind: field("type"),
                isbn: field("isbn"),
                image: field("image"),
                imprint_id: field("imprint_id"),
            }
        })
        .collect())
}

static ELASTIC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"var _elastic\s*=\s*(\{[^;]*?\})\s*;").expect("valid pattern"));

/// The search settings the site's search page passes its own script.
pub fn search_engine_in(html: &str) -> Option<SearchEngine> {
    let settings: Value = serde_json::from_str(&ELASTIC.captures(html)?[1]).ok()?;
    let text = |name: &str| {
        settings[name]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    Some(SearchEngine {
        api: text("url")?.trim_end_matches('/').to_string(),
        engine: text("engine")?,
        key: text("search_key")?,
    })
}

/// At most `slots` requests in flight, their starts at least `interval` apart, across all callers.
pub struct Gate {
    slots: tokio::sync::Semaphore,
    interval: Duration,
    next: Mutex<Instant>,
}

impl Gate {
    pub fn new(slots: usize, interval: Duration) -> Self {
        let slots = slots.max(1);
        Self {
            slots: tokio::sync::Semaphore::new(slots),
            interval,
            next: Mutex::new(Instant::now()),
        }
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    pub async fn enter(&self) -> Result<tokio::sync::SemaphorePermit<'_>, UpstreamError> {
        let busy = || UpstreamError::RateLimited {
            retry_after_seconds: MAX_QUEUE_WAIT.as_secs(),
        };
        let permit = tokio::time::timeout(MAX_QUEUE_WAIT, self.slots.acquire())
            .await
            .map_err(|_| busy())?
            .map_err(|_| busy())?;
        if self.interval.is_zero() {
            return Ok(permit);
        }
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

    #[cfg(test)]
    pub fn push_back(&self, by: Duration) {
        *self.next.lock().unwrap() = Instant::now() + by;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_search_settings_off_the_search_page() {
        let html = include_str!("../testdata/search-page.html");
        assert_eq!(
            search_engine_in(html),
            Some(SearchEngine {
                api: "https://enterprise-search.yenpress.com".into(),
                engine: "yenpress".into(),
                key: "search-vhfh3tijxttuxhjjmzgajcd4".into(),
            })
        );
        assert_eq!(search_engine_in("<html></html>"), None);
    }

    #[test]
    fn reads_search_hits() {
        let hits =
            parse_hits(include_bytes!("../testdata/search-isbn-9780316318280.json")).unwrap();
        assert_eq!(
            hits,
            [Hit {
                title: "Spice and Wolf, Vol. 3 (manga)".into(),
                url: "/titles/9780316318280-spice-and-wolf-vol-3-manga".into(),
                kind: "books-digital".into(),
                isbn: "9780316318280".into(),
                image: hits[0].image.clone(),
                imprint_id: "1".into(),
            }]
        );
        assert!(parse_hits(include_bytes!("../testdata/search-empty.json"))
            .unwrap()
            .is_empty());
        assert!(parse_hits(b"<html>").is_err());
    }
}
