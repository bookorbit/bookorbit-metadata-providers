use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use serde_json::json;

use crate::mangapassion::{Client, Edition, UpstreamError, VOLUMES_PER_PAGE};
use crate::mapping::{
    is_adult, map_edition, map_volume, names_exactly, pick_volume, rank_editions, split_volume,
    trailing_number, volume_page, BookMetadata,
};
use crate::{Config, VERSION};

const DEFAULT_LIMIT: usize = 5;
const MAX_LIMIT: usize = 20;
/// Editions whose volume lists one volume search reads: the series, a reissue and a deluxe
/// edition is the usual set.
const MAX_EDITIONS_PER_VOLUME_SEARCH: usize = 3;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// A volume id (`4719`) or `e` and an edition id (`e776`).
const MAX_ID_LENGTH: usize = 13;

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
    mp: Arc<Client>,
}

pub fn routes(cfg: Arc<Config>, mp: Arc<Client>) -> Router {
    Router::new()
        .route("/provider/info", get(info))
        .route("/search", get(search))
        .route("/book/{id}", get(lookup))
        .with_state(AppState { cfg, mp })
}

async fn info(State(state): State<AppState>) -> Response {
    Json(json!({
        "name": "Manga-Passion",
        "version": VERSION,
        "avatarUrl": "https://media.manga-passion.de/hosting/img/logo/favicon.png",
        "specVersion": "1",
        "authenticationRequired": state.cfg.auth_token.is_some(),
        // Proposed extensions.
        "key": "mangapassion",
        "mediaTypes": ["book", "comic"],
        "lookup": true,
        "supportedFields": [
            "title", "subtitle", "description", "cover", "authors", "publisher", "isbn",
            "publishedYear", "language", "pageCount", "seriesName", "seriesIndex", "genres"
        ],
        "searchParams": ["limit"],
        "idMaxLength": MAX_ID_LENGTH,
        // No `bookUrlTemplate`: a volume's page also names its edition. Every record carries its
        // page as `url`.
        "coverShape": "portrait",
        // The site's link colour, the blue of its logo.
        "color": "#28408b",
        // A volume search sends up to eight requests upstream.
        "rateLimit": {
            "maxConcurrency": 1,
            "minIntervalMs": 4 * state.mp.interval().as_millis() as u64,
        },
    }))
    .into_response()
}

#[derive(Serialize)]
struct SearchAnswer {
    matches: Vec<BookMetadata>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    partial: bool,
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
    let query = param("query");
    if query.is_empty() && param("isbn").is_empty() {
        return error(StatusCode::BAD_REQUEST, "query is required");
    }
    // Manga-Passion's API cannot look a volume up by ISBN, and it lists no audiobooks.
    if query.is_empty() || param("mediaType") == "audiobook" {
        return Json(json!({ "matches": [] })).into_response();
    }
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(DEFAULT_LIMIT, |n| n.clamp(1, MAX_LIMIT));

    let found = tokio::time::timeout(REQUEST_TIMEOUT, find(&state, query, param("author"), limit))
        .await
        .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));
    match found {
        Ok(answer) => Json(answer).into_response(),
        Err(err) => upstream_error("search", err),
    }
}

async fn find(
    state: &AppState,
    query: &str,
    author: &str,
    limit: usize,
) -> Result<SearchAnswer, UpstreamError> {
    let (mut title, mut volume) = split_volume(query);
    // "Berserk 3" searches for "Berserk"; whether the 3 is a volume is decided by what is found.
    let bare = volume.is_empty().then(|| trailing_number(query)).flatten();
    let search_title = bare.as_ref().map_or(title.as_str(), |(t, _)| t.as_str());
    let editions = state.mp.search_editions(search_title, false).await?;
    // The same search, cut to works tagged as erotic: search answers carry no tags.
    let adult: HashSet<u64> = state
        .mp
        .search_editions(search_title, true)
        .await?
        .iter()
        .map(|e| e.id)
        .collect();
    if let Some((stripped, number)) = bare {
        // An edition named with the number ("Mob Psycho 100") keeps it as part of the title.
        if !editions.iter().any(|e| names_exactly(e, query)) {
            title = stripped;
            volume = number;
        }
    }
    let allowed = |e: &&Edition| !(state.cfg.exclude_adult && adult.contains(&e.id));
    let as_editions = |editions: &[Edition]| -> Vec<BookMetadata> {
        rank_editions(editions, &title, author, None)
            .into_iter()
            .filter(allowed)
            .take(limit)
            .map(|e| map_edition(e, adult.contains(&e.id)))
            .collect()
    };
    let Ok(number) = volume.parse::<f64>() else {
        return Ok(SearchAnswer {
            matches: as_editions(&editions),
            partial: false,
        });
    };

    let mut failure = None;
    let mut picks = Vec::new();
    for edition in rank_editions(&editions, &title, author, Some(number))
        .into_iter()
        .filter(allowed)
        .take(MAX_EDITIONS_PER_VOLUME_SEARCH)
    {
        match find_volume(&state.mp, edition.id, number).await {
            Ok(Some(id)) => picks.push(id),
            Ok(None) | Err(UpstreamError::NotFound) => {}
            Err(err) => {
                failure = Some(err);
                break;
            }
        }
    }
    let mut matches = Vec::new();
    for id in picks.into_iter().take(limit) {
        match state.mp.volume(id).await {
            Ok(v) => {
                if state.cfg.exclude_adult && v.edition.as_ref().is_some_and(is_adult) {
                    continue;
                }
                matches.push(map_volume(&v));
            }
            Err(UpstreamError::NotFound) => {}
            Err(err) => {
                failure = Some(err);
                break;
            }
        }
    }
    if matches.is_empty() {
        if let Some(err) = failure {
            return Err(err);
        }
        // No edition lists that volume yet: the editions themselves are the next best answer.
        return Ok(SearchAnswer {
            matches: as_editions(&editions),
            partial: false,
        });
    }
    Ok(SearchAnswer {
        matches,
        partial: failure.is_some(),
    })
}

/// The id of the volume numbered `number` in an edition. The list is read by number, a page of
/// 100 at a time; variant covers and boxes share numbers, so the volume can sit a page later
/// than its number says, or a page earlier when the edition skips numbers.
async fn find_volume(mp: &Client, edition: u64, number: f64) -> Result<Option<u64>, UpstreamError> {
    let page = volume_page(number);
    let volumes = mp.volumes(edition, page).await?;
    if let Some(v) = pick_volume(&volumes, number) {
        return Ok(Some(v.id));
    }
    let highest = volumes
        .iter()
        .filter_map(|v| v.number)
        .fold(f64::MIN, f64::max);
    let lowest = volumes.first().and_then(|v| v.number);
    let other = if volumes.len() == VOLUMES_PER_PAGE && highest < number {
        page + 1
    } else if page > 1 && lowest.is_none_or(|lowest| lowest > number) {
        page - 1
    } else {
        return Ok(None);
    };
    let volumes = mp.volumes(edition, other).await?;
    Ok(pick_volume(&volumes, number).map(|v| v.id))
}

async fn lookup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw): Path<String>,
) -> Response {
    if let Some(denied) = deny_unauthorized(&state, &headers) {
        return denied;
    }
    let (edition, digits) = match raw.strip_prefix('e') {
        Some(rest) => (true, rest),
        None => (false, raw.as_str()),
    };
    let valid = (1..=12).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit());
    let Some(id) = valid.then(|| digits.parse::<u64>().ok()).flatten() else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };

    let result = tokio::time::timeout(REQUEST_TIMEOUT, async {
        if edition {
            let e = state.mp.edition(id).await?;
            Ok(map_edition(&e, false))
        } else {
            Ok(map_volume(&state.mp.volume(id).await?))
        }
    })
    .await
    .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));
    match result {
        Ok(book) => Json(book).into_response(),
        Err(err) => upstream_error("lookup", err),
    }
}

/// Status codes are part of the contract: a client backs off on 429 and treats 5xx as a failure,
/// never as "no results".
fn upstream_error(op: &str, err: UpstreamError) -> Response {
    match err {
        UpstreamError::RateLimited {
            retry_after_seconds,
        } => {
            let mut res = error(StatusCode::TOO_MANY_REQUESTS, "rate limited");
            res.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(retry_after_seconds));
            res
        }
        UpstreamError::NotFound => error(StatusCode::NOT_FOUND, "Not found"),
        UpstreamError::Failed(message) => {
            eprintln!("[provider.{op}] [fail] error={message:?} - manga-passion request failed");
            error(StatusCode::BAD_GATEWAY, "manga-passion unavailable")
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};

    use super::*;
    use crate::mangapassion::Gate;

    #[derive(Default)]
    struct Upstream {
        /// An error status every route answers with instead, when not zero.
        status: AtomicU16,
        requests: AtomicUsize,
    }

    /// Answers like api.manga-passion.de from the captured fixtures.
    async fn fake_mangapassion(upstream: Arc<Upstream>) -> String {
        let app = Router::new()
            .route(
                "/editions",
                get({
                    let upstream = upstream.clone();
                    move |Query(q): Query<HashMap<String, String>>| async move {
                        let adult = q.contains_key("sources.tags.id[]");
                        let body = match (q.get("search").map(String::as_str), adult) {
                            (Some("Berserk"), false) => {
                                include_str!("../testdata/search-berserk.json")
                            }
                            (Some("Berserk"), true) => {
                                include_str!("../testdata/search-berserk-adult.json")
                            }
                            (Some("Killing Stalking"), false) => {
                                include_str!("../testdata/search-killing-stalking.json")
                            }
                            (Some("Killing Stalking"), true) => {
                                include_str!("../testdata/search-killing-stalking-adult.json")
                            }
                            _ => include_str!("../testdata/search-empty.json"),
                        };
                        fixture(&upstream, Some(body))
                    }
                }),
            )
            .route(
                "/editions/{id}",
                get({
                    let upstream = upstream.clone();
                    move |Path(id): Path<String>| async move {
                        let body = (id == "776").then_some(include_str!("../testdata/edition-776.json"));
                        fixture(&upstream, body)
                    }
                }),
            )
            .route(
                "/editions/{id}/volumes",
                get({
                    let upstream = upstream.clone();
                    move |Path(id): Path<String>, Query(q): Query<HashMap<String, String>>| async move {
                        let first = q.get("page").map(String::as_str) == Some("1");
                        let body = if id == "776" && first {
                            include_str!("../testdata/edition-776-volumes.json")
                        } else {
                            "[]"
                        };
                        fixture(&upstream, Some(body))
                    }
                }),
            )
            .route(
                "/volumes/{id}",
                get(move |Path(id): Path<String>| async move {
                    let body = match id.as_str() {
                        "4719" => Some(include_str!("../testdata/volume-4719.json")),
                        "22446" => Some(include_str!("../testdata/volume-22446.json")),
                        _ => None,
                    };
                    fixture(&upstream, body)
                }),
            );
        serve(app).await
    }

    fn fixture(upstream: &Upstream, body: Option<&'static str>) -> Response {
        upstream.requests.fetch_add(1, Ordering::SeqCst);
        match (upstream.status.load(Ordering::SeqCst), body) {
            (0, Some(body)) => (StatusCode::OK, body).into_response(),
            (0, None) => (
                StatusCode::NOT_FOUND,
                include_str!("../testdata/not-found.json"),
            )
                .into_response(),
            (code, _) => (
                StatusCode::from_u16(code).unwrap(),
                [(header::RETRY_AFTER, "42")],
                "",
            )
                .into_response(),
        }
    }

    async fn serve(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    async fn provider(auth_token: Option<&str>, exclude_adult: bool) -> (String, Arc<Upstream>) {
        let upstream = Arc::new(Upstream::default());
        let base = fake_mangapassion(upstream.clone()).await;
        let cfg = Config {
            auth_token: auth_token.map(str::to_string),
            exclude_adult,
        };
        let client = Client::new(&base, "test", 2, Duration::ZERO);
        (
            serve(routes(Arc::new(cfg), Arc::new(client))).await,
            upstream,
        )
    }

    async fn get_json(url: &str, auth: Option<&str>) -> (u16, serde_json::Value, HeaderMap) {
        let mut req = reqwest::Client::new().get(url);
        if let Some(auth) = auth {
            req = req.header("Authorization", auth);
        }
        let res = req.send().await.unwrap();
        let status = res.status().as_u16();
        let headers = res.headers().clone();
        let body =
            serde_json::from_slice(&res.bytes().await.unwrap()).unwrap_or(serde_json::Value::Null);
        (status, body, headers)
    }

    fn ids(body: &serde_json::Value) -> Vec<String> {
        body["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["providerId"].as_str().unwrap().to_string())
            .collect()
    }

    #[tokio::test]
    async fn info_declares_the_contract() {
        let (base, _) = provider(None, false).await;
        let (code, body, _) = get_json(&format!("{base}/provider/info"), None).await;
        assert_eq!(code, 200);
        assert_eq!(
            (
                body["key"].as_str(),
                body["lookup"].as_bool(),
                body["authenticationRequired"].as_bool(),
                body["color"].as_str()
            ),
            (
                Some("mangapassion"),
                Some(true),
                Some(false),
                Some("#28408b")
            )
        );
        assert_eq!(body["mediaTypes"], json!(["book", "comic"]));
    }

    #[tokio::test]
    async fn search_finds_the_asked_for_volume() {
        let (base, _) = provider(None, false).await;
        for query in ["Berserk Band 3", "Berserk 3", "Berserk Vol. 03"] {
            let (code, body, _) =
                get_json(&format!("{base}/search?query={query}&mediaType=book"), None).await;
            assert_eq!(code, 200, "{query}");
            assert_eq!(ids(&body), ["4719"], "{query}");
            let book = &body["matches"][0];
            assert_eq!(
                (
                    book["title"].as_str(),
                    book["isbn13"].as_str(),
                    book["series"][0]["sequence"].as_str()
                ),
                (Some("Berserk 3"), Some("9783899213249"), Some("3")),
                "{query}"
            );
        }
    }

    #[tokio::test]
    async fn search_for_a_title_answers_its_editions() {
        let (base, upstream) = provider(None, false).await;
        let (code, body, _) = get_json(&format!("{base}/search?query=Berserk"), None).await;
        assert_eq!(code, 200);
        let found = ids(&body);
        assert_eq!(found.len(), 5);
        assert_eq!(found[..2], ["e776", "e779"]);
        // The search and its adult cut, nothing else.
        assert_eq!(upstream.requests.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn search_falls_back_to_editions_without_that_volume() {
        let (base, _) = provider(None, false).await;
        let (code, body, _) = get_json(&format!("{base}/search?query=Berserk+Band+99"), None).await;
        assert_eq!(code, 200);
        assert_eq!(ids(&body)[0], "e776");
    }

    #[tokio::test]
    async fn search_marks_and_can_exclude_adult_works() {
        let (base, _) = provider(None, false).await;
        let (_, body, _) = get_json(&format!("{base}/search?query=Killing+Stalking"), None).await;
        assert_eq!(body["matches"][0]["providerId"], "e337");
        assert_eq!(body["matches"][0]["genres"], json!(["Adult"]));

        let (base, _) = provider(None, true).await;
        let (code, body, _) =
            get_json(&format!("{base}/search?query=Killing+Stalking"), None).await;
        assert_eq!(code, 200);
        let found = ids(&body);
        assert!(!found.is_empty());
        for adult in ["e337", "e397", "e370", "e5773"] {
            assert!(!found.contains(&adult.to_string()), "{found:?}");
        }
    }

    #[tokio::test]
    async fn search_answers_empty_and_refuses_no_query() {
        let (base, _) = provider(None, false).await;
        let (code, body, _) = get_json(&format!("{base}/search?query=nothing"), None).await;
        assert_eq!((code, body), (200, json!({ "matches": [] })));
        for query in ["query=Berserk&mediaType=audiobook", "isbn=9783899213249"] {
            let (code, body, _) = get_json(&format!("{base}/search?{query}"), None).await;
            assert_eq!((code, body), (200, json!({ "matches": [] })), "{query}");
        }
        let (code, _, _) = get_json(&format!("{base}/search"), None).await;
        assert_eq!(code, 400);
    }

    #[tokio::test]
    async fn lookup_answers_volumes_and_editions_and_404() {
        let (base, upstream) = provider(None, false).await;
        let (code, body, _) = get_json(&format!("{base}/book/4719"), None).await;
        assert_eq!(
            (code, body["providerId"].as_str(), body["title"].as_str()),
            (200, Some("4719"), Some("Berserk 3"))
        );
        let (code, body, _) = get_json(&format!("{base}/book/e776"), None).await;
        assert_eq!(
            (code, body["providerId"].as_str(), body["title"].as_str()),
            (200, Some("e776"), Some("Berserk"))
        );
        for id in ["5", "e5"] {
            let (code, _, _) = get_json(&format!("{base}/book/{id}"), None).await;
            assert_eq!(code, 404, "lookup {id}");
        }
        let asked = upstream.requests.load(Ordering::SeqCst);
        // Not an id at all: answered without asking upstream.
        for id in ["abc", "e", "e12x", "..", "4719v3", &"9".repeat(13)] {
            let (code, _, _) = get_json(&format!("{base}/book/{id}"), None).await;
            assert_eq!(code, 404, "lookup {id}");
        }
        assert_eq!(upstream.requests.load(Ordering::SeqCst), asked);
    }

    #[tokio::test]
    async fn upstream_failure_and_throttle() {
        let (base, upstream) = provider(None, false).await;
        upstream.status.store(500, Ordering::SeqCst);
        let (code, _, _) = get_json(&format!("{base}/book/4719"), None).await;
        assert_eq!(code, 502);
        let (code, _, _) = get_json(&format!("{base}/search?query=Berserk"), None).await;
        assert_eq!(code, 502);
        upstream.status.store(429, Ordering::SeqCst);
        let (code, _, headers) = get_json(&format!("{base}/search?query=Berserk"), None).await;
        assert_eq!(
            (
                code,
                headers.get("retry-after").and_then(|v| v.to_str().ok())
            ),
            (429, Some("42"))
        );
        // Throttled once, the provider waits it out instead of asking again.
        let asked = upstream.requests.load(Ordering::SeqCst);
        upstream.status.store(0, Ordering::SeqCst);
        let (code, _, _) = get_json(&format!("{base}/book/4719"), None).await;
        assert_eq!(code, 429);
        assert_eq!(upstream.requests.load(Ordering::SeqCst), asked);
    }

    #[tokio::test]
    async fn auth_token() {
        let (base, _) = provider(Some("Bearer s3cret"), false).await;
        let url = format!("{base}/search?query=Berserk");
        assert_eq!(get_json(&url, None).await.0, 401);
        assert_eq!(get_json(&url, Some("Bearer s3cret")).await.0, 200);
        assert_eq!(get_json(&format!("{base}/book/4719"), None).await.0, 401);
        assert_eq!(
            get_json(&format!("{base}/provider/info"), None).await.0,
            200
        );
    }

    #[tokio::test]
    async fn gate_turns_a_long_queue_into_a_429() {
        let gate = Gate::new(1, Duration::from_secs(10));
        assert!(gate.enter().await.is_ok());
        gate.push_back(Duration::from_secs(20));
        assert!(matches!(
            gate.enter().await,
            Err(UpstreamError::RateLimited { .. })
        ));
    }
}
