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
use tokio::task::JoinSet;

use crate::bookwalker::{BookwalkerError, Client};
use crate::mapping::{map_product, rank_cards, search_words, split_volume, BookMetadata};
use crate::{Config, VERSION};

const DEFAULT_LIMIT: usize = 5;
const MAX_LIMIT: usize = 10;
const SEARCH_TIMEOUT: Duration = Duration::from_secs(25);
/// A BookWalker product id is a UUID: the page is `https://bookwalker.jp/de<uuid>/`.
const ID_LENGTH: usize = 36;
static PRODUCT_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
        .expect("valid id pattern")
});

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
    bw: Arc<Client>,
}

#[derive(Serialize, Deserialize)]
pub struct SearchResponse {
    pub matches: Vec<BookMetadata>,
    /// Proposed: some matches could not be fetched, so this answer must not be cached as complete.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

pub fn routes(cfg: Arc<Config>, bw: Arc<Client>) -> Router {
    Router::new()
        .route("/provider/info", get(info))
        .route("/search", get(search))
        .route("/book/{id}", get(lookup))
        .layer(middleware::from_fn(log_requests))
        .with_state(AppState { cfg, bw })
}

async fn info(State(state): State<AppState>) -> Response {
    let interval = state.cfg.request_interval.as_millis() as u64;
    Json(json!({
        "name": "BOOK☆WALKER",
        "version": VERSION,
        // The store's own home-screen icon (114x114 PNG).
        "avatarUrl": "https://bookwalker.jp/apple-touch-icon.png",
        "specVersion": "1",
        "authenticationRequired": state.cfg.auth_token.is_some(),
        // Proposed extensions.
        "key": "bookwalker",
        "mediaTypes": ["book", "comic"],
        "lookup": true,
        // No `isbn`: BookWalker does not show the ebooks' ISBNs.
        "supportedFields": [
            "title", "subtitle", "description", "cover", "authors", "publisher", "publishedYear",
            "language", "pageCount", "communityRating", "seriesName", "seriesIndex", "genres"
        ],
        "searchParams": ["limit"],
        "idMaxLength": ID_LENGTH,
        "bookUrlTemplate": "https://bookwalker.jp/de{id}/",
        "coverShape": "portrait",
        // The orange of BookWalker's logo and "WEB STORE" badge.
        "color": "#ff6600",
        // One search is a list and a page per match, so searches are spaced by the pages they need.
        "rateLimit": { "maxConcurrency": 1, "minIntervalMs": interval * (DEFAULT_LIMIT as u64 + 1) },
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
    let (query, author, media_type) = (param("query"), param("author"), param("mediaType"));

    // BookWalker sells no audiobooks.
    if media_type == "audiobook" {
        return Json(SearchResponse {
            matches: Vec::new(),
            partial: false,
        })
        .into_response();
    }
    if query.is_empty() {
        return error(StatusCode::BAD_REQUEST, "query is required");
    }

    let limit = parse_limit(param("limit"));
    let answer = tokio::time::timeout(
        SEARCH_TIMEOUT,
        search_by_text(&state, query, author, media_type, limit),
    )
    .await
    .unwrap_or_else(|_| Err(BookwalkerError::Failed("timed out".into())));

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
    let id = raw.to_ascii_lowercase();
    if !PRODUCT_ID.is_match(&id) {
        return error(StatusCode::NOT_FOUND, "Not found");
    }

    let result = tokio::time::timeout(SEARCH_TIMEOUT, state.bw.product(&id))
        .await
        .unwrap_or_else(|_| Err(BookwalkerError::Failed("timed out".into())));
    match result {
        Ok(product) => Json(map_product(&product)).into_response(),
        Err(err) => upstream_error(err),
    }
}

/// Without a volume in the query, one entry per series, so each work and edition (the manga, its
/// light novel, a novelisation) is offered once, as its first volume. With a volume, one entry per
/// volume, and the asked-for one first. Each picked entry's page is then read for the full record.
async fn search_by_text(
    state: &AppState,
    query: &str,
    author: &str,
    media_type: &str,
    limit: usize,
) -> Result<SearchResponse, BookwalkerError> {
    let wanted = split_volume(query);
    let grouped = wanted.volume.is_empty();
    let mut cards = state.bw.search(&search_words(&wanted), grouped).await?;
    if cards.is_empty() && !grouped {
        // The number may be what BookWalker did not find ("Berserk 41" before it is out).
        cards = state.bw.search(&wanted.title, true).await?;
    }
    let picked: Vec<String> = rank_cards(cards, &wanted, author, media_type)
        .into_iter()
        .take(limit)
        .map(|card| card.uuid)
        .collect();

    let mut tasks = JoinSet::new();
    for (index, uuid) in picked.iter().cloned().enumerate() {
        let bw = state.bw.clone();
        tasks.spawn(async move { (index, bw.product(&uuid).await) });
    }
    let mut results: Vec<Option<Result<BookMetadata, BookwalkerError>>> =
        (0..picked.len()).map(|_| None).collect();
    while let Some(joined) = tasks.join_next().await {
        let (index, result) = joined.map_err(|error| BookwalkerError::Failed(error.to_string()))?;
        results[index] = Some(result.map(|product| map_product(&product)));
    }

    let mut matches = Vec::new();
    let mut failure: Option<BookwalkerError> = None;
    for result in results.into_iter().flatten() {
        match result {
            Ok(book) => matches.push(book),
            // Withdrawn between the list and its page.
            Err(BookwalkerError::NotFound) => {}
            // A rate limit outranks a plain failure, so the caller backs off.
            Err(err) => {
                let outranks = match &failure {
                    None => true,
                    Some(BookwalkerError::Failed(_)) => !matches!(err, BookwalkerError::Failed(_)),
                    Some(_) => false,
                };
                if outranks {
                    failure = Some(err);
                }
            }
        }
    }
    match failure {
        Some(err) if matches.is_empty() => Err(err),
        failure => Ok(SearchResponse {
            matches,
            partial: failure.is_some(),
        }),
    }
}

fn parse_limit(raw: &str) -> usize {
    match raw.parse::<i64>() {
        Ok(n) if n >= 1 => (n as usize).min(MAX_LIMIT),
        _ => DEFAULT_LIMIT,
    }
}

/// Status codes are part of the contract: a client backs off on 429 and treats 5xx as a failure,
/// never as "no results".
fn upstream_error(err: BookwalkerError) -> Response {
    match err {
        BookwalkerError::RateLimited {
            retry_after_seconds,
        } => {
            let mut res = error(
                StatusCode::TOO_MANY_REQUESTS,
                "bookwalker is rate limiting this provider",
            );
            res.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(retry_after_seconds));
            res
        }
        BookwalkerError::NotFound => error(StatusCode::NOT_FOUND, "Not found"),
        BookwalkerError::Failed(message) => {
            eprintln!("[upstream] [fail] error={message:?} - bookwalker request failed");
            error(StatusCode::BAD_GATEWAY, "bookwalker is unavailable")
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
    use std::sync::Mutex;

    use super::*;

    /// How the fake BookWalker answers every request.
    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        Normal,
        Status(u16),
    }

    /// Serves the captured fixtures and records every request it was asked, as the path and, for
    /// a search, the list URL it was asked for.
    struct Fake {
        requested: Mutex<Vec<String>>,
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

        fn asked(&self, what: &str) -> bool {
            self.requested.lock().unwrap().iter().any(|r| r == what)
        }

        fn count(&self) -> usize {
            self.requested.lock().unwrap().len()
        }
    }

    fn product_fixture(uuid: &str) -> Option<&'static str> {
        Some(match uuid {
            "898cbc54-927d-428a-bfd3-20a0eaaaa6b1" => {
                include_str!("../testdata/product-898cbc54-927d-428a-bfd3-20a0eaaaa6b1.html")
            }
            "d201c056-f7a4-431b-9d60-158a4f651890" => {
                include_str!("../testdata/product-d201c056-f7a4-431b-9d60-158a4f651890.html")
            }
            "92a1f835-4f30-4e80-81cf-5cbebc5f92cc" => {
                include_str!("../testdata/product-92a1f835-4f30-4e80-81cf-5cbebc5f92cc.html")
            }
            "7a2109c1-18ba-4c88-9b34-23ff29968e38" => {
                include_str!("../testdata/product-7a2109c1-18ba-4c88-9b34-23ff29968e38.html")
            }
            "a1689bf0-c096-4dab-8528-ce43bc71964c" => {
                include_str!("../testdata/product-a1689bf0-c096-4dab-8528-ce43bc71964c.html")
            }
            "6cb748eb-9eeb-42b5-a04f-83ba829554ac" => {
                include_str!("../testdata/product-6cb748eb-9eeb-42b5-a04f-83ba829554ac.html")
            }
            "e3fcbcd2-ee0a-4c27-b944-8b0aa397ea02" => {
                include_str!("../testdata/product-e3fcbcd2-ee0a-4c27-b944-8b0aa397ea02.html")
            }
            "3c94fe1c-592c-4801-b079-59ec05f68b1f" => {
                include_str!("../testdata/product-3c94fe1c-592c-4801-b079-59ec05f68b1f.html")
            }
            "c7dfe554-c940-4930-8bb7-d096f2ab3d2a" => {
                include_str!("../testdata/product-c7dfe554-c940-4930-8bb7-d096f2ab3d2a.html")
            }
            "12ef1c6a-42ae-41a1-833e-e9b979849b57" => {
                include_str!("../testdata/product-12ef1c6a-42ae-41a1-833e-e9b979849b57.html")
            }
            "1e681cd1-a4ff-4b2a-b450-f78ef9e3b547" => {
                include_str!("../testdata/product-1e681cd1-a4ff-4b2a-b450-f78ef9e3b547.html")
            }
            _ => return None,
        })
    }

    /// The list for a list URL, keyed by its search words and grouping as BookWalker's own pages
    /// ask for them.
    fn search_fixture(list_url: &str) -> &'static str {
        let url = reqwest::Url::parse(list_url).expect("list URL is a URL");
        assert_eq!(
            (url.host_str(), url.path()),
            (Some("bookwalker.jp"), "/search/")
        );
        let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
        let grouped = params.get("np").map(String::as_str) != Some("1");
        match (params.get("word").map(String::as_str), grouped) {
            (Some("葬送のフリーレン"), true) => {
                include_str!("../testdata/search-frieren.html")
            }
            (Some("葬送のフリーレン 3"), false) => {
                include_str!("../testdata/search-frieren-3.html")
            }
            (Some("ソードアート・オンライン"), true) => {
                include_str!("../testdata/search-sao.html")
            }
            _ => include_str!("../testdata/search-empty.html"),
        }
    }

    async fn fake_bookwalker(fake: Arc<Fake>) -> String {
        let app = Router::new().fallback(move |req: Request| {
            let fake = fake.clone();
            async move {
                let path = req.uri().path().to_string();
                let q: Query<HashMap<String, String>> = Query::try_from_uri(req.uri()).unwrap();
                let list_url = q.get("listUrl").cloned().unwrap_or_default();
                fake.requested.lock().unwrap().push(if list_url.is_empty() {
                    path.clone()
                } else {
                    format!("{path}?{list_url}")
                });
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
                }
                if path == "/prx/list-inner-content/" {
                    return (StatusCode::OK, search_fixture(&list_url)).into_response();
                }
                if let Some(uuid) = path
                    .strip_prefix("/de")
                    .map(|rest| rest.trim_end_matches('/'))
                {
                    if *fake.failing_product.lock().unwrap() == Some(uuid) {
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    }
                    if let Some(page) = product_fixture(uuid) {
                        return (StatusCode::OK, page).into_response();
                    }
                }
                (
                    StatusCode::NOT_FOUND,
                    include_str!("../testdata/not-found.html"),
                )
                    .into_response()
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

    async fn provider(fake: Arc<Fake>, token: Option<&str>) -> String {
        let upstream = fake_bookwalker(fake).await;
        let cfg = Config {
            auth_token: token.map(str::to_string),
            request_interval: Duration::from_millis(500),
        };
        let client = Client::new(&upstream, "test", 2, Duration::ZERO);
        serve(routes(Arc::new(cfg), Arc::new(client))).await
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
        body.matches.iter().map(|m| &m.provider_id[..8]).collect()
    }

    // "葬送のフリーレン" (Frieren: Beyond Journey's End).
    const FRIEREN: &str =
        "/search?query=%E8%91%AC%E9%80%81%E3%81%AE%E3%83%95%E3%83%AA%E3%83%BC%E3%83%AC%E3%83%B3";
    const FRIEREN_3: &str = "/search?query=%E8%91%AC%E9%80%81%E3%81%AE%E3%83%95%E3%83%AA%E3%83%BC%E3%83%AC%E3%83%B3%20%E7%AC%AC3%E5%B7%BB&mediaType=comic";
    const FRIEREN_1: &str = "/book/898cbc54-927d-428a-bfd3-20a0eaaaa6b1";

    #[tokio::test]
    async fn info_declares_the_contract() {
        let base = provider(Fake::new(), None).await;
        let (status, body, _) = get(&base, "/provider/info", None).await;
        let info: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(status, 200);
        assert_eq!(
            (
                info["key"].as_str(),
                info["name"].as_str(),
                info["lookup"].as_bool(),
                info["authenticationRequired"].as_bool()
            ),
            (
                Some("bookwalker"),
                Some("BOOK☆WALKER"),
                Some(true),
                Some(false)
            )
        );
        assert_eq!(info["mediaTypes"], json!(["book", "comic"]));
        assert_eq!(info["searchParams"], json!(["limit"]));
        assert_eq!(info["idMaxLength"], 36);
        let fields = info["supportedFields"].as_array().unwrap();
        assert!(!fields.contains(&json!("isbn")) && fields.contains(&json!("seriesIndex")));
        assert_eq!(info["bookUrlTemplate"], "https://bookwalker.jp/de{id}/");
        assert_eq!(
            info["rateLimit"],
            json!({ "maxConcurrency": 1, "minIntervalMs": 3000 })
        );
        assert_eq!(info["color"], "#ff6600");
    }

    #[tokio::test]
    async fn search_offers_each_series_once_as_its_first_volume() {
        let fake = Fake::new();
        let base = provider(fake.clone(), None).await;
        let (status, body, _) = get(&base, &format!("{FRIEREN}&limit=3"), None).await;
        let body = search_body(&body);
        assert_eq!((status, body.partial), (200, false));
        assert_eq!(ids(&body), ["898cbc54", "d201c056", "92a1f835"]);
        let manga = &body.matches[0];
        assert_eq!(
            (
                manga.media_type.as_str(),
                manga.title.as_str(),
                manga.series[0].series.as_str(),
                manga.series[0].sequence.as_str()
            ),
            ("comic", "葬送のフリーレン（１）", "葬送のフリーレン", "1")
        );
        assert_eq!(body.matches[1].media_type, "book");
        assert!(fake.asked("/prx/list-inner-content/?https://bookwalker.jp/search/?word=%E8%91%AC%E9%80%81%E3%81%AE%E3%83%95%E3%83%AA%E3%83%BC%E3%83%AC%E3%83%B3"));
    }

    #[tokio::test]
    async fn search_honours_the_limit() {
        let fake = Fake::new();
        let base = provider(fake.clone(), None).await;
        let body = search_body(&get(&base, &format!("{FRIEREN}&limit=1"), None).await.1);
        assert_eq!(ids(&body), ["898cbc54"]);
        assert!(
            !fake.asked("/ded201c056-f7a4-431b-9d60-158a4f651890/"),
            "fetched past the limit"
        );
    }

    #[tokio::test]
    async fn a_volume_query_answers_that_volume_first() {
        let fake = Fake::new();
        let base = provider(fake.clone(), None).await;
        let (status, body, _) = get(&base, FRIEREN_3, None).await;
        let body = search_body(&body);
        assert_eq!(status, 200);
        assert_eq!(ids(&body), ["a1689bf0", "7a2109c1", "6cb748eb"]);
        let volume = &body.matches[0];
        assert_eq!(
            (volume.title.as_str(), volume.series[0].sequence.as_str()),
            ("葬送のフリーレン（３）", "3")
        );
        assert_eq!(
            (volume.published_date.as_str(), volume.pages),
            ("2020-12-23", 208)
        );
        // Asked one volume at a time, series grouping off.
        assert!(fake.asked("/prx/list-inner-content/?https://bookwalker.jp/search/?word=%E8%91%AC%E9%80%81%E3%81%AE%E3%83%95%E3%83%AA%E3%83%BC%E3%83%AC%E3%83%B3+3&np=1"));
    }

    #[tokio::test]
    async fn the_asked_for_medium_comes_first() {
        let base = provider(Fake::new(), None).await;
        // "ソードアート・オンライン" (Sword Art Online): the light novel, not its manga.
        let body = search_body(
            &get(
                &base,
                "/search?query=%E3%82%BD%E3%83%BC%E3%83%89%E3%82%A2%E3%83%BC%E3%83%88%E3%83%BB%E3%82%AA%E3%83%B3%E3%83%A9%E3%82%A4%E3%83%B3&mediaType=book&limit=2",
                None,
            )
            .await
            .1,
        );
        assert_eq!(ids(&body), ["e3fcbcd2", "3c94fe1c"]);
        assert!(body.matches.iter().all(|m| m.media_type == "book"));
    }

    #[tokio::test]
    async fn search_answers_audiobooks_with_nothing_needs_a_query_and_finds_nothing() {
        let fake = Fake::new();
        let base = provider(fake.clone(), None).await;
        let (status, body, _) = get(&base, "/search?query=x&mediaType=audiobook", None).await;
        assert_eq!((status, search_body(&body).matches.len()), (200, 0));
        assert_eq!(fake.count(), 0);
        assert_eq!(get(&base, "/search", None).await.0, 400);
        assert_eq!(get(&base, "/search?query=%20", None).await.0, 400);
        let (status, body, _) = get(&base, "/search?query=nothing", None).await;
        assert_eq!(status, 200);
        assert_eq!(body, r#"{"matches":[]}"#);
    }

    #[tokio::test]
    async fn a_volume_nobody_found_falls_back_to_the_series() {
        let fake = Fake::new();
        let base = provider(fake.clone(), None).await;
        // "葬送のフリーレン 99": no such volume, so the series list answers.
        let body = search_body(
            &get(
                &base,
                "/search?query=%E8%91%AC%E9%80%81%E3%81%AE%E3%83%95%E3%83%AA%E3%83%BC%E3%83%AC%E3%83%B3%2099&limit=1",
                None,
            )
            .await
            .1,
        );
        assert_eq!(ids(&body), ["898cbc54"]);
    }

    #[tokio::test]
    async fn lookup() {
        let fake = Fake::new();
        let base = provider(fake.clone(), None).await;
        let (status, body, _) = get(&base, FRIEREN_1, None).await;
        let book: BookMetadata = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (status, book.provider_id.as_str(), book.title.as_str()),
            (
                200,
                "898cbc54-927d-428a-bfd3-20a0eaaaa6b1",
                "葬送のフリーレン（１）"
            )
        );
        assert_eq!(
            get(&base, "/book/00000000-0000-0000-0000-000000000000", None)
                .await
                .0,
            404
        );
        let before = fake.count();
        for missing in [
            "/book/abc",
            "/book/898cbc54927d428abfd320a0eaaaa6b1",
            "/book/conformance-unknown-id",
            "/book/898cbc54-927d-428a-bfd3-20a0eaaaa6b1x",
        ] {
            assert_eq!(get(&base, missing, None).await.0, 404, "{missing}");
        }
        assert_eq!(
            fake.count(),
            before,
            "asked bookwalker about an id it never issues"
        );
    }

    #[tokio::test]
    async fn upstream_rate_limit_is_passed_on_and_pauses_the_provider() {
        let fake = Fake::new();
        let base = provider(fake.clone(), None).await;
        fake.set(Mode::Status(429));
        let (status, _, headers) = get(&base, FRIEREN, None).await;
        assert_eq!(
            (
                status,
                headers.get("retry-after").and_then(|v| v.to_str().ok())
            ),
            (429, Some("42"))
        );
        // BookWalker is fine again, but the provider waits as asked.
        fake.set(Mode::Normal);
        let asked = fake.count();
        assert_eq!(get(&base, FRIEREN_1, None).await.0, 429);
        assert_eq!(fake.count(), asked, "asked bookwalker during the pause");
    }

    #[tokio::test]
    async fn upstream_failure_is_a_bad_gateway() {
        for code in [500, 503, 403] {
            let fake = Fake::new();
            let base = provider(fake.clone(), None).await;
            fake.set(Mode::Status(code));
            assert_eq!(get(&base, FRIEREN, None).await.0, 502, "{code}");
            assert_eq!(get(&base, FRIEREN_1, None).await.0, 502, "{code}");
        }
    }

    #[tokio::test]
    async fn search_marks_answer_partial_when_a_page_fails() {
        let fake = Fake::new();
        *fake.failing_product.lock().unwrap() = Some("d201c056-f7a4-431b-9d60-158a4f651890");
        let base = provider(fake, None).await;
        let body = search_body(&get(&base, &format!("{FRIEREN}&limit=3"), None).await.1);
        assert_eq!(
            (ids(&body), body.partial),
            (vec!["898cbc54", "92a1f835"], true)
        );
    }

    #[tokio::test]
    async fn auth_token() {
        let base = provider(Fake::new(), Some("Bearer s3cret")).await;
        assert_eq!(get(&base, FRIEREN_1, None).await.0, 401);
        assert_eq!(get(&base, FRIEREN, None).await.0, 401);
        assert_eq!(get(&base, FRIEREN_1, Some("Bearer wrong")).await.0, 401);
        assert_eq!(get(&base, FRIEREN_1, Some("Bearer s3cret")).await.0, 200);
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
            client.search("x", true).await,
            Err(BookwalkerError::RateLimited { .. })
        ));
    }
}
