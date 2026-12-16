use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::sync::{Semaphore, SemaphorePermit};

/// Longer than this in a gate's queue and the caller is told to come back later instead.
pub const MAX_QUEUE_WAIT: Duration = Duration::from_secs(15);

#[derive(Debug)]
pub enum UpstreamError {
    RateLimited { retry_after_seconds: u64 },
    Failed(String),
}

/// At most `concurrency` requests in flight to one upstream, each starting at least `interval`
/// after the one before.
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

    pub async fn enter(&self) -> Result<SemaphorePermit<'_>, UpstreamError> {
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

pub fn http_client(user_agent: &str) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(25))
        .redirect(reqwest::redirect::Policy::limited(3))
        .user_agent(user_agent)
        .build()
        .expect("could not build the HTTP client")
}

/// Sends a GET and returns the body of a 200, or the error the provider should pass on.
pub async fn fetch(
    request: reqwest::RequestBuilder,
    upstream: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, UpstreamError> {
    let failed = |error: reqwest::Error| UpstreamError::Failed(format!("{upstream}: {error}"));
    let mut res = request.send().await.map_err(failed)?;
    match res.status().as_u16() {
        200 => {}
        // A 503 with a `Retry-After` is a server asking for a pause, as a 429 is.
        429 => {
            return Err(UpstreamError::RateLimited {
                retry_after_seconds: retry_after(res.headers()),
            })
        }
        503 if res.headers().contains_key("retry-after") => {
            return Err(UpstreamError::RateLimited {
                retry_after_seconds: retry_after(res.headers()),
            })
        }
        status => {
            return Err(UpstreamError::Failed(format!(
                "{upstream} answered {status}"
            )))
        }
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(failed)? {
        if body.len() + chunk.len() > max_bytes {
            return Err(UpstreamError::Failed(format!(
                "{upstream} answer over {max_bytes} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Seconds from a `Retry-After` header, or 30 when there is none or it is a date.
fn retry_after(headers: &reqwest::header::HeaderMap) -> u64 {
    headers
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .unwrap_or(30)
}
