use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::mapping::{
    is_slug, parse_volume_page, series_volume_numbers, SearchBody, SeriesHit, VolumePage,
};

/// A volume page is about 125 KB, a series page of 35 volumes about 320 KB.
const MAX_BODY_BYTES: usize = 4 << 20;

/// Longer than this in the pacer's queue and the caller is told to come back later instead.
const MAX_QUEUE_WAIT: Duration = Duration::from_secs(15);

/// Series asked for per search. The site's search matches part of a name, so "titan" finds 18.
const SEARCH_COUNT: &str = "24";

/// Volumes kept, so a lookup after a search costs nothing.
const MAX_CACHED_VOLUMES: usize = 512;

#[derive(Debug)]
pub enum UpstreamError {
    NotFound,
    RateLimited { retry_after_seconds: u64 },
    Failed(String),
}

struct CachedVolume {
    at: Instant,
    page: Arc<VolumePage>,
}

pub struct Client {
    base: String,
    http: reqwest::Client,
    pacer: Pacer,
    volume_ttl: Duration,
    volumes: Mutex<HashMap<(String, u32), CachedVolume>>,
}

impl Client {
    pub fn new(base: &str, user_agent: &str, interval: Duration, volume_ttl: Duration) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            // The site answers a volume or series it does not have with a redirect up to the
            // series page, and a chapter list with one to another kind of page; either is a 404,
            // not a page to read. Only a redirect to the same kind of page (the trailing slash
            // added, a series renamed) is followed.
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                let same_kind = attempt
                    .previous()
                    .last()
                    .is_some_and(|prev| same_kind_of_page(prev.path(), attempt.url().path()));
                if same_kind && attempt.previous().len() <= 3 {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }))
            .user_agent(user_agent)
            .build()
            .expect("could not build the HTTP client");
        Self {
            base: base.trim_end_matches('/').to_string(),
            http,
            pacer: Pacer::new(interval),
            volume_ttl,
            volumes: Mutex::new(HashMap::new()),
        }
    }

    pub fn request_interval(&self) -> Duration {
        self.pacer.interval
    }

    /// Series whose name contains `query`, in the site's order.
    pub async fn search_series(&self, query: &str) -> Result<Vec<SeriesHit>, UpstreamError> {
        let body = self
            .get(
                "/wp-json/kodansha/v1/search-series",
                &[("q", query), ("count", SEARCH_COUNT)],
            )
            .await?;
        let answer: SearchBody = serde_json::from_slice(&body).map_err(|error| {
            UpstreamError::Failed(format!("kodansha.us search unreadable: {error}"))
        })?;
        if !answer.success {
            return Err(UpstreamError::Failed(
                "kodansha.us search answered success=false".into(),
            ));
        }
        Ok(answer.data)
    }

    /// One volume page, from memory when a recent request read it.
    pub async fn volume(&self, slug: &str, number: u32) -> Result<Arc<VolumePage>, UpstreamError> {
        if !is_slug(slug) {
            return Err(UpstreamError::NotFound);
        }
        let key = (slug.to_string(), number);
        if let Some(page) = self.cached(&key) {
            return Ok(page);
        }
        let body = self
            .get(&format!("/series/{slug}/volume-{number}/"), &[])
            .await?;
        let html = String::from_utf8_lossy(&body);
        let page = Arc::new(parse_volume_page(&html).ok_or_else(|| {
            UpstreamError::Failed(format!(
                "kodansha.us volume page {slug}/{number} unreadable"
            ))
        })?);
        let mut cache = self.volumes.lock().expect("volume cache lock poisoned");
        cache.retain(|_, entry| entry.at.elapsed() < self.volume_ttl);
        if cache.len() >= MAX_CACHED_VOLUMES {
            if let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, entry)| entry.at)
                .map(|(key, _)| key.clone())
            {
                cache.remove(&oldest);
            }
        }
        cache.insert(
            key,
            CachedVolume {
                at: Instant::now(),
                page: page.clone(),
            },
        );
        Ok(page)
    }

    fn cached(&self, key: &(String, u32)) -> Option<Arc<VolumePage>> {
        self.volumes
            .lock()
            .expect("volume cache lock poisoned")
            .get(key)
            .filter(|entry| entry.at.elapsed() < self.volume_ttl)
            .map(|entry| entry.page.clone())
    }

    /// The number of the first volume a series page lists: a box set's only volume is 0.
    pub async fn first_volume(&self, slug: &str) -> Result<Option<u32>, UpstreamError> {
        if !is_slug(slug) {
            return Err(UpstreamError::NotFound);
        }
        let body = self.get(&format!("/series/{slug}/"), &[]).await?;
        let html = String::from_utf8_lossy(&body);
        Ok(series_volume_numbers(&html).into_iter().next())
    }

    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Vec<u8>, UpstreamError> {
        self.pacer.wait().await?;
        let mut res = self
            .http
            .get(format!("{}{path}", self.base))
            .query(query)
            .send()
            .await
            .map_err(|error| UpstreamError::Failed(error.to_string()))?;

        match res.status().as_u16() {
            404 | 410 | 300..=399 => return Err(UpstreamError::NotFound),
            429 => {
                let retry_after_seconds = res
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.trim().parse::<u64>().ok())
                    .filter(|seconds| *seconds > 0)
                    .unwrap_or(60);
                return Err(UpstreamError::RateLimited {
                    retry_after_seconds,
                });
            }
            200..=299 => {}
            status => {
                return Err(UpstreamError::Failed(format!(
                    "kodansha.us answered {status}"
                )))
            }
        }

        let mut body = Vec::new();
        while let Some(chunk) = res
            .chunk()
            .await
            .map_err(|error| UpstreamError::Failed(error.to_string()))?
        {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(UpstreamError::Failed("kodansha.us answer too large".into()));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

/// `/series/a/volume-5` and `/series/a/volume-5/`, or `/series/a/` and `/series/b/`: as many
/// path segments, a volume for a volume, and not the same path again.
fn same_kind_of_page(from: &str, to: &str) -> bool {
    let segments = |path: &str| -> Vec<String> {
        path.split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    };
    let is_volume = |s: &[String]| s.last().is_some_and(|last| last.starts_with("volume-"));
    let (a, b) = (segments(from), segments(to));
    from != to && a.len() == b.len() && is_volume(&a) == is_volume(&b)
}

/// Spaces request starts at least `interval` apart, across all callers.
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
        if self.interval.is_zero() {
            return Ok(());
        }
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

    #[cfg(test)]
    pub fn push_back(&self, by: Duration) {
        *self.next.lock().unwrap() = Instant::now() + by;
    }
}

#[cfg(test)]
mod tests {
    use super::same_kind_of_page;

    #[test]
    fn follows_only_redirects_to_the_same_kind_of_page() {
        assert!(same_kind_of_page(
            "/series/a/volume-5",
            "/series/a/volume-5/"
        ));
        assert!(same_kind_of_page("/series/old/", "/series/new/"));
        // A missing volume or series: sent up to the series page.
        assert!(!same_kind_of_page("/series/a/volume-99/", "/series/a/"));
        // A chapter list: sent to another kind of page.
        assert!(!same_kind_of_page(
            "/series/a-chapters/volume-1/",
            "/series/a/chapters/"
        ));
        assert!(!same_kind_of_page("/series/a/", "/series/a/"));
    }
}
