use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::Deserialize;
use tokio::sync::Semaphore;

/// A volume list of 100 is about 100 KB; nothing the API sends comes near this.
const MAX_BODY_BYTES: usize = 4 << 20;

/// Longer than this in the gate's queue and the caller is told to come back later instead.
const MAX_QUEUE_WAIT: Duration = Duration::from_secs(15);

/// The most volumes one page of an edition's volume list holds; the API caps `itemsPerPage` here.
pub const VOLUMES_PER_PAGE: usize = 100;

/// Editions one search reads. Manga-Passion's search matches any word of the query, so a title's
/// real edition is in the first few once ranked, and more only costs time.
const EDITIONS_PER_SEARCH: usize = 20;

/// Manga-Passion's tags for erotic works: `Adult` (57), `Smut` (60) and `Hentai` (327).
pub const ADULT_TAG_IDS: [u64; 3] = [57, 60, 327];

#[derive(Debug)]
pub enum UpstreamError {
    NotFound,
    RateLimited { retry_after_seconds: u64 },
    Failed(String),
}

/// A German edition of a work: "Berserk" from Panini, its "Max" reissue, its eBook. Search
/// answers carry a short form; `/editions/{id}` adds the description and the source's tags.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Edition {
    pub id: u64,
    pub title: Option<String>,
    /// 0 German, 1 English, 2 Japanese. Volume answers leave it out.
    pub language: Option<i64>,
    /// 0 paperback, 1 hardcover, 2 flexcover, 3 floppy, 4 print, 5 eBook, 6 simulpub.
    pub format: Option<i64>,
    pub num_volumes: Option<i64>,
    /// Never filled in so far; read in case Manga-Passion starts to.
    pub age_rating: Option<serde_json::Value>,
    pub description: Option<String>,
    pub publishers: Option<Vec<Named>>,
    pub sources: Option<Vec<Source>>,
    pub cover: Option<String>,
    pub print: Option<bool>,
    pub digital: Option<bool>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct Named {
    pub name: Option<String>,
}

/// The original work an edition translates.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct Source {
    pub romaji: Option<String>,
    /// The title in its own script: "薬屋のひとりごと".
    pub title: Option<String>,
    /// 0 manga, 1 light novel, 2 other (artbooks, guides).
    #[serde(rename = "type")]
    pub kind: Option<i64>,
    pub country: Option<String>,
    pub contributors: Option<Vec<Credit>>,
    pub tags: Option<Vec<Tag>>,
}

/// A person on a work or volume. On a source the role is 0 story, 1 art, 2 editor; on a volume
/// it is 0 translator, 1 editor, 2 other, 3 artist, 4 author.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct Credit {
    pub contributor: Option<Contributor>,
    pub role: Option<i64>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct Contributor {
    pub name: Option<String>,
    pub visible: Option<bool>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct Tag {
    pub id: Option<u64>,
    pub name: Option<String>,
    /// 0 demographic, 1 genre; the rest describe a volume's extras.
    #[serde(rename = "type")]
    pub kind: Option<i64>,
}

/// One book of an edition. List answers leave out the ISBN, description and credits; only
/// `/volumes/{id}` has them.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Volume {
    pub id: u64,
    pub number: Option<f64>,
    /// The last volume a box or omnibus holds: 91 to 104.
    pub last_number: Option<f64>,
    pub number_display: Option<String>,
    /// 0 date known, 1 out but date unknown, 2 announced without a date, 3 cancelled.
    pub status: Option<i64>,
    pub pages: Option<i64>,
    pub age_rating: Option<serde_json::Value>,
    /// 0 first, 1 last, 2 all in one, 3 special.
    #[serde(rename = "type")]
    pub kind: Option<i64>,
    /// 0 special edition, 1 slipcase, 2 box, 3 bundle.
    pub special_type: Option<i64>,
    pub year: Option<i64>,
    pub month: Option<i64>,
    pub day: Option<i64>,
    pub description: Option<String>,
    pub isbn10: Option<String>,
    pub isbn13: Option<String>,
    /// A volume's own name, which the edition's number goes with: "Auftritt der Kurtisane".
    pub title: Option<String>,
    pub cover: Option<String>,
    pub contributors: Option<Vec<Credit>>,
    pub edition: Option<Edition>,
}

pub struct Client {
    base: String,
    http: reqwest::Client,
    gate: Gate,
}

impl Client {
    pub fn new(base: &str, user_agent: &str, max_concurrency: usize, interval: Duration) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::limited(3))
            .user_agent(user_agent)
            .build()
            .expect("could not build the HTTP client");
        Self {
            base: base.trim_end_matches('/').to_string(),
            http,
            gate: Gate::new(max_concurrency, interval),
        }
    }

    /// Editions whose title has a word of `query`, in Manga-Passion's order. With `adult_only`,
    /// only those whose work carries an adult tag.
    pub async fn search_editions(
        &self,
        query: &str,
        adult_only: bool,
    ) -> Result<Vec<Edition>, UpstreamError> {
        let per_page = EDITIONS_PER_SEARCH.to_string();
        let mut params = vec![("search", query.to_string()), ("itemsPerPage", per_page)];
        if adult_only {
            params.extend(
                ADULT_TAG_IDS
                    .iter()
                    .map(|id| ("sources.tags.id[]", id.to_string())),
            );
        }
        self.get("/editions", &params).await
    }

    pub async fn edition(&self, id: u64) -> Result<Edition, UpstreamError> {
        self.get(&format!("/editions/{id}"), &[]).await
    }

    /// One page of an edition's volumes, by number, unnumbered extras last.
    pub async fn volumes(&self, edition: u64, page: usize) -> Result<Vec<Volume>, UpstreamError> {
        self.get(
            &format!("/editions/{edition}/volumes"),
            &[
                ("itemsPerPage", VOLUMES_PER_PAGE.to_string()),
                ("page", page.to_string()),
                ("order[number]", "asc".to_string()),
            ],
        )
        .await
    }

    pub async fn volume(&self, id: u64) -> Result<Volume, UpstreamError> {
        self.get(&format!("/volumes/{id}"), &[]).await
    }

    pub fn interval(&self) -> Duration {
        self.gate.interval
    }

    async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T, UpstreamError> {
        let _permit = self.gate.enter().await?;
        // Errors drop the URL: it carries the title someone searched for.
        let failed = |error: reqwest::Error| UpstreamError::Failed(error.without_url().to_string());
        let mut res = self
            .http
            .get(format!("{}{path}", self.base))
            .query(query)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(failed)?;

        match res.status().as_u16() {
            404 => return Err(UpstreamError::NotFound),
            429 => {
                let retry_after_seconds = res
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.trim().parse::<u64>().ok())
                    .filter(|seconds| *seconds > 0)
                    .unwrap_or(60);
                self.gate.pause(Duration::from_secs(retry_after_seconds));
                return Err(UpstreamError::RateLimited {
                    retry_after_seconds,
                });
            }
            200..=299 => {}
            status => {
                return Err(UpstreamError::Failed(format!(
                    "manga-passion answered {status}"
                )))
            }
        }

        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(failed)? {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(UpstreamError::Failed(
                    "manga-passion answer too large".into(),
                ));
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|error| {
            UpstreamError::Failed(format!("manga-passion answer unreadable: {error}"))
        })
    }
}

/// At most `max_concurrency` requests in flight, each starting at least `interval` after the
/// last, across all callers. A caller that would wait more than 15 seconds is turned away.
pub struct Gate {
    slots: Semaphore,
    interval: Duration,
    next: Mutex<Instant>,
    /// Set when Manga-Passion answers 429; nothing is sent to it again before then.
    paused_until: Mutex<Option<Instant>>,
}

impl Gate {
    pub fn new(max_concurrency: usize, interval: Duration) -> Self {
        Self {
            slots: Semaphore::new(max_concurrency.max(1)),
            interval,
            next: Mutex::new(Instant::now()),
            paused_until: Mutex::new(None),
        }
    }

    pub async fn enter(&self) -> Result<tokio::sync::SemaphorePermit<'_>, UpstreamError> {
        self.check_paused()?;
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
