use std::collections::HashMap;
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

use crate::mapping::{map_gallery, map_hit, BookMetadata, SITE};
use crate::nhentai::{Client, SearchHit, UpstreamError};
use crate::{Config, VERSION};

const DEFAULT_LIMIT: usize = 5;
/// Every hit's tags are looked up by id, 100 ids a call, and tag lookups are scarce.
const MAX_LIMIT: usize = 10;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(25);
const ID_MAX_LENGTH: usize = 9;

static BOOK_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]{1,9}$").expect("valid pattern"));
/// A query that names a gallery: its number, "#177013", or its page's address.
static GALLERY_IN_QUERY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:#?([0-9]{1,9})|(?:https?://)?(?:www\.)?nhentai\.net/g/([0-9]{1,9})/?)$")
        .expect("valid pattern")
});

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
    nh: Arc<Client>,
}

#[derive(Serialize, Deserialize)]
pub struct SearchResponse {
    pub matches: Vec<BookMetadata>,
    /// Proposed: some of the answer could not be fetched, so it must not be cached as complete.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

pub fn routes(cfg: Arc<Config>, nh: Arc<Client>) -> Router {
    Router::new()
        .route("/provider/info", get(info))
        .route("/search", get(search))
        .route("/book/{id}", get(lookup))
        .layer(middleware::from_fn(log_requests))
        .with_state(AppState { cfg, nh })
}

async fn info(State(state): State<AppState>) -> Response {
    let limits = state.cfg.limits;
    // Searches are the scarce call: a search's pace is the pace a bulk refresh can go at.
    let search_gap = 60_000 / limits.search_per_minute.max(1) as u64;
    let min_interval = search_gap.max(limits.min_interval.as_millis() as u64);
    Json(json!({
        "name": "nhentai",
        "version": VERSION,
        "avatarUrl": format!("{SITE}/favicon.png"),
        "specVersion": "1",
        "authenticationRequired": state.cfg.auth_token.is_some(),
        // Proposed extensions.
        "key": "nhentai",
        "mediaTypes": ["comic"],
        "lookup": true,
        "supportedFields": [
            "title", "cover", "authors", "publisher", "publishedYear", "language", "pageCount",
            "genres"
        ],
        "searchParams": ["query", "author", "limit", "mediaType"],
        "idMaxLength": ID_MAX_LENGTH,
        "bookUrlTemplate": format!("{SITE}/g/{{id}}/"),
        "coverShape": "portrait",
        // nhentai's own accent red.
        "color": "#ed2553",
        "rateLimit": { "maxConcurrency": 1, "minIntervalMs": min_interval },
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
    if param("mediaType") == "audiobook" || (query.is_empty() && !param("isbn").is_empty()) {
        // No audiobooks, and nhentai has no ISBNs to search by.
        return Json(SearchResponse {
            matches: Vec::new(),
            partial: false,
        })
        .into_response();
    }
    if query.is_empty() {
        return error(StatusCode::BAD_REQUEST, "query is required");
    }
    let limit = match param("limit").parse::<usize>() {
        Ok(n) if n >= 1 => n.min(MAX_LIMIT),
        _ => DEFAULT_LIMIT,
    };

    let answer = tokio::time::timeout(REQUEST_TIMEOUT, async {
        if let Some(id) = gallery_in_query(query) {
            return match state.nh.gallery(id).await {
                Ok(gallery) => {
                    let cdn = state.nh.cdn().await;
                    Ok(SearchResponse {
                        matches: vec![map_gallery(&gallery, cdn.as_ref())],
                        partial: false,
                    })
                }
                Err(UpstreamError::NotFound) => Ok(SearchResponse {
                    matches: Vec::new(),
                    partial: false,
                }),
                Err(err) => Err(err),
            };
        }
        search_by_text(&state, query, author, limit).await
    })
    .await
    .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));

    match answer {
        Ok(answer) => Json(answer).into_response(),
        Err(err) => upstream_error("search", err),
    }
}

async fn search_by_text(
    state: &AppState,
    query: &str,
    author: &str,
    limit: usize,
) -> Result<SearchResponse, UpstreamError> {
    let mut hits = state.nh.search(&upstream_query(query)).await?;
    rank_by_author(&mut hits, author);
    hits.truncate(limit);
    if hits.is_empty() {
        return Ok(SearchResponse {
            matches: Vec::new(),
            partial: false,
        });
    }

    let ids: Vec<u64> = hits
        .iter()
        .flat_map(|hit| hit.tag_ids.iter().copied())
        .collect();
    // Without its tags a record still has its title, pages and cover; it is marked partial so
    // the client does not keep it as complete.
    let (tags, partial) = match state.nh.tags(&ids).await {
        Ok(tags) => (tags, false),
        Err(err) => {
            eprintln!("[upstream] [fail] error={err:?} - nhentai tags unavailable");
            (HashMap::new(), true)
        }
    };
    let cdn = state.nh.cdn().await;
    Ok(SearchResponse {
        matches: hits
            .iter()
            .map(|hit| map_hit(hit, &tags, cdn.as_ref()))
            .filter(|book| !book.title.is_empty())
            .collect(),
        partial,
    })
}

async fn lookup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw): Path<String>,
) -> Response {
    if let Some(denied) = deny_unauthorized(&state, &headers) {
        return denied;
    }
    if !BOOK_ID.is_match(&raw) {
        return error(StatusCode::NOT_FOUND, "Not found");
    }
    let Ok(id) = raw.parse::<u64>() else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };

    let result = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let gallery = state.nh.gallery(id).await?;
        let cdn = state.nh.cdn().await;
        Ok(map_gallery(&gallery, cdn.as_ref()))
    })
    .await
    .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));

    match result {
        Ok(book) if !book.title.is_empty() => Json(book).into_response(),
        Ok(_) | Err(UpstreamError::NotFound) => error(StatusCode::NOT_FOUND, "Not found"),
        Err(err) => upstream_error("lookup", err),
    }
}

fn gallery_in_query(query: &str) -> Option<u64> {
    let captures = GALLERY_IN_QUERY.captures(query)?;
    captures
        .get(1)
        .or_else(|| captures.get(2))?
        .as_str()
        .parse()
        .ok()
        .filter(|id| *id > 0)
}

/// nhentai's search reads `-word` as "without" and `word:value` and quotes as filters; a title
/// means none of them.
fn upstream_query(query: &str) -> String {
    query
        .replace(['"', ':'], " ")
        .split_whitespace()
        .map(|word| word.trim_start_matches('-'))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Keeps nhentai's order, most favourited first, but lifts galleries credited to the asked-for
/// author, whose name is in the title's brackets.
fn rank_by_author(hits: &mut [SearchHit], author: &str) {
    let words: Vec<String> = author
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect();
    if words.is_empty() {
        return;
    }
    hits.sort_by_key(|hit| {
        let title = hit
            .english_title
            .as_deref()
            .unwrap_or_default()
            .to_lowercase();
        !words.iter().all(|word| title.contains(word.as_str()))
    });
}

/// Status codes are part of the contract: a client backs off on 429 and treats 5xx as a failure,
/// never as "no results".
fn upstream_error(op: &str, err: UpstreamError) -> Response {
    match err {
        UpstreamError::RateLimited {
            retry_after_seconds,
        } => {
            let mut res = error(
                StatusCode::TOO_MANY_REQUESTS,
                "nhentai is rate limiting this provider",
            );
            res.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(retry_after_seconds));
            res
        }
        UpstreamError::NotFound => error(StatusCode::NOT_FOUND, "Not found"),
        UpstreamError::Failed(message) => {
            eprintln!("[provider.{op}] [fail] error={message:?} - nhentai request failed");
            error(StatusCode::BAD_GATEWAY, "nhentai is unavailable")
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
    use std::sync::atomic::{AtomicU16, Ordering};
    use std::sync::Mutex;

    use super::*;
    use crate::nhentai::Limits;

    const NO_LIMITS: Limits = Limits {
        search_per_minute: 0,
        gallery_per_minute: 0,
        tags_per_minute: 0,
        min_interval: Duration::ZERO,
    };

    /// Answers like nhentai's API from the captured fixtures, records what it was asked, and can
    /// be told to fail: `fail_status` for every request, `fail_tags` for tag lookups only,
    /// `challenge` to answer like Cloudflare's bot check.
    #[derive(Default)]
    struct Fake {
        requested: Mutex<Vec<String>>,
        authorization: Mutex<Vec<String>>,
        fail_status: AtomicU16,
        fail_tags: AtomicU16,
        challenge: AtomicU16,
    }

    impl Fake {
        fn asked(&self, prefix: &str) -> usize {
            self.requested
                .lock()
                .unwrap()
                .iter()
                .filter(|p| p.starts_with(prefix))
                .count()
        }
    }

    async fn fake_nhentai(fake: Arc<Fake>) -> String {
        let app = Router::new().fallback(move |req: Request| {
            let fake = fake.clone();
            async move {
                let path = req.uri().path().to_string();
                let query = req.uri().query().unwrap_or_default().to_string();
                fake.requested
                    .lock()
                    .unwrap()
                    .push(format!("{path}?{query}"));
                if let Some(auth) = req.headers().get(header::AUTHORIZATION) {
                    fake.authorization
                        .lock()
                        .unwrap()
                        .push(auth.to_str().unwrap().to_string());
                }
                match fake.challenge.load(Ordering::SeqCst) {
                    0 => {}
                    403 => {
                        return (
                            StatusCode::FORBIDDEN,
                            [(header::CONTENT_TYPE, "text/plain")],
                            "error code: 1010",
                        )
                            .into_response()
                    }
                    _ => {
                        return (
                            StatusCode::OK,
                            [("cf-mitigated", "challenge")],
                            "<html>Just a moment...</html>",
                        )
                            .into_response()
                    }
                }
                let status = match fake.fail_status.load(Ordering::SeqCst) {
                    0 if path == "/api/v2/tags/ids" => fake.fail_tags.load(Ordering::SeqCst),
                    status => status,
                };
                match status {
                    0 => {}
                    429 => {
                        return (
                            StatusCode::TOO_MANY_REQUESTS,
                            [(header::RETRY_AFTER, "60")],
                            r#"{"error":"Rate limit exceeded"}"#,
                        )
                            .into_response()
                    }
                    code => return StatusCode::from_u16(code).unwrap().into_response(),
                }
                let body = match path.as_str() {
                    "/api/v2/search" if query.contains("nothing") => {
                        r#"{"result":[],"num_pages":0,"per_page":25,"total":0}"#
                    }
                    "/api/v2/search" => include_str!("../testdata/search-witcher.json"),
                    "/api/v2/tags/ids" => include_str!("../testdata/tags-witcher.json"),
                    "/api/v2/cdn" => include_str!("../testdata/cdn.json"),
                    "/api/v2/galleries/338240" => {
                        include_str!("../testdata/gallery-338240.json")
                    }
                    "/api/v2/galleries/536802" => {
                        include_str!("../testdata/gallery-536802.json")
                    }
                    _ => {
                        return (StatusCode::NOT_FOUND, r#"{"error":"Gallery not found"}"#)
                            .into_response()
                    }
                };
                (StatusCode::OK, body).into_response()
            }
        });
        serve(app).await
    }

    async fn serve(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    async fn provider_with(
        fake: Arc<Fake>,
        token: Option<&str>,
        api_key: Option<&str>,
        limits: Limits,
    ) -> String {
        let upstream = fake_nhentai(fake).await;
        let cfg = Config {
            auth_token: token.map(str::to_string),
            limits,
        };
        let client = Client::new(&upstream, "test", api_key.map(str::to_string), limits);
        serve(routes(Arc::new(cfg), Arc::new(client))).await
    }

    async fn provider(fake: Arc<Fake>) -> String {
        provider_with(fake, None, None, NO_LIMITS).await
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

    #[tokio::test]
    async fn search_maps_hits_with_one_tag_lookup() {
        let fake = Arc::new(Fake::default());
        let base = provider(fake.clone()).await;
        let (status, body, _) = get(&base, "/search?query=witcher&mediaType=book", None).await;
        let body = search_body(&body);
        assert_eq!((status, body.matches.len(), body.partial), (200, 4, false));
        let first = &body.matches[0];
        assert_eq!(
            (
                first.provider_id.as_str(),
                first.title.as_str(),
                first.publisher.as_str()
            ),
            ("338240", "Banquet of Swordswomen", "Mean Machine")
        );
        assert_eq!(first.authors, ["Mifune Seijirou"]);
        assert_eq!(
            first.cover,
            "https://t2.nhentai.net/galleries/1789889/thumb.jpg"
        );
        assert_eq!(body.matches[1].title, "The Witcher - Feast for the Wolf");
        assert_eq!(fake.asked("/api/v2/search"), 1);
        assert_eq!(fake.asked("/api/v2/tags/ids"), 1);
        assert_eq!(fake.asked("/api/v2/galleries"), 0);
        let requested = fake.requested.lock().unwrap().clone();
        assert!(
            requested
                .iter()
                .any(|p| p.starts_with("/api/v2/search?query=witcher&sort=popular")),
            "{requested:?}"
        );

        // The tags and the CDN list are cached: a second search asks for neither again.
        get(&base, "/search?query=witcher", None).await;
        assert_eq!(fake.asked("/api/v2/tags/ids"), 1);
        assert_eq!(fake.asked("/api/v2/cdn"), 1);
    }

    #[tokio::test]
    async fn search_respects_limit_and_lifts_the_asked_for_author() {
        let base = provider(Arc::new(Fake::default())).await;
        let body = search_body(
            &get(
                &base,
                "/search?query=witcher&author=Robert%20Silva&limit=2",
                None,
            )
            .await
            .1,
        );
        assert_eq!(body.matches.len(), 2);
        assert_eq!(body.matches[0].provider_id, "602659");
        assert_eq!(body.matches[0].authors, ["Robert Silva"]);
    }

    #[tokio::test]
    async fn search_by_gallery_number_or_address_looks_it_up() {
        let fake = Arc::new(Fake::default());
        let base = provider(fake.clone()).await;
        for query in ["338240", "%23338240", "https://nhentai.net/g/338240/"] {
            let body = search_body(&get(&base, &format!("/search?query={query}"), None).await.1);
            assert_eq!(body.matches.len(), 1, "{query}");
            assert_eq!(body.matches[0].published_year, "2020");
        }
        assert_eq!(fake.asked("/api/v2/search"), 0);
        let (status, body, _) = get(&base, "/search?query=999999", None).await;
        assert_eq!((status, search_body(&body).matches.len()), (200, 0));
    }

    #[tokio::test]
    async fn search_with_no_hits_is_an_empty_list() {
        let fake = Arc::new(Fake::default());
        let base = provider(fake.clone()).await;
        let (status, body, _) = get(&base, "/search?query=nothing%20here", None).await;
        assert_eq!(body, r#"{"matches":[]}"#);
        assert_eq!(status, 200);
        assert_eq!(fake.asked("/api/v2/tags/ids"), 0);
    }

    #[tokio::test]
    async fn search_without_tags_is_partial() {
        let fake = Arc::new(Fake::default());
        fake.fail_tags.store(500, Ordering::SeqCst);
        let base = provider(fake).await;
        let body = search_body(&get(&base, "/search?query=witcher", None).await.1);
        assert_eq!((body.matches.len(), body.partial), (4, true));
        assert!(body.matches[0].authors.is_empty());
        assert_eq!(body.matches[0].title, "Banquet of Swordswomen");
    }

    #[tokio::test]
    async fn search_requires_a_query_and_has_no_audiobooks_or_isbns() {
        let fake = Arc::new(Fake::default());
        let base = provider(fake.clone()).await;
        assert_eq!(get(&base, "/search", None).await.0, 400);
        assert_eq!(get(&base, "/search?query=%20", None).await.0, 400);
        for path in [
            "/search?query=witcher&mediaType=audiobook",
            "/search?isbn=9780000000002",
        ] {
            let (status, body, _) = get(&base, path, None).await;
            assert_eq!(
                (status, body.as_str()),
                (200, r#"{"matches":[]}"#),
                "{path}"
            );
        }
        assert!(fake.requested.lock().unwrap().is_empty());
    }

    #[test]
    fn search_words_are_not_read_as_filters() {
        assert_eq!(
            upstream_query(r#"Deglan (The Witcher: Nightmare of the Wolf) -x "y""#),
            "Deglan (The Witcher Nightmare of the Wolf) x y"
        );
        assert_eq!(
            upstream_query("Kenki-tachi no Kyouen"),
            "Kenki-tachi no Kyouen"
        );
    }

    #[tokio::test]
    async fn lookup() {
        let fake = Arc::new(Fake::default());
        let base = provider(fake).await;
        let (status, body, _) = get(&base, "/book/338240", None).await;
        let book: BookMetadata = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (status, book.title.as_str()),
            (200, "Banquet of Swordswomen")
        );
        assert_eq!(book.cover, "https://i2.nhentai.net/galleries/1789889/1.jpg");
        for missing in ["/book/999", "/book/abc", "/book/1234567890", "/book/-1"] {
            assert_eq!(get(&base, missing, None).await.0, 404, "{missing}");
        }
    }

    #[tokio::test]
    async fn upstream_rate_limit_is_passed_on_and_held() {
        let fake = Arc::new(Fake::default());
        fake.fail_status.store(429, Ordering::SeqCst);
        let base = provider(fake.clone()).await;
        for _ in 0..2 {
            let (status, _, headers) = get(&base, "/search?query=x", None).await;
            assert_eq!(
                (
                    status,
                    headers.get("retry-after").and_then(|v| v.to_str().ok())
                ),
                (429, Some("60"))
            );
        }
        // The second search was answered without asking nhentai again.
        assert_eq!(fake.asked("/api/v2/search"), 1);
    }

    #[tokio::test]
    async fn a_long_queue_is_a_429() {
        let limits = Limits {
            search_per_minute: 1,
            ..NO_LIMITS
        };
        let base = provider_with(Arc::new(Fake::default()), None, None, limits).await;
        assert_eq!(get(&base, "/search?query=witcher", None).await.0, 200);
        let (status, _, headers) = get(&base, "/search?query=witcher", None).await;
        let retry_after: u64 = headers["retry-after"].to_str().unwrap().parse().unwrap();
        assert_eq!(status, 429);
        assert!((50..=60).contains(&retry_after), "{retry_after}");
    }

    #[tokio::test]
    async fn upstream_failure_is_a_bad_gateway() {
        let fake = Arc::new(Fake::default());
        fake.fail_status.store(500, Ordering::SeqCst);
        let base = provider(fake).await;
        assert_eq!(get(&base, "/search?query=x", None).await.0, 502);
        assert_eq!(get(&base, "/book/338240", None).await.0, 502);
    }

    #[tokio::test]
    async fn a_cloudflare_challenge_is_a_bad_gateway_not_an_empty_list() {
        for challenge in [403, 200] {
            let fake = Arc::new(Fake::default());
            fake.challenge.store(challenge, Ordering::SeqCst);
            let base = provider(fake.clone()).await;
            assert_eq!(get(&base, "/search?query=x", None).await.0, 502);
            assert_eq!(get(&base, "/book/338240", None).await.0, 502);
            // Asked once each, and never tried another way.
            assert_eq!(fake.requested.lock().unwrap().len(), 2);
        }
    }

    #[tokio::test]
    async fn api_key_is_sent_when_set() {
        let fake = Arc::new(Fake::default());
        let base = provider_with(fake.clone(), None, Some("k3y"), NO_LIMITS).await;
        assert_eq!(get(&base, "/book/338240", None).await.0, 200);
        let sent = fake.authorization.lock().unwrap().clone();
        assert!(!sent.is_empty());
        assert!(sent.iter().all(|auth| auth == "Key k3y"), "{sent:?}");
    }

    #[tokio::test]
    async fn auth_token() {
        let fake = Arc::new(Fake::default());
        let base = provider_with(fake.clone(), Some("Bearer s3cret"), None, NO_LIMITS).await;
        assert_eq!(get(&base, "/book/338240", None).await.0, 401);
        assert_eq!(
            get(&base, "/search?query=x", Some("Bearer nope")).await.0,
            401
        );
        assert_eq!(
            get(&base, "/book/338240", Some("Bearer s3cret")).await.0,
            200
        );
        // The provider's own token never goes upstream.
        assert!(fake.authorization.lock().unwrap().is_empty());
        let (status, body, _) = get(&base, "/provider/info", None).await;
        let info: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (status, info["authenticationRequired"].as_bool()),
            (200, Some(true))
        );
    }

    #[tokio::test]
    async fn info_describes_the_provider() {
        let limits = Limits {
            search_per_minute: 8,
            ..NO_LIMITS
        };
        let base = provider_with(Arc::new(Fake::default()), None, None, limits).await;
        let info: serde_json::Value =
            serde_json::from_str(&get(&base, "/provider/info", None).await.1).unwrap();
        assert_eq!(info["key"], "nhentai");
        assert_eq!(info["specVersion"], "1");
        assert_eq!(info["mediaTypes"], json!(["comic"]));
        assert_eq!(info["bookUrlTemplate"], "https://nhentai.net/g/{id}/");
        assert_eq!(info["avatarUrl"], "https://nhentai.net/favicon.png");
        assert_eq!(info["color"], "#ed2553");
        assert_eq!(
            info["rateLimit"],
            json!({ "maxConcurrency": 1, "minIntervalMs": 7500 })
        );
        assert_eq!(info["authenticationRequired"], false);
    }
}
