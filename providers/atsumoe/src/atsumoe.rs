use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::Deserialize;
use tokio::sync::{Semaphore, SemaphorePermit};

/// A series page with all its tags is about 120 KB; the genre list with every tag about 650 KB.
const MAX_BODY_BYTES: usize = 8 << 20;

/// Longer than this in the queue and the caller is told to come back later instead.
const MAX_QUEUE_WAIT: Duration = Duration::from_secs(15);

/// Genre names change about never; the list is fetched again after a day.
const GENRE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// After a failed genre fetch, searches go on without genre names for this long.
const GENRE_RETRY: Duration = Duration::from_secs(5 * 60);

/// The fields a search asks the search index for; the rest of a document is not sent.
const SEARCH_FIELDS: &str = "id,title,englishTitle,otherNames,authors,synopsis,genreIds,poster,\
type,medium,isAdult,status,year,releaseYear,mbRating";

#[derive(Debug)]
pub enum UpstreamError {
    NotFound,
    RateLimited { retry_after_seconds: u64 },
    Failed(String),
}

/// A series as the site's search index (Typesense) holds it.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SearchDoc {
    pub id: String,
    pub title: Option<String>,
    pub english_title: Option<String>,
    pub other_names: Option<Vec<String>>,
    /// Story and art credits together, without their roles.
    pub authors: Option<Vec<String>>,
    pub synopsis: Option<String>,
    pub genre_ids: Option<Vec<String>>,
    /// `/static/posters/<name>.jpg`, on the CDN.
    pub poster: Option<String>,
    /// `Manga`, `Manhwa`, `Manhua`, `OEL` or `Other`.
    #[serde(rename = "type")]
    pub kind: Option<String>,
    /// `Comic` or `Novel`.
    pub medium: Option<String>,
    pub is_adult: bool,
    pub status: Option<String>,
    pub year: Option<i64>,
    pub release_year: Option<i64>,
    /// Out of 10.
    pub mb_rating: Option<f64>,
}

#[derive(Deserialize)]
struct SearchBody {
    #[serde(default)]
    hits: Vec<SearchHit>,
}

#[derive(Deserialize)]
struct SearchHit {
    document: SearchDoc,
}

/// The series page the site shows at `/manga/<id>`.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Page {
    pub id: String,
    pub title: Option<String>,
    pub english_title: Option<String>,
    pub other_names: Option<Vec<String>>,
    pub authors: Option<Vec<Credit>>,
    pub genres: Option<Vec<Named>>,
    pub tags: Option<Vec<Tag>>,
    pub synopsis: Option<String>,
    /// Milliseconds since 1970; only the year is meaningful.
    pub released: Option<i64>,
    pub poster: Option<Image>,
    pub status: Option<String>,
    /// Out of 10.
    pub avg_rating: Option<f64>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub medium: Option<String>,
    pub is_adult: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Credit {
    pub name: Option<String>,
    /// `Author`, `Artist` or `Unknown`.
    #[serde(rename = "type")]
    pub role: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Named {
    pub id: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Tag {
    pub name: Option<String>,
    /// `Defining`, `Core`, `Recurrent`, `Incidental` or `Unweighted`.
    pub weight: Option<String>,
    pub is_spoiler: bool,
}

/// Paths on the CDN, relative to its `/static/`.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Image {
    pub image: Option<String>,
    pub large_image: Option<String>,
    pub medium_image: Option<String>,
}

#[derive(Deserialize)]
struct PageBody {
    #[serde(rename = "mangaPage")]
    manga_page: Option<Page>,
}

/// One volume of a series: its number, often a cover, sometimes a title, rarely an ISBN or date.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Volume {
    pub number: Option<f64>,
    pub title: Option<String>,
    /// Milliseconds since 1970, or a date.
    pub released_at: Option<serde_json::Value>,
    pub released_en_at: Option<serde_json::Value>,
    pub isbn: Option<String>,
    pub isbn_en: Option<String>,
    pub cover: Option<Image>,
}

#[derive(Deserialize)]
struct VolumesBody {
    #[serde(default)]
    volumes: Vec<Volume>,
}

#[derive(Deserialize)]
struct FiltersBody {
    #[serde(default)]
    genres: Vec<Named>,
}

pub type Genres = Arc<HashMap<String, String>>;

pub struct Client {
    base: String,
    http: reqwest::Client,
    gate: Gate,
    genres: tokio::sync::Mutex<Option<(Instant, Genres)>>,
}

impl Client {
    pub fn new(base: &str, user_agent: &str, interval: Duration, concurrency: usize) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::limited(3))
            .user_agent(user_agent)
            .build()
            .expect("could not build the HTTP client");
        Self {
            base: base.trim_end_matches('/').to_string(),
            http,
            gate: Gate::new(interval, concurrency),
            genres: tokio::sync::Mutex::new(None),
        }
    }

    /// Searches titles, English titles, other names and authors, as the site's own search box
    /// does, with the same field weights and typo tolerance.
    pub async fn search(
        &self,
        query: &str,
        limit: usize,
        exclude_adult: bool,
    ) -> Result<Vec<SearchDoc>, UpstreamError> {
        let filter = if exclude_adult {
            "hidden:!=true && isAdult:=false"
        } else {
            "hidden:!=true"
        };
        let limit = limit.to_string();
        let body: SearchBody = self
            .get(
                "/collections/manga/documents/search",
                &[
                    ("q", query),
                    ("query_by", "title,englishTitle,otherNames,authors,acronyms"),
                    ("query_by_weights", "4,3,2,2,1"),
                    ("num_typos", "4,3,2,1,0"),
                    ("prefix", "true,true,true,true,false"),
                    ("infix", "off,off,fallback,off,off"),
                    ("include_fields", SEARCH_FIELDS),
                    ("highlight_fields", "none"),
                    ("filter_by", filter),
                    ("page", "1"),
                    ("per_page", &limit),
                ],
            )
            .await?;
        Ok(body.hits.into_iter().map(|hit| hit.document).collect())
    }

    pub async fn page(&self, id: &str) -> Result<Page, UpstreamError> {
        let body: PageBody = self.get("/api/manga/page", &[("id", id)]).await?;
        body.manga_page.ok_or(UpstreamError::NotFound)
    }

    pub async fn volumes(&self, id: &str) -> Result<Vec<Volume>, UpstreamError> {
        let body: VolumesBody = self.get("/api/volumes", &[("mangaId", id)]).await?;
        Ok(body.volumes)
    }

    /// Genre names by id, for search results, which carry only the ids. Fetched once a day; when
    /// the site does not answer, searches go on without genres rather than fail.
    pub async fn genres(&self) -> Genres {
        let mut cached = self.genres.lock().await;
        if let Some((until, genres)) = cached.as_ref() {
            if Instant::now() < *until {
                return genres.clone();
            }
        }
        let (ttl, genres) = match self
            .get::<FiltersBody>("/api/explore/availableFilters", &[])
            .await
        {
            Ok(body) => (
                GENRE_TTL,
                body.genres
                    .into_iter()
                    .filter_map(|g| Some((g.id?, g.name?)))
                    .collect(),
            ),
            Err(err) => {
                eprintln!("[provider.genres] [fail] error={err:?} - searching without genre names");
                (GENRE_RETRY, HashMap::new())
            }
        };
        let genres = Arc::new(genres);
        *cached = Some((Instant::now() + ttl, genres.clone()));
        genres
    }

    async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, UpstreamError> {
        let _permit = self.gate.enter().await?;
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
                    "atsu.moe answered {status} for {path}"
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
                return Err(UpstreamError::Failed("atsu.moe answer too large".into()));
            }
            body.extend_from_slice(&chunk);
        }
        // A bot check answers with an HTML page, which fails here and so counts as a failure.
        serde_json::from_slice(&body)
            .map_err(|error| UpstreamError::Failed(format!("atsu.moe answer unreadable: {error}")))
    }
}

/// At most `concurrency` requests in flight, their starts at least `interval` apart.
pub struct Gate {
    permits: Semaphore,
    pacer: Pacer,
}

impl Gate {
    pub fn new(interval: Duration, concurrency: usize) -> Self {
        Self {
            permits: Semaphore::new(concurrency.max(1)),
            pacer: Pacer::new(interval),
        }
    }

    pub async fn enter(&self) -> Result<SemaphorePermit<'_>, UpstreamError> {
        let permit = tokio::time::timeout(MAX_QUEUE_WAIT, self.permits.acquire())
            .await
            .map_err(|_| UpstreamError::RateLimited {
                retry_after_seconds: MAX_QUEUE_WAIT.as_secs(),
            })?
            .map_err(|_| UpstreamError::Failed("request gate closed".into()))?;
        self.pacer.wait().await?;
        Ok(permit)
    }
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
