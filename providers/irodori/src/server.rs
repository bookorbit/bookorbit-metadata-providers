use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::task::JoinSet;

use crate::irodori::{Client, IrodoriError, Suggestion};
use crate::mapping::{
    author_matches, is_adult, map_product, rank, split_query_volume, split_series, BookMetadata,
};
use crate::{Config, VERSION};

const DEFAULT_LIMIT: usize = 5;
const MAX_LIMIT: usize = 10;
const SEARCH_TIMEOUT: Duration = Duration::from_secs(25);
const MAX_ID_LENGTH: usize = 10;

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
    shop: Arc<Client>,
}

#[derive(Serialize, Deserialize)]
pub struct SearchResponse {
    pub matches: Vec<BookMetadata>,
    /// Proposed: some matches could not be fetched, so this answer must not be cached as complete.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

pub fn routes(cfg: Arc<Config>, shop: Arc<Client>) -> Router {
    Router::new()
        .route("/provider/info", get(info))
        .route("/search", get(search))
        .route("/book/{id}", get(lookup))
        .layer(middleware::from_fn(log_requests))
        .with_state(AppState { cfg, shop })
}

async fn info(State(state): State<AppState>) -> Response {
    Json(json!({
        "name": "Irodori Comics",
        "version": VERSION,
        // The shop's bird, its favicon: a 512 x 512 PNG.
        "avatarUrl": "https://irodoricomics.com/image/catalog/Assets/Logos/Hato-iden.png",
        "specVersion": "1",
        "authenticationRequired": state.cfg.auth_token.is_some(),
        // Proposed extensions.
        "key": "irodori",
        "mediaTypes": ["comic"],
        "lookup": true,
        // No `isbn` or `publishedYear`: the shop shows neither.
        "supportedFields": [
            "title", "description", "cover", "authors", "publisher", "language", "pageCount",
            "communityRating", "seriesName", "seriesIndex", "genres"
        ],
        "searchParams": ["limit"],
        "idMaxLength": MAX_ID_LENGTH,
        "bookUrlTemplate": "https://irodoricomics.com/index.php?route=product/product&product_id={id}",
        "coverShape": "portrait",
        // The blue of the shop's tag buttons and links.
        "color": "#4141ff",
        // One search is a suggestion request and a page per match, so one search at a time.
        "rateLimit": { "maxConcurrency": 1, "minIntervalMs": state.cfg.request_interval.as_millis() as u64 },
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

    if param("mediaType") == "audiobook" {
        return Json(SearchResponse {
            matches: Vec::new(),
            partial: false,
        })
        .into_response();
    }
    // The shop has no ISBNs, so an ISBN alone is no query.
    if query.is_empty() {
        return error(StatusCode::BAD_REQUEST, "query is required");
    }

    let limit = parse_limit(param("limit"));
    let answer = tokio::time::timeout(SEARCH_TIMEOUT, search_by_text(&state, query, author, limit))
        .await
        .unwrap_or_else(|_| Err(IrodoriError::Failed("timed out".into())));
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
    if raw.is_empty() || raw.len() > MAX_ID_LENGTH || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return error(StatusCode::NOT_FOUND, "Not found");
    }

    let result = tokio::time::timeout(SEARCH_TIMEOUT, state.shop.product(&raw))
        .await
        .unwrap_or_else(|_| Err(IrodoriError::Failed("timed out".into())));
    match result {
        Ok(product) if !state.cfg.include_adult && is_adult(&product) => {
            error(StatusCode::NOT_FOUND, "Not found")
        }
        Ok(product) => Json(map_product(&product)).into_response(),
        Err(err) => upstream_error(err),
    }
}

async fn search_by_text(
    state: &AppState,
    query: &str,
    author: &str,
    limit: usize,
) -> Result<SearchResponse, IrodoriError> {
    // "Oni Vol. 7" is asked as "Oni 7": the shop matches every word on its own, so "7" finds
    // "My Wife Is an Oni 07".
    let (series, volume) = split_query_volume(query);
    let asked = if volume.is_empty() {
        query.to_string()
    } else {
        format!("{series} {volume}")
    };
    let include_adult = state.cfg.include_adult;
    let suggestions = state.shop.search(&asked, !include_adult).await?;
    let (series, volume) = split_series(&asked).unwrap_or_default();
    let ids = pick_products(&suggestions, &asked, &series, &volume, limit);

    let mut tasks = JoinSet::new();
    for (index, id) in ids.iter().cloned().enumerate() {
        let shop = state.shop.clone();
        tasks.spawn(async move { (index, shop.product(&id).await) });
    }
    // `None` for an adult work left out by `INCLUDE_ADULT=false`.
    let mut results: Vec<Option<Result<Option<BookMetadata>, IrodoriError>>> =
        (0..ids.len()).map(|_| None).collect();
    while let Some(joined) = tasks.join_next().await {
        let (index, result) = joined.map_err(|error| IrodoriError::Failed(error.to_string()))?;
        results[index] =
            Some(result.map(|product| {
                (include_adult || !is_adult(&product)).then(|| map_product(&product))
            }));
    }

    let mut matches = Vec::new();
    let mut failure: Option<IrodoriError> = None;
    for result in results.into_iter().flatten() {
        match result {
            Ok(Some(book)) => matches.push(book),
            Ok(None) => {}
            Err(IrodoriError::NotFound) => {}
            // A refusal outranks a plain failure, so the caller backs off.
            Err(err) => {
                let outranks = match &failure {
                    None => true,
                    Some(IrodoriError::Failed(_)) => !matches!(err, IrodoriError::Failed(_)),
                    Some(_) => false,
                };
                if outranks {
                    failure = Some(err);
                }
            }
        }
    }
    // The suggestions carry no artist, so the asked-for author's works move up once fetched.
    matches.sort_by_key(|book| !author_matches(book, author));
    match failure {
        Some(err) if matches.is_empty() => Err(err),
        failure => Ok(SearchResponse {
            matches,
            partial: failure.is_some(),
        }),
    }
}

/// The best `limit` suggestions: the same title first, then the asked-for number of the series,
/// then names holding every word, each group in the shop's order.
fn pick_products(
    suggestions: &[Suggestion],
    query: &str,
    series: &str,
    volume: &str,
    limit: usize,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut ranked: Vec<(u8, &Suggestion)> = suggestions
        .iter()
        .filter(|s| seen.insert(s.id.clone()))
        .map(|s| (rank(&s.name, query, series, volume), s))
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked
        .into_iter()
        .take(limit)
        .map(|(_, s)| s.id.clone())
        .collect()
}

fn parse_limit(raw: &str) -> usize {
    match raw.parse::<i64>() {
        Ok(n) if n >= 1 => (n as usize).min(MAX_LIMIT),
        _ => DEFAULT_LIMIT,
    }
}

/// Status codes are part of the contract: a client backs off on 429 and treats 5xx as a failure,
/// never as "no results".
fn upstream_error(err: IrodoriError) -> Response {
    match err {
        IrodoriError::RateLimited {
            retry_after_seconds,
        } => retry_later(
            retry_after_seconds,
            "irodori is rate limiting this provider",
        ),
        IrodoriError::Blocked {
            retry_after_seconds,
        } => retry_later(
            retry_after_seconds,
            "irodori is refusing this provider's requests",
        ),
        IrodoriError::NotFound => error(StatusCode::NOT_FOUND, "Not found"),
        IrodoriError::Failed(message) => {
            eprintln!("[upstream] [fail] error={message:?} - irodori request failed");
            error(StatusCode::BAD_GATEWAY, "irodori is unavailable")
        }
    }
}

fn retry_later(seconds: u64, message: &str) -> Response {
    let mut res = error(StatusCode::TOO_MANY_REQUESTS, message);
    res.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
    res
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
    use std::sync::Mutex;

    use super::*;

    /// How the fake shop answers every request: normally, or the way it refuses one.
    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        Normal,
        Status(u16),
        Challenge,
    }

    /// Serves the captured fixtures, records every query it was asked, and can be told to answer
    /// like a shop that is refusing the provider.
    struct Fake {
        requested: Mutex<Vec<HashMap<String, String>>>,
        mode: Mutex<Mode>,
        failing_product: Mutex<Option<&'static str>>,
    }

    impl Fake {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                requested: Mutex::new(Vec::new()),
                mode: Mutex::new(Mode::Normal),
                failing_product: Mutex::new(None),
            })
        }

        fn set(&self, mode: Mode) {
            *self.mode.lock().unwrap() = mode;
        }

        fn count(&self) -> usize {
            self.requested.lock().unwrap().len()
        }

        fn asked_product(&self, id: &str) -> bool {
            self.requested
                .lock()
                .unwrap()
                .iter()
                .any(|q| q.get("product_id").map(String::as_str) == Some(id))
        }

        fn searches(&self) -> Vec<HashMap<String, String>> {
            self.requested
                .lock()
                .unwrap()
                .iter()
                .filter(|q| q.get("route").map(String::as_str) == Some("journal3/search"))
                .cloned()
                .collect()
        }
    }

    fn product_fixture(id: &str) -> Option<&'static str> {
        Some(match id {
            "6711" => include_str!("../testdata/product-6711.html"),
            "6918" => include_str!("../testdata/product-6918.html"),
            "7158" => include_str!("../testdata/product-7158.html"),
            _ => return None,
        })
    }

    fn search_fixture(query: &str) -> &'static str {
        match query.to_lowercase().as_str() {
            "single milf" => include_str!("../testdata/search-single-milf.json"),
            "my wife is an oni" => include_str!("../testdata/search-my-wife-is-an-oni.json"),
            "my wife is an oni 13" => include_str!("../testdata/search-my-wife-is-an-oni-13.json"),
            _ => include_str!("../testdata/search-empty.json"),
        }
    }

    async fn fake_shop(fake: Arc<Fake>) -> String {
        let app = Router::new().fallback(move |req: Request| {
            let fake = fake.clone();
            async move {
                let q: Query<HashMap<String, String>> = Query::try_from_uri(req.uri()).unwrap();
                fake.requested.lock().unwrap().push(q.0.clone());
                match *fake.mode.lock().unwrap() {
                    Mode::Normal => {}
                    Mode::Status(429) => {
                        return (
                            StatusCode::TOO_MANY_REQUESTS,
                            [(header::RETRY_AFTER, "42")],
                            "",
                        )
                            .into_response()
                    }
                    Mode::Status(code) => {
                        return StatusCode::from_u16(code).unwrap().into_response()
                    }
                    Mode::Challenge => {
                        return (
                            StatusCode::FORBIDDEN,
                            [("cf-mitigated", "challenge")],
                            "<html><head><title>Just a moment...</title></head></html>",
                        )
                            .into_response()
                    }
                }
                if req.uri().path() != "/index.php" {
                    return StatusCode::NOT_FOUND.into_response();
                }
                match q.get("route").map(String::as_str) {
                    Some("journal3/search") => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        search_fixture(q.get("search").map(String::as_str).unwrap_or_default()),
                    )
                        .into_response(),
                    Some("product/product") => {
                        let id = q.get("product_id").cloned().unwrap_or_default();
                        if *fake.failing_product.lock().unwrap() == Some(id.as_str()) {
                            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                        }
                        match product_fixture(&id) {
                            Some(page) => (StatusCode::OK, page).into_response(),
                            None => (
                                StatusCode::NOT_FOUND,
                                include_str!("../testdata/product-not-found.html"),
                            )
                                .into_response(),
                        }
                    }
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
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

    async fn provider_with(fake: Arc<Fake>, token: Option<&str>, include_adult: bool) -> String {
        let upstream = fake_shop(fake).await;
        let cfg = Config {
            auth_token: token.map(str::to_string),
            request_interval: Duration::from_millis(1000),
            include_adult,
        };
        let client = Client::new(&upstream, "test", 2, Duration::ZERO);
        serve(routes(Arc::new(cfg), Arc::new(client))).await
    }

    async fn provider(fake: Arc<Fake>, token: Option<&str>) -> String {
        provider_with(fake, token, true).await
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

    fn ids(body: &SearchResponse) -> Vec<&str> {
        body.matches
            .iter()
            .map(|m| m.provider_id.as_str())
            .collect()
    }

    const MILF: &str = "/search?query=Single%20MILF&mediaType=book";
    const ONI_13: &str = "/search?query=My%20Wife%20is%20an%20Oni%2013";

    #[tokio::test]
    async fn info_declares_the_contract() {
        let base = provider(Fake::new(), None).await;
        let (status, body, _) = get(&base, "/provider/info", None).await;
        let info: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(status, 200);
        assert_eq!(
            (
                info["key"].as_str(),
                info["lookup"].as_bool(),
                info["authenticationRequired"].as_bool()
            ),
            (Some("irodori"), Some(true), Some(false))
        );
        assert_eq!(info["mediaTypes"], json!(["comic"]));
        assert_eq!(info["searchParams"], json!(["limit"]));
        let fields = info["supportedFields"].as_array().unwrap();
        assert!(fields.contains(&json!("cover")) && fields.contains(&json!("seriesIndex")));
        assert!(!fields.contains(&json!("isbn")) && !fields.contains(&json!("publishedYear")));
        assert_eq!(
            info["rateLimit"],
            json!({ "maxConcurrency": 1, "minIntervalMs": 1000 })
        );
        assert_eq!(
            (info["color"].as_str(), info["coverShape"].as_str()),
            (Some("#4141ff"), Some("portrait"))
        );
    }

    #[tokio::test]
    async fn search_returns_full_records() {
        let fake = Fake::new();
        let base = provider(fake.clone(), None).await;
        let (status, body, _) = get(&base, MILF, None).await;
        let body = search_body(&body);
        assert_eq!((status, body.partial), (200, false));
        assert_eq!(ids(&body), ["6711"]);
        let book = &body.matches[0];
        assert_eq!(
            (book.title.as_str(), book.media_type.as_str(), book.pages),
            ("Single MILF Balances the Books", "comic", 44)
        );
        assert_eq!(book.authors, ["Fuzinoe 13B"]);
        assert_eq!(book.genres, ["Adult"]);
        let searches = fake.searches();
        assert_eq!(searches.len(), 1);
        assert_eq!(searches[0]["search"], "Single MILF");
        assert!(!searches[0].contains_key("category_id"));
    }

    #[tokio::test]
    async fn search_honours_the_limit() {
        let fake = Fake::new();
        let base = provider(fake.clone(), None).await;
        let body = search_body(
            &get(
                &base,
                "/search?query=My%20Wife%20is%20an%20Oni&limit=2",
                None,
            )
            .await
            .1,
        );
        // Only 6918 of the suggestions has a captured page; the others answer 404 and drop out.
        assert_eq!(ids(&body), ["6918"]);
        assert!(!fake.asked_product("694"), "fetched past the limit");
        assert_eq!(fake.count(), 3);
    }

    #[tokio::test]
    async fn a_marked_volume_is_asked_as_a_plain_number() {
        let fake = Fake::new();
        let base = provider(fake.clone(), None).await;
        let body = search_body(
            &get(
                &base,
                "/search?query=My%20Wife%20is%20an%20Oni%20Vol.%2013",
                None,
            )
            .await
            .1,
        );
        assert_eq!(ids(&body), ["6918"]);
        let book = &body.matches[0];
        assert_eq!(
            (
                book.series[0].series.as_str(),
                book.series[0].sequence.as_str()
            ),
            ("My Wife is an Oni", "13")
        );
        assert_eq!(fake.searches()[0]["search"], "My Wife is an Oni 13");
    }

    #[tokio::test]
    async fn excluding_adult_works_narrows_the_search_and_drops_them() {
        let fake = Fake::new();
        let base = provider_with(fake.clone(), None, false).await;
        let body = search_body(&get(&base, ONI_13, None).await.1);
        assert_eq!(ids(&body), ["6918"]);
        assert_eq!(fake.searches()[0]["category_id"], "287");
        // The fake ignores the category, so the adult work comes back and is left out.
        let (status, body, _) = get(&base, MILF, None).await;
        assert_eq!((status, search_body(&body).matches.len()), (200, 0));
        assert_eq!(get(&base, "/book/6711", None).await.0, 404);
        assert_eq!(get(&base, "/book/6918", None).await.0, 200);
    }

    #[tokio::test]
    async fn the_author_moves_their_works_up() {
        let fake = Fake::new();
        let base = provider(fake, None).await;
        let body = search_body(
            &get(&base, &format!("{ONI_13}&author=Nadeshiko%20Yamato"), None)
                .await
                .1,
        );
        assert_eq!(ids(&body), ["6918"]);
    }

    #[tokio::test]
    async fn search_answers_audiobooks_with_nothing_and_needs_a_query() {
        let fake = Fake::new();
        let base = provider(fake.clone(), None).await;
        let (status, body, _) = get(&base, "/search?query=x&mediaType=audiobook", None).await;
        assert_eq!((status, search_body(&body).matches.len()), (200, 0));
        assert_eq!(fake.count(), 0);
        assert_eq!(get(&base, "/search", None).await.0, 400);
        assert_eq!(get(&base, "/search?isbn=9781948371629", None).await.0, 400);
        let (status, body, _) = get(&base, "/search?query=nonexistentxyzzy", None).await;
        assert_eq!(status, 200);
        assert_eq!(body, r#"{"matches":[]}"#);
    }

    #[tokio::test]
    async fn lookup() {
        let fake = Fake::new();
        let base = provider(fake.clone(), None).await;
        let (status, body, _) = get(&base, "/book/7158", None).await;
        let book: BookMetadata = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (
                status,
                book.provider_id.as_str(),
                book.language_code.as_str()
            ),
            (200, "7158", "fr")
        );
        assert_eq!(get(&base, "/book/99999999", None).await.0, 404);
        let before = fake.count();
        for missing in [
            "/book/abc",
            "/book/12345678901",
            "/book/conformance-unknown-id",
        ] {
            assert_eq!(get(&base, missing, None).await.0, 404, "{missing}");
        }
        assert_eq!(
            fake.count(),
            before,
            "asked the shop about an id it never issues"
        );
    }

    #[tokio::test]
    async fn a_challenge_answers_429_and_pauses_the_provider() {
        let fake = Fake::new();
        let base = provider(fake.clone(), None).await;
        fake.set(Mode::Challenge);
        let (status, _, headers) = get(&base, MILF, None).await;
        let retry_after: u64 = headers
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        assert_eq!(status, 429);
        assert!(retry_after > 200, "retry after {retry_after}");

        // The shop is fine again, but the provider keeps its distance until the pause ends.
        fake.set(Mode::Normal);
        let asked = fake.count();
        assert_eq!(get(&base, "/book/6711", None).await.0, 429);
        assert_eq!(fake.count(), asked, "asked the shop during the pause");
    }

    #[tokio::test]
    async fn upstream_rate_limit_is_passed_on() {
        let fake = Fake::new();
        let base = provider(fake.clone(), None).await;
        fake.set(Mode::Status(429));
        let (status, _, headers) = get(&base, MILF, None).await;
        assert_eq!(
            (
                status,
                headers.get("retry-after").and_then(|v| v.to_str().ok())
            ),
            (429, Some("42"))
        );
    }

    #[tokio::test]
    async fn upstream_failure_is_a_bad_gateway() {
        let fake = Fake::new();
        let base = provider(fake.clone(), None).await;
        fake.set(Mode::Status(500));
        assert_eq!(get(&base, MILF, None).await.0, 502);
        assert_eq!(get(&base, "/book/6711", None).await.0, 502);
        fake.set(Mode::Status(502));
        assert_eq!(get(&base, ONI_13, None).await.0, 502);
    }

    #[tokio::test]
    async fn a_failed_page_fails_a_search_with_nothing_else() {
        let fake = Fake::new();
        *fake.failing_product.lock().unwrap() = Some("6711");
        let base = provider(fake, None).await;
        assert_eq!(get(&base, MILF, None).await.0, 502);
    }

    #[tokio::test]
    async fn auth_token() {
        let base = provider(Fake::new(), Some("Bearer s3cret")).await;
        assert_eq!(get(&base, "/book/6711", None).await.0, 401);
        assert_eq!(get(&base, MILF, None).await.0, 401);
        assert_eq!(get(&base, "/book/6711", Some("Bearer wrong")).await.0, 401);
        assert_eq!(get(&base, "/book/6711", Some("Bearer s3cret")).await.0, 200);
        let (status, body, _) = get(&base, "/provider/info", None).await;
        let info: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (status, info["authenticationRequired"].as_bool()),
            (200, Some(true))
        );
    }

    #[tokio::test]
    async fn a_long_queue_turns_into_a_429() {
        let client = Client::new("http://127.0.0.1:9", "test", 2, Duration::from_secs(1));
        client.push_back(Duration::from_secs(20));
        assert!(matches!(
            client.search("x", false).await,
            Err(IrodoriError::RateLimited { .. })
        ));
    }

    #[test]
    fn picks_the_asked_for_volume_before_the_rest() {
        let suggestions: Vec<Suggestion> = [
            ("1", "My Wife Is an Oni 01"),
            ("17", "My Wife Is an Oni 17"),
            ("7", "My Wife Is an Oni 07"),
            ("7p", "My Wife Is an Oni 07 (Physical Book)"),
        ]
        .iter()
        .map(|(id, name)| Suggestion {
            id: id.to_string(),
            name: name.to_string(),
        })
        .collect();
        assert_eq!(
            pick_products(
                &suggestions,
                "My Wife is an Oni 7",
                "My Wife is an Oni",
                "7",
                2
            ),
            ["7", "7p"]
        );
    }
}
