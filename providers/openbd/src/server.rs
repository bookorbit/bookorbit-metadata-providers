use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::mapping::{
    comparable, fold_width, is_comic, map_book, normalize_isbn, series_and_volume, split_volume,
    to_isbn13, volume_number, BookMetadata,
};
use crate::upstream::UpstreamError;
use crate::{ndl, openbd, Config, VERSION};

const DEFAULT_LIMIT: usize = 5;
const MAX_LIMIT: usize = 20;
/// How many catalogue records a title search reads to find the asked-for volume among them.
const NDL_COUNT: usize = 50;
/// NDL Search can take several seconds for a title it has not been asked for lately.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(30);

static BOOK_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]{9}[0-9Xx]$|^[0-9]{13}$").expect("valid pattern"));

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
    ndl: Arc<ndl::Client>,
    openbd: Arc<openbd::Client>,
}

#[derive(Serialize, Deserialize)]
pub struct SearchResponse {
    pub matches: Vec<BookMetadata>,
    /// Proposed: some of what the answer should hold could not be fetched, so it must not be
    /// cached as complete.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

pub fn routes(cfg: Arc<Config>, ndl: Arc<ndl::Client>, openbd: Arc<openbd::Client>) -> Router {
    Router::new()
        .route("/provider/info", get(info))
        .route("/search", get(search))
        .route("/book/{id}", get(lookup))
        .layer(middleware::from_fn(log_requests))
        .with_state(AppState { cfg, ndl, openbd })
}

async fn info(State(state): State<AppState>) -> Response {
    Json(json!({
        "name": "openBD",
        "version": VERSION,
        "authenticationRequired": state.cfg.auth_token.is_some(),
        // Proposed extensions.
        "key": "openbd",
        "mediaTypes": ["book", "comic"],
        "lookup": true,
        "idMaxLength": 13,
        "searchParams": ["query", "author", "isbn", "limit", "mediaType"],
        "supportedFields": [
            "title", "subtitle", "description", "cover", "authors", "publisher", "isbn",
            "publishedYear", "language", "pageCount", "seriesName", "seriesIndex", "genres"
        ],
        // No `bookUrlTemplate`: an ISBN is not a catalogue page. Every record carries its own.
        "coverShape": "portrait",
        // The blue of openBD's logo.
        "color": "#8cc9f0",
        // Every search waits on NDL Search, one request at a time.
        "rateLimit": {
            "maxConcurrency": 1,
            "minIntervalMs": state.cfg.ndl_interval.as_millis() as u64,
        },
    }))
    .into_response()
}

async fn search(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Some(denied) = deny_unauthorized(&state, &headers) {
        return denied;
    }
    let param = |key: &str| q.get(key).map(|v| v.trim()).unwrap_or_default();
    let (query, author) = (param("query"), param("author"));
    let isbn = normalize_isbn(param("isbn"));

    if param("mediaType") == "audiobook" {
        return Json(SearchResponse {
            matches: Vec::new(),
            partial: false,
        })
        .into_response();
    }
    if query.is_empty() && isbn.is_empty() {
        return error(StatusCode::BAD_REQUEST, "query is required");
    }

    let limit = parse_limit(param("limit"));
    let answer = tokio::time::timeout(SEARCH_TIMEOUT, async {
        if !isbn.is_empty() {
            let book = by_isbn(&state, &to_isbn13(&isbn)).await?;
            if book.is_some() || query.is_empty() {
                return Ok(SearchResponse {
                    matches: book.into_iter().collect(),
                    partial: false,
                });
            }
        }
        search_by_title(&state, query, author, param("mediaType"), limit).await
    })
    .await
    .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));

    match answer {
        Ok(answer) => Json(answer).into_response(),
        Err(err) => upstream_error(err),
    }
}

async fn lookup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw): Path<String>,
) -> Response {
    if let Some(denied) = deny_unauthorized(&state, &headers) {
        return denied;
    }
    let isbn = if BOOK_ID.is_match(&raw) {
        normalize_isbn(&raw)
    } else {
        String::new()
    };
    if isbn.is_empty() {
        return error(StatusCode::NOT_FOUND, "Not found");
    }
    let result = tokio::time::timeout(SEARCH_TIMEOUT, by_isbn(&state, &to_isbn13(&isbn)))
        .await
        .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));
    match result {
        Ok(Some(book)) => Json(book).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "Not found"),
        Err(err) => upstream_error(err),
    }
}

/// Both sources at once: the catalogue record and what the publisher supplied. A book either of
/// them knows is found; a failure of either fails the lookup, so a thin record is never cached
/// as the whole one.
async fn by_isbn(state: &AppState, isbn13: &str) -> Result<Option<BookMetadata>, UpstreamError> {
    let wanted = [isbn13.to_string()];
    let (record, supplied) = tokio::join!(state.ndl.by_isbn(isbn13), state.openbd.get(&wanted));
    let record = record?;
    let supplied = supplied?.remove(isbn13);
    if record.is_none() && supplied.is_none() {
        return Ok(None);
    }
    let book = map_book(isbn13, record.as_ref(), supplied.as_ref());
    Ok((!book.title.is_empty()).then_some(book))
}

async fn search_by_title(
    state: &AppState,
    query: &str,
    author: &str,
    media_type: &str,
    limit: usize,
) -> Result<SearchResponse, UpstreamError> {
    let (title, volume) = split_volume(query);
    let creator = creator_term(author);
    let with_volume = if volume.is_empty() {
        title.clone()
    } else {
        format!("{title} {volume}")
    };
    // Narrowest first. An author written in another script than the catalogue's, or a volume the
    // NDL has not catalogued, finds nothing, and the title alone still finds the series.
    let mut attempts = vec![(with_volume.clone(), creator.clone())];
    for attempt in [(with_volume, String::new()), (title.clone(), String::new())] {
        if !attempts.contains(&attempt) {
            attempts.push(attempt);
        }
    }
    let mut records = Vec::new();
    for (terms, creator) in attempts {
        records = state.ndl.search(&terms, &creator, NDL_COUNT).await?;
        if !records.is_empty() {
            break;
        }
    }

    let picked = pick(records, &title, &volume, media_type, limit);
    let isbns: Vec<String> = picked.iter().map(ndl::Record::isbn13).collect();
    // openBD only adds to the catalogue's records, so without it the answer is thinner, not
    // wrong; it is marked partial so it is not kept as the full answer.
    let (supplied, partial) = match state.openbd.get(&isbns).await {
        Ok(found) => (found, false),
        Err(err) => {
            eprintln!("[upstream] [fail] error={err:?} - openBD request failed");
            (HashMap::new(), true)
        }
    };
    let matches = picked
        .iter()
        .zip(&isbns)
        .map(|(record, isbn)| map_book(isbn, Some(record), supplied.get(isbn)))
        .filter(|book| !book.title.is_empty())
        .collect();
    Ok(SearchResponse { matches, partial })
}

/// Misses sort after hits: volume, medium, title, then the volume's number and the catalogue's
/// order.
type Rank = (bool, bool, bool, u64, usize);

/// The asked-for volume first, then the asked-for medium (a manga and its novel share a title),
/// then the series named exactly as asked, then the catalogue's order; without a volume, a
/// series' volumes in order. Records without an ISBN cannot be looked up again and are left out.
fn pick(
    records: Vec<ndl::Record>,
    title: &str,
    volume: &str,
    media_type: &str,
    limit: usize,
) -> Vec<ndl::Record> {
    let wanted_title = comparable(title);
    let wanted_volume = volume_number(volume);
    let mut seen = HashSet::new();
    let mut ranked: Vec<(Rank, ndl::Record)> = Vec::new();
    for (index, record) in records.into_iter().enumerate() {
        let isbn = record.isbn13();
        if isbn.is_empty() || !seen.insert(isbn) {
            continue;
        }
        let (series, raw_volume) = series_and_volume(&record);
        let number = volume_number(&raw_volume);
        let volume_miss = !wanted_volume.is_empty() && number != wanted_volume;
        let media_miss = match media_type {
            "comic" => !is_comic(Some(&record), ""),
            "book" => is_comic(Some(&record), ""),
            _ => false,
        };
        let title_miss = comparable(&series) != wanted_title;
        let order = number
            .parse::<f64>()
            .map(|n| (n * 100.0) as u64)
            .unwrap_or(u64::MAX);
        ranked.push(((volume_miss, media_miss, title_miss, order, index), record));
    }
    ranked.sort_by_key(|(key, _)| *key);
    ranked
        .into_iter()
        .take(limit)
        .map(|(_, record)| record)
        .collect()
}

/// The NDL indexes "藤本, タツキ" as 藤本タツキ, and reads a space in a search as two names.
fn creator_term(author: &str) -> String {
    let folded = fold_width(author);
    let japanese = folded.chars().any(|c| !c.is_ascii() && c.is_alphabetic());
    if japanese {
        folded.split_whitespace().collect()
    } else {
        folded.trim().to_string()
    }
}

fn parse_limit(raw: &str) -> usize {
    match raw.parse::<i64>() {
        Ok(n) if n >= 1 => (n as usize).min(MAX_LIMIT),
        _ => DEFAULT_LIMIT,
    }
}

fn upstream_error(err: UpstreamError) -> Response {
    match err {
        UpstreamError::RateLimited {
            retry_after_seconds,
        } => {
            let mut res = error(
                StatusCode::TOO_MANY_REQUESTS,
                "NDL Search or openBD is rate limiting this provider",
            );
            if let Ok(value) = HeaderValue::from_str(&retry_after_seconds.to_string()) {
                res.headers_mut().insert(header::RETRY_AFTER, value);
            }
            res
        }
        UpstreamError::Failed(message) => {
            eprintln!("[upstream] [fail] error={message:?} - upstream request failed");
            error(
                StatusCode::BAD_GATEWAY,
                "NDL Search or openBD is unavailable",
            )
        }
    }
}

/// The refusal to send when a token is configured and the request does not carry it.
fn deny_unauthorized(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    let token = state.cfg.auth_token.as_ref()?;
    let given = headers
        .get(header::AUTHORIZATION)
        .map(HeaderValue::as_bytes)
        .unwrap_or_default();
    (!constant_time_eq(given, token.as_bytes()))
        .then(|| error(StatusCode::UNAUTHORIZED, "Unauthorized"))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

async fn log_requests(req: Request, next: Next) -> Response {
    let (method, path, started) = (
        req.method().clone(),
        req.uri().path().to_string(),
        Instant::now(),
    );
    let res = next.run(req).await;
    eprintln!(
        "[request] [end] method={method} path={path} status={} durationMs={}",
        res.status().as_u16(),
        started.elapsed().as_millis()
    );
    res
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
    use std::sync::Mutex;

    use serde_json::Value;

    use super::*;
    use crate::upstream::Gate;

    const CHAINSAW_MAN: &str = "チェンソーマン";

    /// Serves the captured fixtures for both NDL Search and openBD, records every query, and can
    /// be told to fail.
    #[derive(Default)]
    struct Fake {
        requested: Mutex<Vec<String>>,
        /// Every request answers this status.
        fail_status: AtomicU16,
        /// NDL Search answers its own `<error>` 429 document.
        ndl_refuses: AtomicBool,
        /// openBD alone answers 500.
        openbd_fails: AtomicBool,
    }

    impl Fake {
        fn asked(&self, needle: &str) -> bool {
            self.requested
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.contains(needle))
        }
    }

    fn openbd_fixture(isbn: &str) -> Option<&'static str> {
        match isbn {
            "9784088817804" => Some(include_str!("../testdata/openbd-9784088817804.json")),
            "9784088820163" => Some(include_str!("../testdata/openbd-9784088820163.json")),
            "9784434208423" => Some(include_str!("../testdata/openbd-9784434208423.json")),
            _ => None,
        }
    }

    async fn fake_upstream(fake: Arc<Fake>) -> String {
        let app = Router::new().fallback(
            move |Query(q): Query<HashMap<String, String>>, req: Request| {
                let fake = fake.clone();
                async move {
                    let path = req.uri().path().to_string();
                    let mut asked: Vec<String> =
                        q.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    asked.sort();
                    fake.requested
                        .lock()
                        .unwrap()
                        .push(format!("{path}?{}", asked.join("&")));
                    match fake.fail_status.load(Ordering::SeqCst) {
                        0 => {}
                        429 => {
                            return (
                                StatusCode::TOO_MANY_REQUESTS,
                                [(header::RETRY_AFTER, "30")],
                                "",
                            )
                                .into_response()
                        }
                        code => return StatusCode::from_u16(code).unwrap().into_response(),
                    }
                    let param = |key: &str| q.get(key).map(String::as_str).unwrap_or_default();
                    match path.as_str() {
                        "/api/opensearch" => {
                            if fake.ndl_refuses.load(Ordering::SeqCst) {
                                return (StatusCode::OK, include_str!("../testdata/ndl-429.xml"))
                                    .into_response();
                            }
                            let creator = param("creator");
                            let body = if !creator.is_empty() && creator != "藤本タツキ" {
                                include_str!("../testdata/ndl-empty.xml")
                            } else if param("isbn") == "9784434208423" {
                                include_str!("../testdata/ndl-isbn-9784434208423.xml")
                            } else if param("title") == "チェンソーマン 3" {
                                include_str!("../testdata/ndl-title-chainsaw-man-3.xml")
                            } else if param("title") == CHAINSAW_MAN {
                                include_str!("../testdata/ndl-title-chainsaw-man.xml")
                            } else {
                                include_str!("../testdata/ndl-empty.xml")
                            };
                            (StatusCode::OK, body).into_response()
                        }
                        "/v1/get" => {
                            if fake.openbd_fails.load(Ordering::SeqCst) {
                                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                            }
                            let entries: Vec<Value> = param("isbn")
                                .split(',')
                                .map(|isbn| {
                                    openbd_fixture(isbn)
                                        .map(|json| {
                                            serde_json::from_str::<Value>(json).unwrap()[0].clone()
                                        })
                                        .unwrap_or(Value::Null)
                                })
                                .collect();
                            Json(entries).into_response()
                        }
                        _ => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            },
        );
        serve(app).await
    }

    async fn serve(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    struct Provider {
        base: String,
        ndl: Arc<ndl::Client>,
    }

    async fn provider(fake: Arc<Fake>, token: Option<&str>) -> Provider {
        let upstream = fake_upstream(fake).await;
        let cfg = Config {
            auth_token: token.map(str::to_string),
            ndl_interval: Duration::from_millis(1000),
        };
        let ndl = Arc::new(ndl::Client::new(
            &upstream,
            "test",
            Gate::new(1, Duration::ZERO),
        ));
        let openbd = Arc::new(openbd::Client::new(
            &upstream,
            "test",
            Gate::new(2, Duration::ZERO),
        ));
        let base = serve(routes(Arc::new(cfg), ndl.clone(), openbd)).await;
        Provider { base, ndl }
    }

    async fn get(base: &str, path: &str, auth: Option<&str>) -> (u16, String, HeaderMap) {
        let mut req = reqwest::Client::new().get(format!("{base}{path}"));
        if let Some(auth) = auth {
            req = req.header("Authorization", auth);
        }
        let res = req.send().await.unwrap();
        let (status, headers) = (res.status().as_u16(), res.headers().clone());
        (status, res.text().await.unwrap(), headers)
    }

    fn search_body(body: &str) -> SearchResponse {
        serde_json::from_str(body).expect("search answer parses")
    }

    fn encode(s: &str) -> String {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect()
    }

    #[tokio::test]
    async fn search_puts_the_asked_for_volume_first() {
        let fake = Arc::new(Fake::default());
        let p = provider(fake.clone(), None).await;
        let (status, body, _) = get(
            &p.base,
            &format!("/search?query={}", encode("チェンソーマン 第03巻")),
            None,
        )
        .await;
        let body = search_body(&body);
        assert_eq!((status, body.partial), (200, false));
        let first = &body.matches[0];
        assert_eq!(
            (
                first.provider_id.as_str(),
                first.title.as_str(),
                first.media_type.as_str()
            ),
            ("9784088820163", "チェンソーマン 3", "comic")
        );
        assert_eq!(
            (
                first.series[0].series.as_str(),
                first.series[0].sequence.as_str()
            ),
            (CHAINSAW_MAN, "3")
        );
        // The volume goes to the catalogue with the title, and openBD is asked once for all.
        assert!(fake.asked(&format!("title={CHAINSAW_MAN} 3")));
        assert!(fake.asked("/v1/get?isbn=9784088820163,9781974709953"));
    }

    #[tokio::test]
    async fn search_without_a_volume_lists_the_series_in_order() {
        let p = provider(Arc::new(Fake::default()), None).await;
        let body = search_body(
            &get(
                &p.base,
                &format!("/search?query={}&limit=3", encode(CHAINSAW_MAN)),
                None,
            )
            .await
            .1,
        );
        let titles: Vec<&str> = body.matches.iter().map(|b| b.title.as_str()).collect();
        assert_eq!(
            titles,
            ["チェンソーマン 1", "チェンソーマン 2", "チェンソーマン 10"]
        );
    }

    #[tokio::test]
    async fn the_asked_for_medium_comes_first() {
        let p = provider(Arc::new(Fake::default()), None).await;
        let search = |media: &'static str| {
            let base = p.base.clone();
            async move {
                let path = format!("/search?query={}&mediaType={media}", encode(CHAINSAW_MAN));
                search_body(&get(&base, &path, None).await.1).matches
            }
        };
        assert_eq!(search("comic").await[0].media_type, "comic");
        // The novel and the books about the manga come before its volumes.
        assert_eq!(search("book").await[0].media_type, "book");
    }

    #[tokio::test]
    async fn an_author_in_another_script_falls_back_to_the_title() {
        let fake = Arc::new(Fake::default());
        let p = provider(fake.clone(), None).await;
        let body = search_body(
            &get(
                &p.base,
                &format!(
                    "/search?query={}&author=Tatsuki%20Fujimoto",
                    encode("チェンソーマン 3")
                ),
                None,
            )
            .await
            .1,
        );
        assert_eq!(body.matches[0].provider_id, "9784088820163");
        assert!(fake.asked("creator=Tatsuki Fujimoto"));
    }

    #[tokio::test]
    async fn a_japanese_author_is_searched_without_spaces() {
        let fake = Arc::new(Fake::default());
        let p = provider(fake.clone(), None).await;
        let body = search_body(
            &get(
                &p.base,
                &format!(
                    "/search?query={}&author={}",
                    encode("チェンソーマン 3"),
                    encode("藤本 タツキ")
                ),
                None,
            )
            .await
            .1,
        );
        assert_eq!(body.matches.len(), 2);
        assert_eq!(
            fake.requested.lock().unwrap().len(),
            2,
            "one NDL search, one openBD"
        );
    }

    #[tokio::test]
    async fn nothing_found_is_an_empty_list() {
        let p = provider(Arc::new(Fake::default()), None).await;
        let (status, body, _) = get(&p.base, "/search?query=qzxqv", None).await;
        assert_eq!((status, body.as_str()), (200, r#"{"matches":[]}"#));
    }

    #[tokio::test]
    async fn search_by_isbn_returns_the_book() {
        let p = provider(Arc::new(Fake::default()), None).await;
        let body = search_body(&get(&p.base, "/search?isbn=978-4-434-20842-3", None).await.1);
        assert_eq!(body.matches.len(), 1);
        let book = &body.matches[0];
        assert_eq!(book.provider_id, "9784434208423");
        assert_eq!(book.cover, "https://cover.openbd.jp/9784434208423.jpg");
        assert_eq!(book.series[0].sequence, "1");
    }

    #[tokio::test]
    async fn search_answers_audiobooks_with_nothing() {
        let fake = Arc::new(Fake::default());
        let p = provider(fake.clone(), None).await;
        let (status, body, _) = get(&p.base, "/search?query=x&mediaType=audiobook", None).await;
        assert_eq!((status, search_body(&body).matches.len()), (200, 0));
        assert!(fake.requested.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn search_requires_a_query() {
        let p = provider(Arc::new(Fake::default()), None).await;
        assert_eq!(get(&p.base, "/search", None).await.0, 400);
        assert_eq!(get(&p.base, "/search?isbn=123", None).await.0, 400);
    }

    #[tokio::test]
    async fn lookup() {
        let fake = Arc::new(Fake::default());
        let p = provider(fake.clone(), None).await;
        let (status, body, _) = get(&p.base, "/book/9784434208423", None).await;
        let book: BookMetadata = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (status, book.title.as_str(), book.provider_id.as_str()),
            (200, "異世界でカフェを開店しました。 1", "9784434208423")
        );
        assert!(book.description.contains("カフェ"));
        // The ISBN-10 of the same book answers the same record.
        let (status, body, _) = get(&p.base, "/book/443420842x", None).await;
        let book: BookMetadata = serde_json::from_str(&body).unwrap();
        assert_eq!((status, book.provider_id.as_str()), (200, "9784434208423"));
        // A book only openBD has is still found.
        let (status, body, _) = get(&p.base, "/book/9784088817804", None).await;
        let book: BookMetadata = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (status, book.title.as_str()),
            (200, "チェンソーマン = Chain saw man 1")
        );
        for missing in [
            "/book/9784088725093",
            "/book/9784088725094",
            "/book/abc",
            "/book/conformance-unknown-id",
        ] {
            assert_eq!(get(&p.base, missing, None).await.0, 404, "{missing}");
        }
    }

    #[tokio::test]
    async fn lookup_after_search_reuses_the_catalogue_record() {
        let fake = Arc::new(Fake::default());
        let p = provider(fake.clone(), None).await;
        get(
            &p.base,
            &format!("/search?query={}", encode("チェンソーマン 3")),
            None,
        )
        .await;
        let (status, body, _) = get(&p.base, "/book/9784088820163", None).await;
        let book: BookMetadata = serde_json::from_str(&body).unwrap();
        assert_eq!((status, book.title.as_str()), (200, "チェンソーマン 3"));
        assert!(!fake.asked("isbn=9784088820163&"));
    }

    #[tokio::test]
    async fn upstream_rate_limit_is_passed_on() {
        let fake = Arc::new(Fake::default());
        fake.fail_status.store(429, Ordering::SeqCst);
        let p = provider(fake, None).await;
        for path in ["/search?query=x", "/book/9784434208423"] {
            let (status, _, headers) = get(&p.base, path, None).await;
            assert_eq!(
                (
                    status,
                    headers.get("retry-after").and_then(|v| v.to_str().ok())
                ),
                (429, Some("30")),
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn the_catalogues_own_refusal_is_a_rate_limit() {
        let fake = Arc::new(Fake::default());
        fake.ndl_refuses.store(true, Ordering::SeqCst);
        let p = provider(fake, None).await;
        let (status, _, headers) = get(&p.base, "/search?query=x", None).await;
        assert_eq!(status, 429);
        assert!(headers.contains_key("retry-after"));
    }

    #[tokio::test]
    async fn a_long_queue_is_a_rate_limit() {
        let p = provider(Arc::new(Fake::default()), None).await;
        p.ndl.gate().push_back(Duration::from_secs(60));
        let (status, _, headers) = get(&p.base, "/search?query=x", None).await;
        assert_eq!(status, 429);
        assert!(headers.contains_key("retry-after"));
    }

    #[tokio::test]
    async fn upstream_failure_is_a_bad_gateway() {
        let fake = Arc::new(Fake::default());
        fake.fail_status.store(500, Ordering::SeqCst);
        let p = provider(fake, None).await;
        assert_eq!(get(&p.base, "/search?query=x", None).await.0, 502);
        assert_eq!(get(&p.base, "/book/9784434208423", None).await.0, 502);
    }

    #[tokio::test]
    async fn without_openbd_a_search_is_partial_and_a_lookup_fails() {
        let fake = Arc::new(Fake::default());
        fake.openbd_fails.store(true, Ordering::SeqCst);
        let p = provider(fake, None).await;
        let body = search_body(
            &get(
                &p.base,
                &format!("/search?query={}", encode("チェンソーマン 3")),
                None,
            )
            .await
            .1,
        );
        assert_eq!((body.matches.len(), body.partial), (2, true));
        assert_eq!(get(&p.base, "/book/9784434208423", None).await.0, 502);
    }

    #[tokio::test]
    async fn auth_token() {
        let p = provider(Arc::new(Fake::default()), Some("Bearer s3cret")).await;
        assert_eq!(get(&p.base, "/book/9784434208423", None).await.0, 401);
        assert_eq!(get(&p.base, "/search?query=x", None).await.0, 401);
        assert_eq!(
            get(&p.base, "/book/9784434208423", Some("Bearer s3cret"))
                .await
                .0,
            200
        );
        let (status, body, _) = get(&p.base, "/provider/info", None).await;
        let info: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (status, info["authenticationRequired"].as_bool()),
            (200, Some(true))
        );
        assert_eq!(
            (info["key"].as_str(), info["color"].as_str()),
            (Some("openbd"), Some("#8cc9f0"))
        );
        assert_eq!(info["rateLimit"]["minIntervalMs"], 1000);
    }
}
