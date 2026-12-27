use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT, CONTENT_TYPE, LOCATION, RETRY_AFTER,
};
use reqwest::{Client, Method, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio::time::{sleep_until, Instant};

use crate::logging::Logger;
use crate::mapping::{self, Book, BookMetadata, Release, RolePerson};
use crate::VERSION;

pub const MIN_CALL_INTERVAL: Duration = Duration::from_millis(300);

const MAX_RETRY_AFTER_SECONDS: u64 = 24 * 60 * 60;
const MAX_BODY_BYTES: usize = 8 << 20;
const MAX_HYDRATED_BOOKS: usize = 5;
const MAX_ISBN_PAGES: usize = 10;
const MAX_MERGE_HOPS: usize = 3;
const BOOK_INCLUDE_VALUE: &str = "people,releases,series,genres,images";

#[derive(Debug, Clone, PartialEq)]
pub enum SourceError {
    NotFound,
    RateLimited { retry_after_seconds: Option<u64> },
    Unauthorized { status: u16 },
    Failed(String),
}

async fn before_deadline<T>(
    deadline: Instant,
    future: impl Future<Output = Result<T, SourceError>>,
) -> Result<T, SourceError> {
    tokio::time::timeout_at(deadline, future)
        .await
        .map_err(|_| SourceError::Failed("audiobookdb request timed out".to_string()))?
}

#[derive(Debug, Default, Clone, Serialize, PartialEq)]
pub struct SearchAnswer {
    pub matches: Vec<BookMetadata>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Query {
    pub title: String,
    pub author: String,
    pub isbn: String,
    pub asin: String,
    pub limit: usize,
}

#[derive(Debug, Default, Deserialize)]
struct SearchHit {
    id: Option<String>,
    people: Option<Vec<RolePerson>>,
}

#[derive(Debug, Default, Deserialize)]
struct ReleaseRow {
    id: Option<String>,
}

#[derive(Debug)]
struct RawResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

struct ProofState {
    verified: bool,
}

struct LimiterState {
    next: Instant,
    cooldown_until: Option<Instant>,
}

struct Limiter {
    interval: Duration,
    state: Mutex<LimiterState>,
}

struct LimiterGuard<'a> {
    guard: tokio::sync::MutexGuard<'a, LimiterState>,
}

impl Limiter {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            state: Mutex::new(LimiterState {
                next: Instant::now(),
                cooldown_until: None,
            }),
        }
    }

    async fn acquire(&self) -> Result<LimiterGuard<'_>, SourceError> {
        let mut state = self.state.lock().await;
        let now = Instant::now();
        if let Some(until) = state.cooldown_until {
            if until > now {
                let remaining = until.duration_since(now);
                let seconds = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
                return Err(SourceError::RateLimited {
                    retry_after_seconds: Some(seconds.max(1)),
                });
            }
            state.cooldown_until = None;
        }
        if state.next > now {
            sleep_until(state.next).await;
        }
        let start = Instant::now();
        state.next = start + self.interval;
        Ok(LimiterGuard { guard: state })
    }
}

impl LimiterGuard<'_> {
    fn set_cooldown(&mut self, delay: Duration) {
        let Some(until) = Instant::now().checked_add(delay) else {
            return;
        };
        let state = &mut *self.guard;
        if state.cooldown_until.is_none_or(|current| current < until) {
            state.cooldown_until = Some(until);
        }
        if state.next < until {
            state.next = until;
        }
    }
}

pub struct AudioBookDb {
    base: String,
    api_key: HeaderValue,
    http: Client,
    limiter: Limiter,
    proof: Mutex<ProofState>,
    logger: Logger,
}

impl AudioBookDb {
    pub fn new(
        base_url: &str,
        api_key: &str,
        min_interval: Duration,
        http_timeout: Duration,
        logger: Logger,
    ) -> Self {
        let base = base_url.trim_end_matches('/').to_string();
        let http = Client::builder()
            .timeout(http_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(format!(
                "bookorbit-audiobookdb-provider/{VERSION} (+https://github.com/bookorbit/bookorbit-metadata-providers)"
            ))
            .build()
            .expect("could not build the HTTP client");
        let api_key = HeaderValue::from_str(api_key.trim())
            .expect("AUDIOBOOKDB_API_KEY must be a valid HTTP header value");
        Self {
            base,
            api_key,
            http,
            limiter: Limiter::new(min_interval),
            proof: Mutex::new(ProofState { verified: false }),
            logger,
        }
    }

    pub async fn ensure_proof(&self) -> Result<(), SourceError> {
        let mut state = self.proof.lock().await;
        if state.verified {
            return Ok(());
        }
        match self.check_proof().await {
            Ok(()) => {
                state.verified = true;
                self.logger
                    .line("[provider] [proof] [ok] AudiobookDB API key verified");
                Ok(())
            }
            Err(error) => {
                let reason = proof_reason(&error);
                self.logger
                    .line(&format!("[provider] [proof] [fail] reason={reason}"));
                if matches!(
                    &error,
                    SourceError::RateLimited { .. } | SourceError::Unauthorized { .. }
                ) {
                    Err(error)
                } else {
                    Err(SourceError::Failed(format!(
                        "AudiobookDB credential proof failed: {reason}"
                    )))
                }
            }
        }
    }

    async fn check_proof(&self) -> Result<(), SourceError> {
        let url = Url::parse(&format!("{}/auth/quota", self.base))
            .map_err(|_| SourceError::Failed("invalid base URL".to_string()))?;
        let response = self
            .send(Method::GET, url, None)
            .await
            .map_err(|error| match error {
                SourceError::RateLimited { .. } => error,
                SourceError::NotFound => {
                    SourceError::Failed("quota check answered 404".to_string())
                }
                SourceError::Unauthorized { status } => SourceError::Failed(format!(
                    "configured AudiobookDB API key rejected (status={status})"
                )),
                SourceError::Failed(message) => SourceError::Failed(message),
            })?;
        if response.status != StatusCode::OK {
            return Err(SourceError::Failed(format!(
                "quota check answered {}",
                response.status.as_u16()
            )));
        }
        let quota: Value = serde_json::from_slice(&response.body).map_err(|error| {
            SourceError::Failed(format!(
                "audiobookdb credential proof answer unreadable: {}",
                describe_json_error(&error)
            ))
        })?;
        let Some(object) = quota.as_object() else {
            return Err(SourceError::Failed(
                "quota response is not a JSON object".to_string(),
            ));
        };
        if object.get("scope").and_then(Value::as_str) != Some("api_key") {
            return Err(SourceError::Failed(
                "quota response is not an API-key response".to_string(),
            ));
        }
        let scopes = match object.get("grantedScopes") {
            None => None,
            Some(Value::Array(scopes)) => Some(scopes),
            Some(_) => {
                return Err(SourceError::Failed(
                    "grantedScopes is not an array".to_string(),
                ));
            }
        };
        if let Some(scopes) = scopes {
            let has_read = scopes
                .iter()
                .any(|scope| scope.as_str() == Some("catalog:read"));
            let has_search = scopes
                .iter()
                .any(|scope| scope.as_str() == Some("catalog:search"));
            if !has_read || !has_search {
                return Err(SourceError::Failed(
                    "configured API key lacks required catalog scopes".to_string(),
                ));
            }
        }
        Ok(())
    }

    pub async fn search(
        &self,
        query: &Query,
        deadline: Instant,
    ) -> Result<SearchAnswer, SourceError> {
        let asin = query.asin.trim();
        if !asin.is_empty() {
            return self.search_asin(asin, deadline).await;
        }
        if !query.isbn.trim().is_empty() {
            return self.search_isbn(query, deadline).await;
        }
        self.search_title(query, deadline).await
    }

    async fn search_asin(
        &self,
        asin: &str,
        deadline: Instant,
    ) -> Result<SearchAnswer, SourceError> {
        if !is_valid_asin(asin) {
            return Ok(SearchAnswer::default());
        }
        let asin = asin.to_ascii_uppercase();
        before_deadline(deadline, self.ensure_proof()).await?;
        let book = match before_deadline(deadline, self.fetch_external_audible(&asin)).await {
            Ok(book) => book,
            Err(SourceError::NotFound) => return Ok(SearchAnswer::default()),
            Err(error) => return Err(error),
        };
        if book.is_hidden == Some(true) {
            return Ok(SearchAnswer::default());
        }
        ensure_book_title(&book)?;
        let Some(matched_release_id) = book
            .matched_release_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return Ok(SearchAnswer::default());
        };
        let matches = mapping::map_release_by_id(&book, matched_release_id)
            .into_iter()
            .collect();
        Ok(SearchAnswer {
            matches,
            partial: false,
        })
    }

    async fn search_title(
        &self,
        query: &Query,
        deadline: Instant,
    ) -> Result<SearchAnswer, SourceError> {
        let title = query.title.trim();
        let author = query.author.trim();
        // AudiobookDB takes three bytes or more, or anything with a letter or digit.
        if title.len() < 3 && !title.chars().any(char::is_alphanumeric) {
            return Ok(SearchAnswer::default());
        }

        before_deadline(deadline, self.ensure_proof()).await?;
        let mut book_ids = self.find_books(title, author, deadline).await?;
        // A search returns ten books at most, so a common title can leave the author's own out.
        if book_ids.is_empty() && !author.is_empty() {
            let both = format!("{title} {author}");
            book_ids = self.find_books(&both, author, deadline).await?;
        }
        if book_ids.is_empty() {
            return Ok(SearchAnswer::default());
        }

        let cap = query.limit.clamp(1, 50);
        let mut matches = Vec::new();
        let mut seen_releases = HashSet::new();
        let mut succeeded = 0usize;
        let mut failed = 0usize;
        let mut last_failure = None;

        for book_id in book_ids {
            if matches.len() >= cap {
                break;
            }
            if Instant::now() >= deadline {
                failed += 1;
                last_failure = Some(SourceError::Failed(
                    "audiobookdb search timed out".to_string(),
                ));
                break;
            }
            match before_deadline(deadline, self.fetch_book(&book_id)).await {
                Ok(book) => {
                    if book.is_hidden == Some(true) {
                        continue;
                    }
                    if let Err(error) = ensure_book_title(&book) {
                        failed += 1;
                        last_failure = Some(error);
                        continue;
                    }
                    succeeded += 1;
                    let authors = mapping::book_authors(&book);
                    if !mapping::author_matches_request(author, &authors) {
                        continue;
                    }
                    let remaining = cap.saturating_sub(matches.len());
                    for candidate in mapping::map_book_with_limit(&book, remaining) {
                        if matches.len() >= cap {
                            break;
                        }
                        if seen_releases.insert(candidate.provider_id.clone()) {
                            matches.push(candidate);
                        }
                    }
                }
                Err(SourceError::NotFound) => continue,
                Err(error @ SourceError::RateLimited { .. })
                | Err(error @ SourceError::Unauthorized { .. }) => return Err(error),
                Err(error) => {
                    failed += 1;
                    last_failure = Some(error);
                    if Instant::now() >= deadline {
                        break;
                    }
                }
            }
        }

        if failed > 0 && succeeded == 0 {
            return Err(last_failure.unwrap_or_else(|| {
                SourceError::Failed("all audiobookdb book lookups failed".to_string())
            }));
        }

        Ok(SearchAnswer {
            matches,
            partial: failed > 0,
        })
    }

    /// The books a search for `text` finds by `author`, best first, no more than get hydrated.
    async fn find_books(
        &self,
        text: &str,
        author: &str,
        deadline: Instant,
    ) -> Result<Vec<String>, SourceError> {
        let hits = before_deadline(deadline, self.fetch_search_hits(text)).await?;
        let valid: Vec<(&str, &SearchHit)> = hits
            .iter()
            .filter_map(|hit| {
                let id = hit.id.as_deref()?.trim();
                mapping::is_valid_id(id).then_some((id, hit))
            })
            .collect();
        if valid.is_empty() && !hits.is_empty() {
            return Err(SourceError::Failed(
                "audiobookdb search returned no valid book ids".to_string(),
            ));
        }
        let mut seen = HashSet::new();
        Ok(valid
            .into_iter()
            .filter(|(_, hit)| {
                let authors = mapping::author_names(hit.people.as_deref().unwrap_or_default());
                mapping::author_matches_request(author, &authors)
            })
            .filter(|(id, _)| seen.insert(*id))
            .map(|(id, _)| id.to_string())
            .take(MAX_HYDRATED_BOOKS)
            .collect())
    }

    async fn hydrate_release(
        &self,
        release_id: &str,
        deadline: Instant,
        cached_books: Option<&mut HashMap<String, Option<Arc<Book>>>>,
        reject_hidden_parent: bool,
    ) -> Result<Option<BookMetadata>, SourceError> {
        let detail = match before_deadline(deadline, self.fetch_release(release_id)).await {
            Ok(release) => release,
            Err(SourceError::NotFound) => return Ok(None),
            Err(error) => return Err(error),
        };
        // A merged release answers as the one that survived it.
        let release_id = detail.id.as_deref().map(str::trim).unwrap_or_default();
        if detail.is_hidden == Some(true)
            || (reject_hidden_parent
                && detail.book.as_ref().and_then(|book| book.is_hidden) == Some(true))
        {
            return Ok(None);
        }
        let Some(book_id) = detail
            .book
            .as_ref()
            .and_then(|book| book.id.as_deref())
            .map(str::trim)
            .filter(|id| mapping::is_valid_id(id))
        else {
            return Ok(None);
        };
        let book: Option<Arc<Book>> = if let Some(cache) = cached_books {
            if let Some(cached) = cache.get(book_id) {
                cached.clone()
            } else {
                let fetched = match before_deadline(deadline, self.fetch_book(book_id)).await {
                    Ok(book) => Some(Arc::new(book)),
                    Err(SourceError::NotFound) => None,
                    Err(error) => return Err(error),
                };
                cache.insert(book_id.to_string(), fetched.clone());
                fetched
            }
        } else {
            match before_deadline(deadline, self.fetch_book(book_id)).await {
                Ok(book) => Some(Arc::new(book)),
                Err(SourceError::NotFound) => None,
                Err(error) => return Err(error),
            }
        };
        let Some(book) = book else {
            return Ok(None);
        };
        if book.is_hidden == Some(true) {
            return Ok(None);
        }
        ensure_book_title(&book)?;
        let Some(mut candidate) = mapping::map_release_by_id(book.as_ref(), release_id) else {
            return Ok(None);
        };
        if candidate.abridged.is_none() {
            candidate.abridged = detail.abridged;
        }
        Ok(Some(candidate))
    }

    async fn search_isbn(
        &self,
        query: &Query,
        deadline: Instant,
    ) -> Result<SearchAnswer, SourceError> {
        before_deadline(deadline, self.ensure_proof()).await?;
        let cap = query.limit.clamp(1, 50);
        let release_ids = self.isbn_release_ids(query.isbn.trim(), deadline).await?;
        if release_ids.is_empty() {
            return Ok(SearchAnswer::default());
        }

        let mut book_cache: HashMap<String, Option<Arc<Book>>> = HashMap::new();
        let mut matches = Vec::new();
        let mut seen = HashSet::new();
        let mut last_failure = None;
        for release_id in release_ids {
            if matches.len() >= cap {
                break;
            }
            if Instant::now() >= deadline {
                last_failure = Some(SourceError::Failed(
                    "audiobookdb search timed out".to_string(),
                ));
                break;
            }
            let hydrated = self
                .hydrate_release(&release_id, deadline, Some(&mut book_cache), false)
                .await;
            match hydrated {
                Ok(Some(candidate)) => {
                    // Two merged releases can lead to the same survivor.
                    if seen.insert(candidate.provider_id.clone()) {
                        matches.push(candidate);
                    }
                }
                Ok(None) => {}
                Err(
                    error @ (SourceError::RateLimited { .. } | SourceError::Unauthorized { .. }),
                ) => return Err(error),
                Err(error) => last_failure = Some(error),
            }
        }
        // With nothing to show, a failure is an error rather than an empty answer.
        match last_failure {
            Some(error) if matches.is_empty() => Err(error),
            failure => Ok(SearchAnswer {
                matches,
                partial: failure.is_some(),
            }),
        }
    }

    async fn isbn_release_ids(
        &self,
        isbn: &str,
        deadline: Instant,
    ) -> Result<Vec<String>, SourceError> {
        let mut ids = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor: Option<String> = None;

        for _page in 0..MAX_ISBN_PAGES {
            if ids.len() >= MAX_HYDRATED_BOOKS {
                break;
            }
            if Instant::now() >= deadline {
                return Err(SourceError::Failed(
                    "audiobookdb request timed out".to_string(),
                ));
            }
            let mut url = Url::parse(&format!("{}/releases", self.base))
                .map_err(|_| SourceError::Failed("invalid audiobookdb base URL".to_string()))?;
            {
                let mut pairs = url.query_pairs_mut();
                pairs.append_pair("isbn", isbn);
                pairs.append_pair("take", "100");
                if let Some(cursor) = cursor.as_deref() {
                    pairs.append_pair("cursor", cursor);
                }
            }
            let response = before_deadline(deadline, self.send(Method::GET, url, None)).await?;
            let next_cursor = response
                .headers
                .get("x-next-cursor")
                .and_then(|value| value.to_str().ok())
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty());
            let rows: Vec<ReleaseRow> =
                self.decode_json(response, "release list")
                    .map_err(|error| match error {
                        SourceError::NotFound => {
                            SourceError::Failed("audiobookdb release list answered 404".to_string())
                        }
                        other => other,
                    })?;
            for row in rows {
                let Some(id) = row
                    .id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| mapping::is_valid_id(id))
                else {
                    continue;
                };
                if seen.insert(id.to_string()) {
                    ids.push(id.to_string());
                    if ids.len() >= MAX_HYDRATED_BOOKS {
                        break;
                    }
                }
            }
            if ids.len() >= MAX_HYDRATED_BOOKS {
                break;
            }
            match next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(ids)
    }

    pub async fn lookup(
        &self,
        id: &str,
        deadline: Instant,
    ) -> Result<Option<BookMetadata>, SourceError> {
        if !mapping::is_valid_id(id) {
            return Ok(None);
        }
        before_deadline(deadline, self.ensure_proof()).await?;
        self.hydrate_release(id, deadline, None, true).await
    }

    async fn fetch_external_audible(&self, asin: &str) -> Result<Book, SourceError> {
        let encoded = percent_encode_path(asin);
        let url = Url::parse(&format!(
            "{}/audiobooks/external/audible/{encoded}",
            self.base
        ))
        .map_err(|_| SourceError::Failed("invalid audiobookdb base URL".to_string()))?;
        let response = self.send(Method::GET, url, None).await?;
        self.decode_json(response, "audible asin")
    }

    async fn fetch_search_hits(&self, query: &str) -> Result<Vec<SearchHit>, SourceError> {
        let url = Url::parse(&format!("{}/search", self.base))
            .map_err(|_| SourceError::Failed("invalid audiobookdb base URL".to_string()))?;
        let response = self
            .send(
                Method::POST,
                url,
                Some(json!({ "q": query, "type": "books" })),
            )
            .await?;
        self.decode_json(response, "search")
            .map_err(|error| match error {
                SourceError::NotFound => {
                    SourceError::Failed("audiobookdb search answered 404".to_string())
                }
                other => other,
            })
    }

    async fn fetch_book(&self, id: &str) -> Result<Book, SourceError> {
        let include = format!("?include={BOOK_INCLUDE_VALUE}");
        let book: Book = self.fetch_record("books", id, &include, "book").await?;
        if book.merged_into.is_some() {
            return Err(SourceError::Failed(
                "audiobookdb book response is merged".to_string(),
            ));
        }
        let valid_id = book
            .id
            .as_deref()
            .map(str::trim)
            .is_some_and(mapping::is_valid_id);
        if !valid_id {
            return Err(SourceError::Failed(
                "audiobookdb book response is malformed".to_string(),
            ));
        }
        Ok(book)
    }

    async fn fetch_release(&self, id: &str) -> Result<Release, SourceError> {
        let release: Release = self.fetch_record("releases", id, "", "release").await?;
        let valid_id = release
            .id
            .as_deref()
            .map(str::trim)
            .is_some_and(mapping::is_valid_id);
        if !valid_id {
            return Err(SourceError::Failed(
                "audiobookdb release response is malformed".to_string(),
            ));
        }
        Ok(release)
    }

    /// One book or release by id. A merged record answers with a redirect to the survivor. Only the
    /// id is read from `Location`, and it is requested on the configured base, so the key goes
    /// nowhere else.
    async fn fetch_record<T: DeserializeOwned>(
        &self,
        collection: &str,
        id: &str,
        query: &str,
        operation: &str,
    ) -> Result<T, SourceError> {
        let mut id = id.to_string();
        for _ in 0..=MAX_MERGE_HOPS {
            let encoded = percent_encode_path(&id);
            let url = Url::parse(&format!("{}/{collection}/{encoded}{query}", self.base))
                .map_err(|_| SourceError::Failed("invalid audiobookdb base URL".to_string()))?;
            let response = self.send(Method::GET, url, None).await?;
            match survivor_id(&response, collection) {
                Some(survivor) if survivor != id => id = survivor,
                _ => return self.decode_json(response, operation),
            }
        }
        Err(SourceError::Failed(format!(
            "audiobookdb {operation} redirected too many times"
        )))
    }

    async fn send(
        &self,
        method: Method,
        url: Url,
        body: Option<Value>,
    ) -> Result<RawResponse, SourceError> {
        let mut permit = self.limiter.acquire().await?;
        let mut request = self
            .http
            .request(method, url)
            .header(HeaderName::from_static("x-api-key"), self.api_key.clone())
            .header(ACCEPT, HeaderValue::from_static("application/json"));
        if let Some(body) = body {
            request = request
                .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
                .body(serde_json::to_vec(&body).map_err(|error| {
                    SourceError::Failed(format!("could not encode request body: {error}"))
                })?);
        }
        let mut response = request
            .send()
            .await
            .map_err(|error| self.transport_failed(&error, "request"))?;
        let status = response.status();
        let headers = response.headers().clone();
        if status == StatusCode::TOO_MANY_REQUESTS {
            let retry_after_seconds = parse_retry_after(&headers, SystemTime::now())
                .map(|seconds| seconds.min(MAX_RETRY_AFTER_SECONDS));
            if let Some(seconds) = retry_after_seconds {
                if seconds > 0 {
                    permit.set_cooldown(Duration::from_secs(seconds));
                }
            }
            return Err(SourceError::RateLimited {
                retry_after_seconds,
            });
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            self.logger.line(&format!(
                "[provider] [upstream] [fail] configured AudiobookDB API key rejected (status={}) - audiobookdb request failed",
                status.as_u16()
            ));
            return Err(SourceError::Unauthorized {
                status: status.as_u16(),
            });
        }
        let mut body = Vec::new();
        if status.is_success() {
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|error| self.transport_failed(&error, "response"))?
            {
                if body.len() + chunk.len() > MAX_BODY_BYTES {
                    return Err(SourceError::Failed(
                        "audiobookdb answer too large".to_string(),
                    ));
                }
                body.extend_from_slice(&chunk);
            }
        }
        Ok(RawResponse {
            status,
            headers,
            body,
        })
    }

    fn decode_json<T: DeserializeOwned>(
        &self,
        response: RawResponse,
        operation: &str,
    ) -> Result<T, SourceError> {
        if response.status == StatusCode::NOT_FOUND {
            return Err(SourceError::NotFound);
        }
        if !response.status.is_success() {
            return Err(SourceError::Failed(format!(
                "audiobookdb {operation} answered {}",
                response.status.as_u16()
            )));
        }
        serde_json::from_slice(&response.body).map_err(|error| {
            SourceError::Failed(format!(
                "audiobookdb {operation} answer unreadable: {}",
                describe_json_error(&error)
            ))
        })
    }

    fn transport_failed(&self, error: &reqwest::Error, operation: &str) -> SourceError {
        let reason = if error.is_timeout() {
            "timed out"
        } else if error.is_connect() {
            "connect failed"
        } else if error.is_redirect() {
            "redirect refused or too many redirects"
        } else if error.is_body() {
            "response read failed"
        } else if error.is_decode() {
            "response decode failed"
        } else {
            "transport error"
        };
        SourceError::Failed(format!("audiobookdb {operation} {reason}"))
    }
}

/// The id a redirect within `collection` points at.
fn survivor_id(response: &RawResponse, collection: &str) -> Option<String> {
    if !response.status.is_redirection() {
        return None;
    }
    let location = response.headers.get(LOCATION)?.to_str().ok()?;
    let path = location.split(['?', '#']).next()?.trim_end_matches('/');
    let mut segments = path.rsplit('/');
    let id = segments.next()?;
    (segments.next() == Some(collection) && mapping::is_valid_id(id)).then(|| id.to_string())
}

pub fn parse_retry_after(headers: &HeaderMap, now: SystemTime) -> Option<u64> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return raw.parse::<u64>().ok();
    }
    let date = httpdate::parse_http_date(raw).ok()?;
    let duration = date.duration_since(now).unwrap_or(Duration::ZERO);
    let seconds = duration.as_secs() + u64::from(duration.subsec_nanos() > 0);
    Some(seconds)
}

fn proof_reason(error: &SourceError) -> String {
    match error {
        SourceError::RateLimited {
            retry_after_seconds,
        } => format!("quota check was rate limited (retry_after_seconds={retry_after_seconds:?})"),
        SourceError::NotFound => "quota check answered 404".to_string(),
        SourceError::Unauthorized { status } => {
            format!("configured AudiobookDB API key rejected (status={status})")
        }
        SourceError::Failed(message) => message.clone(),
    }
}

fn ensure_book_title(book: &Book) -> Result<(), SourceError> {
    if book
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .is_none()
    {
        return Err(SourceError::Failed(
            "audiobookdb book response is missing title".to_string(),
        ));
    }
    Ok(())
}

fn describe_json_error(error: &serde_json::Error) -> String {
    let category = match error.classify() {
        serde_json::error::Category::Io => "io",
        serde_json::error::Category::Syntax => "syntax",
        serde_json::error::Category::Data => "data",
        serde_json::error::Category::Eof => "eof",
    };
    format!(
        "{category} error at line {} column {}",
        error.line(),
        error.column()
    )
}

fn is_valid_asin(input: &str) -> bool {
    input.len() == 10 && input.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn percent_encode_path(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            output.push(char::from(byte));
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use reqwest::header::HeaderValue;
    use tokio::sync::mpsc;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn limiter_spaces_call_starts_by_the_full_interval() {
        let limiter = Limiter::new(Duration::from_millis(300));
        let start = Instant::now();
        let first = limiter.acquire().await;
        assert_eq!(Instant::now().duration_since(start), Duration::ZERO);
        drop(first);
        let second = limiter.acquire().await;
        assert_eq!(
            Instant::now().duration_since(start),
            Duration::from_millis(300)
        );
        drop(second);
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_limiter_waiter_never_acquires() {
        let limiter = Arc::new(Limiter::new(Duration::from_millis(300)));
        let held = limiter.acquire().await;
        let (sender, mut receiver) = mpsc::channel(1);
        let waiting_limiter = limiter.clone();
        let waiting = tokio::spawn(async move {
            let _guard = waiting_limiter.acquire().await;
            let _ = sender.send(()).await;
        });
        tokio::task::yield_now().await;
        waiting.abort();
        let _ = waiting.await;
        drop(held);
        tokio::time::advance(Duration::from_millis(600)).await;
        tokio::task::yield_now().await;
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn retry_after_parses_seconds_dates_and_elapsed_dates() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("30"));
        assert_eq!(parse_retry_after(&headers, now), Some(30));

        let future = httpdate::fmt_http_date(now + Duration::from_secs(45));
        headers.insert(RETRY_AFTER, HeaderValue::from_str(&future).unwrap());
        assert_eq!(parse_retry_after(&headers, now), Some(45));

        let past = httpdate::fmt_http_date(now - Duration::from_secs(10));
        headers.insert(RETRY_AFTER, HeaderValue::from_str(&past).unwrap());
        assert_eq!(parse_retry_after(&headers, now), Some(0));

        headers.insert(RETRY_AFTER, HeaderValue::from_static("not-a-date"));
        assert_eq!(parse_retry_after(&headers, now), None);
        headers.remove(RETRY_AFTER);
        assert_eq!(parse_retry_after(&headers, now), None);
    }

    #[test]
    fn json_error_descriptions_do_not_echo_upstream_values() {
        let secret = "SecretEchoedValue";
        let body = format!(r#"{{"id":"rYHaFMg86Yen","title":"Book","images":"{secret}"}}"#);
        let error = serde_json::from_str::<Book>(&body).unwrap_err();
        let described = describe_json_error(&error);
        assert!(described.contains("data error"));
        assert!(!described.contains(secret));
    }
}
