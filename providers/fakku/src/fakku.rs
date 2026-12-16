use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::header::{ACCEPT, ACCEPT_LANGUAGE, RETRY_AFTER};
use axum::http::HeaderMap;
use tokio::sync::{Semaphore, SemaphorePermit};

/// Where every link in an answer points, whatever `FAKKU_SITE` fetches from.
pub const SITE: &str = "https://www.fakku.net";
/// A work page is about 200 KB, a search page about 370 KB.
const MAX_BODY_BYTES: usize = 4 << 20;
const DEFAULT_RETRY_AFTER_SECONDS: u64 = 60;
/// Longer than this in the queue and the caller is told to come back later instead.
const MAX_QUEUE_WAIT: Duration = Duration::from_secs(15);

#[derive(Debug)]
pub enum UpstreamError {
    NotFound,
    RateLimited { retry_after_seconds: u64 },
    Failed(String),
}

/// What a search page said.
#[derive(Debug)]
pub enum SearchPage {
    Results(String),
    /// FAKKU answers a search with nothing in it with 404 and a "No Results" page.
    NoResults,
}

pub struct Client {
    base: String,
    http: reqwest::Client,
    slots: Semaphore,
    interval: Duration,
    next: Mutex<Instant>,
    /// Set when FAKKU answers 429; nothing is sent to it again before then.
    paused_until: Mutex<Option<Instant>>,
}

impl Client {
    pub fn new(base: &str, user_agent: &str, concurrency: usize, interval: Duration) -> Self {
        let http = reqwest::Client::builder()
            // Two tries must fit in the 25 seconds a search or lookup may take.
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::limited(3))
            .user_agent(user_agent)
            .build()
            .expect("could not build the HTTP client");
        Self {
            base: base.trim_end_matches('/').to_string(),
            http,
            slots: Semaphore::new(concurrency.max(1)),
            interval,
            next: Mutex::new(Instant::now()),
            paused_until: Mutex::new(None),
        }
    }

    /// The first page of FAKKU's search for a phrase: works whose title, artist, circle or tag
    /// matches it, newest first.
    pub async fn search(&self, phrase: &str) -> Result<SearchPage, UpstreamError> {
        let (status, body) = self
            .get(&format!("/search/{}", encode_path_segment(phrase)))
            .await?;
        match status {
            404 if body.contains("No Results") => Ok(SearchPage::NoResults),
            404 => Err(UpstreamError::Failed("search page answered 404".into())),
            _ => Ok(SearchPage::Results(body)),
        }
    }

    /// The page of one work, by its slug.
    pub async fn work(&self, slug: &str) -> Result<String, UpstreamError> {
        match self
            .get(&format!("/hentai/{}", encode_path_segment(slug)))
            .await?
        {
            (404, _) => Err(UpstreamError::NotFound),
            (_, body) => Ok(body),
        }
    }

    /// A page's status (200 or 404) and HTML. Every other answer is an error.
    async fn get(&self, path: &str) -> Result<(u16, String), UpstreamError> {
        let _permit = self.acquire().await?;
        // Errors drop the URL: it carries the title someone searched for.
        let failed = |error: reqwest::Error| UpstreamError::Failed(describe(error.without_url()));
        let send = || {
            self.http
                .get(format!("{}{path}", self.base))
                .header(
                    ACCEPT,
                    "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                )
                .header(ACCEPT_LANGUAGE, "en-US,en;q=0.9")
                .send()
        };
        // A request that never got an answer is sent once more, a gap later: now and then a
        // connection to FAKKU stalls without a word, and the next one answers at once.
        let mut res = match send().await {
            Ok(res) => res,
            Err(error) if error.is_timeout() || error.is_connect() || error.is_request() => {
                eprintln!(
                    "[upstream] [retry] error={:?} - fakku request failed, trying once more",
                    describe(error.without_url())
                );
                tokio::time::sleep(self.interval).await;
                send().await.map_err(failed)?
            }
            Err(error) => return Err(failed(error)),
        };

        let status = res.status().as_u16();
        // Cloudflare in front of FAKKU answers a bot check instead of the page now and then. It
        // is a failure, never "nothing found".
        if res
            .headers()
            .get("cf-mitigated")
            .is_some_and(|value| value == "challenge")
        {
            return Err(UpstreamError::Failed(
                "fakku.net returned a Cloudflare challenge".into(),
            ));
        }
        match status {
            429 => {
                let retry_after_seconds = retry_after(res.headers());
                self.pause(Duration::from_secs(retry_after_seconds));
                return Err(UpstreamError::RateLimited {
                    retry_after_seconds,
                });
            }
            200..=299 | 404 => {}
            status => {
                return Err(UpstreamError::Failed(format!(
                    "fakku.net answered {status}"
                )))
            }
        }

        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(failed)? {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(UpstreamError::Failed(format!(
                    "page over {MAX_BODY_BYTES} bytes"
                )));
            }
            body.extend_from_slice(&chunk);
        }
        Ok((status, String::from_utf8_lossy(&body).into_owned()))
    }

    /// At most `concurrency` requests in flight, each starting at least `interval` after the last.
    /// A caller that would wait more than 15 seconds for its turn gets a 429 instead.
    async fn acquire(&self) -> Result<SemaphorePermit<'_>, UpstreamError> {
        self.check_paused()?;
        let start = {
            let mut next = self.next.lock().expect("limiter lock poisoned");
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
        let permit = tokio::time::timeout(MAX_QUEUE_WAIT, self.slots.acquire())
            .await
            .map_err(|_| UpstreamError::RateLimited {
                retry_after_seconds: MAX_QUEUE_WAIT.as_secs(),
            })?
            .map_err(|error| UpstreamError::Failed(error.to_string()))?;
        tokio::time::sleep_until(tokio::time::Instant::from_std(start)).await;
        self.check_paused()?;
        Ok(permit)
    }

    fn pause(&self, by: Duration) {
        let until = Instant::now() + by;
        let mut paused = self.paused_until.lock().expect("pause lock poisoned");
        if paused.is_none_or(|current| current < until) {
            *paused = Some(until);
        }
    }

    fn check_paused(&self) -> Result<(), UpstreamError> {
        let paused = *self.paused_until.lock().expect("pause lock poisoned");
        match paused {
            Some(until) if until > Instant::now() => Err(UpstreamError::RateLimited {
                retry_after_seconds: (until - Instant::now()).as_secs_f64().ceil().max(1.0) as u64,
            }),
            _ => Ok(()),
        }
    }

    #[cfg(test)]
    pub fn push_back(&self, by: Duration) {
        *self.next.lock().unwrap() = Instant::now() + by;
    }
}

/// An error with its causes: "error sending request" alone does not say what went wrong.
fn describe(error: reqwest::Error) -> String {
    let mut message = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

fn retry_after(headers: &HeaderMap) -> u64 {
    headers
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .unwrap_or(DEFAULT_RETRY_AFTER_SECONDS)
}

/// Percent-encodes everything but unreserved characters, so a phrase stays one path segment.
pub fn encode_path_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases_stay_one_path_segment() {
        assert_eq!(
            encode_path_segment("Hot & Ready/Delivery?"),
            "Hot%20%26%20Ready%2FDelivery%3F"
        );
        assert_eq!(encode_path_segment("Vol.3"), "Vol.3");
    }

    #[tokio::test]
    async fn a_long_queue_turns_into_a_429() {
        let client = Client::new("http://127.0.0.1:9", "test", 1, Duration::from_secs(10));
        client.push_back(Duration::from_secs(20));
        assert!(matches!(
            client.acquire().await,
            Err(UpstreamError::RateLimited { .. })
        ));
    }
}
