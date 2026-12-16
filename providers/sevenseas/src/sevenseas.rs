use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::mapping::{self, BookPage, SeriesPage};

pub const SITE: &str = "https://sevenseasentertainment.com";

/// A series page with a long run of volumes is about 120 KB; nothing the provider reads comes near.
const MAX_BODY_BYTES: usize = 4 << 20;

/// Longer than this in the gate's queue and the caller is told to come back later instead.
const MAX_QUEUE_WAIT: Duration = Duration::from_secs(15);

#[derive(Debug)]
pub enum UpstreamError {
    NotFound,
    RateLimited { retry_after_seconds: u64 },
    Failed(String),
}

/// One entry of the WordPress REST API's series or books list, with only the fields asked for.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Post {
    /// WordPress' post id: an older series has a lower one.
    pub id: u64,
    pub slug: String,
    pub title: Rendered,
    /// WordPress' CSS classes for the post, which carry its tags: `tag-light-novels`.
    pub class_list: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Rendered {
    pub rendered: String,
}

pub struct Client {
    base: String,
    http: reqwest::Client,
    slots: Semaphore,
    interval: Duration,
    next: Mutex<Instant>,
}

impl Client {
    pub fn new(base: &str, user_agent: &str, concurrency: usize, interval: Duration) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            // WordPress answers a slug it does not know with a redirect to its best guess
            // (`…-vol` to `…-vol-1`). A redirect is therefore never followed: it means "not this".
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(user_agent)
            .build()
            .expect("could not build the HTTP client");
        Self {
            base: base.trim_end_matches('/').to_string(),
            http,
            slots: Semaphore::new(concurrency.max(1)),
            interval,
            next: Mutex::new(Instant::now()),
        }
    }

    /// Series whose title, description or excerpt has every word of the query, most relevant
    /// first.
    pub async fn search_series(&self, query: &str) -> Result<Vec<Post>, UpstreamError> {
        self.search_posts("series", query).await
    }

    /// Books (volumes) found the same way, for a query that names a volume's own subtitle.
    pub async fn search_books(&self, query: &str) -> Result<Vec<Post>, UpstreamError> {
        self.search_posts("books", query).await
    }

    async fn search_posts(&self, kind: &str, query: &str) -> Result<Vec<Post>, UpstreamError> {
        let body = self
            .get(
                &format!("/wp-json/wp/v2/{kind}"),
                &[
                    ("search", query),
                    ("per_page", "10"),
                    ("_fields", "id,slug,title,class_list"),
                ],
            )
            .await
            .map_err(not_found_is_failure)?;
        serde_json::from_str(&body)
            .map_err(|error| UpstreamError::Failed(format!("search answer unreadable: {error}")))
    }

    /// The site's own search, which unlike the REST API also reads a book's ISBN. Answers the
    /// slugs of the books it lists.
    pub async fn site_search(&self, phrase: &str) -> Result<Vec<String>, UpstreamError> {
        let body = self
            .get("/", &[("s", phrase)])
            .await
            .map_err(not_found_is_failure)?;
        Ok(mapping::parse_search_page(&body))
    }

    pub async fn series(&self, slug: &str) -> Result<SeriesPage, UpstreamError> {
        let body = self.get(&format!("/series/{slug}/"), &[]).await?;
        mapping::parse_series_page(&body).ok_or(UpstreamError::NotFound)
    }

    pub async fn book(&self, slug: &str) -> Result<BookPage, UpstreamError> {
        let body = self.get(&format!("/books/{slug}/"), &[]).await?;
        mapping::parse_book_page(slug, &body).ok_or(UpstreamError::NotFound)
    }

    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<String, UpstreamError> {
        let _permit = self.acquire().await?;
        let failed = |error: reqwest::Error| UpstreamError::Failed(error.to_string());
        let mut res = self
            .http
            .get(format!("{}{path}", self.base))
            .query(query)
            .send()
            .await
            .map_err(failed)?;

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
                    "sevenseasentertainment.com answered {status}"
                )))
            }
        }

        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(failed)? {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(UpstreamError::Failed("answer too large".into()));
            }
            body.extend_from_slice(&chunk);
        }
        String::from_utf8(body).map_err(|_| UpstreamError::Failed("answer is not UTF-8".into()))
    }

    /// At most `concurrency` requests in flight, each starting at least `interval` after the
    /// last. A caller that would wait longer than [`MAX_QUEUE_WAIT`] gets a 429 instead.
    async fn acquire(&self) -> Result<SemaphorePermit<'_>, UpstreamError> {
        let busy = || UpstreamError::RateLimited {
            retry_after_seconds: MAX_QUEUE_WAIT.as_secs(),
        };
        let permit = tokio::time::timeout(MAX_QUEUE_WAIT, self.slots.acquire())
            .await
            .map_err(|_| busy())?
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

    #[cfg(test)]
    pub fn push_back(&self, by: Duration) {
        *self.next.lock().unwrap() = Instant::now() + by;
    }
}

/// A search endpoint that is not there is a broken site, not an empty answer.
fn not_found_is_failure(err: UpstreamError) -> UpstreamError {
    match err {
        UpstreamError::NotFound => UpstreamError::Failed("search endpoint not found".into()),
        other => other,
    }
}
