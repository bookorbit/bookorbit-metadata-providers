use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use regex::Regex;
use serde_json::json;

use crate::atsumoe::{Client, UpstreamError};
use crate::mapping::{
    author_matches, find_volume, map_work, names_exactly, shares_a_word, split_volume,
    BookMetadata, Work,
};
use crate::{Config, VERSION};

const DEFAULT_LIMIT: usize = 5;
const MAX_LIMIT: usize = 20;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// A series id, then `v` and a volume for one volume of it: `CM0wz`, `CM0wzv3`, `CM0wzv10.5`.
const MAX_ID_LENGTH: usize = 24;
/// The site's ids are four or five letters, digits, `_` or `-`. The id part is matched lazily, so
/// `CM0wzv3` reads as volume 3 of `CM0wz`; the lookup falls back to the whole id if that series
/// does not exist.
static BOOK_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([A-Za-z0-9_-]{1,16}?)(?:v([0-9]{1,4}(?:\.[0-9]{1,2})?))?$")
        .expect("valid id pattern")
});

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
    atsu: Arc<Client>,
}

pub fn routes(cfg: Arc<Config>, atsu: Arc<Client>) -> Router {
    Router::new()
        .route("/provider/info", get(info))
        .route("/search", get(search))
        .route("/book/{id}", get(lookup))
        .with_state(AppState { cfg, atsu })
}

async fn info(State(state): State<AppState>) -> Response {
    Json(json!({
        "name": "Atsumaru",
        "version": VERSION,
        "avatarUrl": "https://atsu.moe/favicon/apple-touch-icon.png",
        "specVersion": "1",
        "authenticationRequired": state.cfg.auth_token.is_some(),
        // Proposed extensions.
        "key": "atsumoe",
        "mediaTypes": ["book", "comic"],
        "lookup": true,
        "supportedFields": [
            "title", "subtitle", "description", "cover", "authors", "isbn", "publishedYear",
            "seriesName", "seriesIndex", "genres", "communityRating"
        ],
        "searchParams": ["limit"],
        "idMaxLength": MAX_ID_LENGTH,
        // No `bookUrlTemplate`: a volume's id is not a page. Every record carries its series' page.
        "coverShape": "portrait",
        // The site's `--color-accent`.
        "color": "#8e7ce6",
        "rateLimit": {
            "maxConcurrency": state.cfg.max_concurrency,
            "minIntervalMs": state.cfg.min_interval.as_millis() as u64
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
    let query = q.get("query").map(|v| v.trim()).unwrap_or_default();
    if query.is_empty() {
        return error(StatusCode::BAD_REQUEST, "query is required");
    }
    if q.get("mediaType").map(String::as_str) == Some("audiobook") {
        return Json(json!({ "matches": [] })).into_response();
    }
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(DEFAULT_LIMIT, |n| n.clamp(1, MAX_LIMIT));
    let author = q.get("author").map(|v| v.trim()).unwrap_or_default();
    let (title, volume) = split_volume(query);

    let result = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let found = state
            .atsu
            .search(&title, limit, state.cfg.exclude_adult)
            .await?;
        if found.is_empty() {
            return Ok(Vec::new());
        }
        let genres = state.atsu.genres().await;
        let mut works: Vec<Work> = found
            .into_iter()
            .map(|doc| Work::from_search(doc, &genres))
            .filter(|w| shares_a_word(w, &title))
            .collect();
        // The asked-for author's series first, then one named exactly as asked, otherwise the
        // site's own order: "Spy x Family" is the series, not "Spy x Family: Family Portrait".
        works.sort_by_key(|w| (!author_matches(w, author), !names_exactly(w, &title)));
        // The best match's own volume entry gives that book its cover; the others keep the
        // series', which saves a request per record.
        let volumes = match works.first() {
            Some(best) if !volume.is_empty() => state.atsu.volumes(&best.id).await?,
            _ => Vec::new(),
        };
        let first = find_volume(&volumes, &volume);
        Ok(works
            .iter()
            .enumerate()
            .map(|(i, w)| map_work(w, &volume, if i == 0 { first } else { None }))
            .collect::<Vec<BookMetadata>>())
    })
    .await
    .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));

    match result {
        Ok(matches) => Json(json!({ "matches": matches })).into_response(),
        Err(err) => upstream_error("search", err),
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
    let Some(captures) = BOOK_ID.captures(&raw) else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };
    let id = captures[1].to_string();
    let volume = captures.get(2).map_or("", |m| m.as_str()).to_string();

    let result = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let (page, id, volume) = match state.atsu.page(&id).await {
            Ok(page) => (page, id, volume),
            // `Abv3` may be a series of its own rather than volume 3 of `Ab`.
            Err(UpstreamError::NotFound) if !volume.is_empty() => {
                (state.atsu.page(&raw).await?, raw.clone(), String::new())
            }
            Err(err) => return Err(err),
        };
        if page.is_adult && state.cfg.exclude_adult {
            return Err(UpstreamError::NotFound);
        }
        let volumes = if volume.is_empty() {
            Vec::new()
        } else {
            state.atsu.volumes(&id).await?
        };
        let work = Work::from_page(page);
        Ok(map_work(&work, &volume, find_volume(&volumes, &volume)))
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
            eprintln!("[provider.{op}] [fail] error={message:?} - atsu.moe request failed");
            error(StatusCode::BAD_GATEWAY, "atsu.moe unavailable")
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
    use std::sync::atomic::{AtomicU16, Ordering};
    use std::sync::Mutex;

    use super::*;
    use crate::mapping::tests::{GENRES, PAGE_CM0WZ, SEARCH_BERSERK, VOLUMES_CM0WZ};

    const SEARCH_EMPTY: &str = include_str!("../testdata/search-empty.json");
    const PAGE_UNKNOWN: &str = include_str!("../testdata/page-unknown.json");

    /// The real page under an id that ends like a volume.
    static PAGE_XYZV7: LazyLock<String> =
        LazyLock::new(|| PAGE_CM0WZ.replacen("\"CM0wz\"", "\"Xyzv7\"", 1));
    /// The real page flagged 18+, for the switch that leaves such works out.
    static PAGE_ADULT: LazyLock<String> = LazyLock::new(|| {
        PAGE_CM0WZ.replacen("\"CM0wz\"", "\"Adlt\"", 1).replacen(
            "\"isAdult\": false",
            "\"isAdult\": true",
            1,
        )
    });

    /// What the fake site was asked, so a test can check the adult filter went out.
    type Seen = Arc<Mutex<Vec<String>>>;

    /// Answers like atsu.moe from the captured fixtures.
    async fn fake_atsu(status: Arc<AtomicU16>, seen: Seen) -> String {
        let app = Router::new()
            .route(
                "/collections/manga/documents/search",
                get({
                    let status = status.clone();
                    move |Query(q): Query<HashMap<String, String>>| async move {
                        seen.lock()
                            .unwrap()
                            .push(q.get("filter_by").cloned().unwrap_or_default());
                        fixture(
                            &status,
                            if q.get("q").map(String::as_str) == Some("Berserk") {
                                SEARCH_BERSERK
                            } else {
                                SEARCH_EMPTY
                            },
                        )
                    }
                }),
            )
            .route(
                "/api/manga/page",
                get({
                    let status = status.clone();
                    move |Query(q): Query<HashMap<String, String>>| async move {
                        match q.get("id").map(String::as_str) {
                            Some("CM0wz") => fixture(&status, PAGE_CM0WZ),
                            // Volume 7 of nothing: a series whose own id ends in `v7`.
                            Some("Xyzv7") => fixture(&status, &PAGE_XYZV7),
                            Some("Adlt") => fixture(&status, &PAGE_ADULT),
                            // The site answers an unknown id with 200 and no page.
                            _ => fixture(&status, PAGE_UNKNOWN),
                        }
                    }
                }),
            )
            .route(
                "/api/volumes",
                get({
                    let status = status.clone();
                    move || async move { fixture(&status, VOLUMES_CM0WZ) }
                }),
            )
            .route(
                "/api/explore/availableFilters",
                get(move || async move { fixture(&status, GENRES) }),
            );
        serve(app).await
    }

    fn fixture(status: &AtomicU16, body: &str) -> Response {
        match status.load(Ordering::SeqCst) {
            0 => (StatusCode::OK, body.to_string()).into_response(),
            code => (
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

    struct Provider {
        base: String,
        status: Arc<AtomicU16>,
        seen: Seen,
    }

    async fn provider(auth_token: Option<&str>, exclude_adult: bool) -> Provider {
        let status = Arc::new(AtomicU16::new(0));
        let seen: Seen = Arc::default();
        let upstream = fake_atsu(status.clone(), seen.clone()).await;
        let cfg = Config {
            auth_token: auth_token.map(str::to_string),
            min_interval: Duration::from_millis(500),
            max_concurrency: 2,
            exclude_adult,
        };
        let client = Client::new(&upstream, "test", Duration::ZERO, 2);
        Provider {
            base: serve(routes(Arc::new(cfg), Arc::new(client))).await,
            status,
            seen,
        }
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

    #[tokio::test]
    async fn info_declares_the_contract() {
        let p = provider(None, false).await;
        let (code, body, _) = get_json(&format!("{}/provider/info", p.base), None).await;
        assert_eq!(code, 200);
        assert_eq!(
            (
                body["key"].as_str(),
                body["name"].as_str(),
                body["lookup"].as_bool(),
                body["authenticationRequired"].as_bool()
            ),
            (Some("atsumoe"), Some("Atsumaru"), Some(true), Some(false))
        );
        assert_eq!(body["rateLimit"]["minIntervalMs"], 500);
        assert_eq!(body["rateLimit"]["maxConcurrency"], 2);
        assert_eq!(body["color"], "#8e7ce6");
    }

    #[tokio::test]
    async fn search_maps_hits_with_genre_names() {
        let p = provider(None, false).await;
        let (code, body, _) = get_json(
            &format!("{}/search?query=Berserk&mediaType=book", p.base),
            None,
        )
        .await;
        assert_eq!(code, 200);
        let matches = body["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 4);
        assert_eq!(matches[0]["providerId"], "CM0wz");
        assert_eq!(matches[0]["title"], "Berserk");
        assert_eq!(matches[0]["genres"][0], "Action");
        assert_eq!(matches[0]["url"], "https://atsu.moe/manga/CM0wz");
        // Adult works are asked for by default.
        assert_eq!(p.seen.lock().unwrap()[0], "hidden:!=true");
    }

    #[tokio::test]
    async fn search_strips_the_volume_and_gives_the_best_match_its_cover() {
        let p = provider(None, false).await;
        let (code, body, _) =
            get_json(&format!("{}/search?query=Berserk+Vol.+3", p.base), None).await;
        assert_eq!(code, 200);
        let matches = body["matches"].as_array().unwrap();
        assert_eq!(matches[0]["providerId"], "CM0wzv3");
        assert_eq!(matches[0]["title"], "Berserk, Vol. 3");
        assert_eq!(matches[0]["series"][0]["sequence"], "3");
        assert!(matches[0]["cover"]
            .as_str()
            .unwrap()
            .ends_with("-large.webp"));
        assert_eq!(matches[1]["providerId"], "Bb7s6v3");
    }

    #[tokio::test]
    async fn search_puts_the_asked_for_author_first() {
        let p = provider(None, false).await;
        let (_, body, _) = get_json(
            &format!("{}/search?query=Berserk&author=Ichika+Isshiki", p.base),
            None,
        )
        .await;
        assert_eq!(body["matches"][0]["providerId"], "Bb7s6");
    }

    #[tokio::test]
    async fn search_can_leave_out_adult_works() {
        let p = provider(None, true).await;
        let (code, _, _) = get_json(&format!("{}/search?query=Berserk", p.base), None).await;
        assert_eq!(code, 200);
        assert_eq!(p.seen.lock().unwrap()[0], "hidden:!=true && isAdult:=false");
    }

    #[tokio::test]
    async fn search_answers_empty_and_refuses_no_query() {
        let p = provider(None, false).await;
        let (code, body, _) = get_json(&format!("{}/search?query=nothing", p.base), None).await;
        assert_eq!(
            (code, body["matches"].as_array().map(Vec::len)),
            (200, Some(0))
        );
        let (code, body, _) = get_json(
            &format!("{}/search?query=Berserk&mediaType=audiobook", p.base),
            None,
        )
        .await;
        assert_eq!(
            (code, body["matches"].as_array().map(Vec::len)),
            (200, Some(0))
        );
        let (code, _, _) = get_json(&format!("{}/search", p.base), None).await;
        assert_eq!(code, 400);
        let (code, _, _) = get_json(&format!("{}/search?query=+", p.base), None).await;
        assert_eq!(code, 400);
    }

    #[tokio::test]
    async fn lookup_answers_a_series_a_volume_and_404() {
        let p = provider(None, false).await;
        let (code, body, _) = get_json(&format!("{}/book/CM0wz", p.base), None).await;
        assert_eq!(
            (code, body["providerId"].as_str(), body["title"].as_str()),
            (200, Some("CM0wz"), Some("Berserk"))
        );
        assert!(body["tags"].as_array().is_some_and(|t| !t.is_empty()));
        let (code, body, _) = get_json(&format!("{}/book/CM0wzv3", p.base), None).await;
        assert_eq!(
            (
                code,
                body["providerId"].as_str(),
                body["title"].as_str(),
                body["series"][0]["sequence"].as_str()
            ),
            (200, Some("CM0wzv3"), Some("Berserk, Vol. 3"), Some("3"))
        );
        // `Xyz` does not exist, so `Xyzv7` is a series of its own.
        let (code, body, _) = get_json(&format!("{}/book/Xyzv7", p.base), None).await;
        assert_eq!(
            (code, body["providerId"].as_str(), body["title"].as_str()),
            (200, Some("Xyzv7"), Some("Berserk"))
        );
        for id in [
            "ZZZZ",
            "ZZZZv3",
            "..",
            "a.b",
            &"a".repeat(17),
            "conformance-unknown-id",
        ] {
            let (code, _, _) = get_json(&format!("{}/book/{id}", p.base), None).await;
            assert_eq!(code, 404, "lookup {id}");
        }
    }

    #[tokio::test]
    async fn lookup_flags_or_hides_adult_works() {
        let p = provider(None, false).await;
        let (code, body, _) = get_json(&format!("{}/book/Adlt", p.base), None).await;
        assert_eq!(code, 200);
        assert!(body["genres"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g == "Adult"));
        let p = provider(None, true).await;
        let (code, _, _) = get_json(&format!("{}/book/Adlt", p.base), None).await;
        assert_eq!(code, 404);
    }

    #[tokio::test]
    async fn upstream_throttle_and_failure() {
        let p = provider(None, false).await;
        p.status.store(429, Ordering::SeqCst);
        let (code, _, headers) = get_json(&format!("{}/search?query=Berserk", p.base), None).await;
        assert_eq!(
            (
                code,
                headers.get("retry-after").and_then(|v| v.to_str().ok())
            ),
            (429, Some("42"))
        );
        let (code, _, _) = get_json(&format!("{}/book/CM0wz", p.base), None).await;
        assert_eq!(code, 429);
        p.status.store(500, Ordering::SeqCst);
        let (code, _, _) = get_json(&format!("{}/book/CM0wz", p.base), None).await;
        assert_eq!(code, 502);
        let (code, _, _) = get_json(&format!("{}/search?query=Berserk", p.base), None).await;
        assert_eq!(code, 502);
    }

    #[tokio::test]
    async fn auth_token() {
        let p = provider(Some("Bearer s3cret"), false).await;
        let url = format!("{}/search?query=Berserk", p.base);
        assert_eq!(get_json(&url, None).await.0, 401);
        assert_eq!(get_json(&url, Some("Bearer s3cret")).await.0, 200);
        assert_eq!(
            get_json(&format!("{}/book/CM0wz", p.base), Some("wrong"))
                .await
                .0,
            401
        );
        assert_eq!(
            get_json(&format!("{}/provider/info", p.base), None).await.0,
            200
        );
    }

    #[tokio::test]
    async fn pacer_turns_a_long_queue_into_a_429() {
        let pacer = crate::atsumoe::Pacer::new(Duration::from_secs(10));
        assert!(pacer.wait().await.is_ok());
        pacer.push_back(Duration::from_secs(20));
        assert!(matches!(
            pacer.wait().await,
            Err(UpstreamError::RateLimited { .. })
        ));
    }
}
