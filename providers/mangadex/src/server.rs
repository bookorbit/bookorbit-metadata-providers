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

use crate::mangadex::{parse_volume, Client, Cover, Manga, Statistics, UpstreamError};
use crate::mapping::{
    author_matches, is_doujinshi, map_manga, names_exactly, shares_a_word, split_volume,
    BookMetadata, Context,
};
use crate::{Config, VERSION};

const DEFAULT_LIMIT: usize = 5;
const MAX_LIMIT: usize = 20;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// A MangaDex manga id, then `v` and a volume for one volume of it:
/// `801513ba-a712-498c-8f57-cae55b38cc92v3`.
const MAX_ID_LENGTH: usize = 48;
static BOOK_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})(?:v([0-9]{1,4}(?:\.[0-9]{1,2})?))?$",
    )
    .expect("valid id pattern")
});
/// Series asked of MangaDex per search, ranked here, then cut to the client's limit. Its relevance
/// order is loose, so the series itself can sit well below fan works named after it.
const CANDIDATES: usize = 30;
/// A search costs MangaDex up to this many requests: the search, the statistics and a page or two
/// of covers for a volume.
const REQUESTS_PER_SEARCH: u32 = 3;

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
    md: Arc<Client>,
}

pub fn routes(cfg: Arc<Config>, md: Arc<Client>) -> Router {
    Router::new()
        .route("/provider/info", get(info))
        .route("/search", get(search))
        .route("/book/{id}", get(lookup))
        .with_state(AppState { cfg, md })
}

async fn info(State(state): State<AppState>) -> Response {
    Json(json!({
        "name": "MangaDex",
        "version": VERSION,
        "avatarUrl": "https://mangadex.org/pwa/icons/icon-180.png",
        "specVersion": "1",
        "authenticationRequired": state.cfg.auth_token.is_some(),
        // Proposed extensions.
        "key": "mangadex",
        "mediaTypes": ["comic"],
        "lookup": true,
        "supportedFields": [
            "title", "description", "cover", "authors", "publishedYear", "seriesName",
            "seriesIndex", "genres", "communityRating"
        ],
        "searchParams": ["language", "limit"],
        "idMaxLength": MAX_ID_LENGTH,
        // No `bookUrlTemplate`: a volume's id is not a page. Every record carries its series' page.
        "coverShape": "portrait",
        // MangaDex's own `--md-primary`.
        "color": "#ff6740",
        "rateLimit": {
            "maxConcurrency": 1,
            "minIntervalMs": (state.cfg.min_interval * REQUESTS_PER_SEARCH).as_millis() as u64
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
    let query = param("query");
    if query.is_empty() {
        return error(StatusCode::BAD_REQUEST, "query is required");
    }
    if param("mediaType") == "audiobook" {
        return Json(json!({ "matches": [] })).into_response();
    }
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(DEFAULT_LIMIT, |n| n.clamp(1, MAX_LIMIT));
    let language = language(&state, param("language"));
    let (title, volume) = split_volume(query);
    let author = param("author");

    let result = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let found = state
            .md
            .search(&title, CANDIDATES, &state.cfg.content_ratings)
            .await?;
        let mut kept: Vec<Manga> = found
            .into_iter()
            .filter(|m| rating_allowed(&state, m) && shares_a_word(m, &title))
            .collect();
        let ids: Vec<&str> = kept.iter().map(|m| m.id.as_str()).collect();
        let stats = supplement("statistics", state.md.statistics(&ids)).await;
        let follows = |m: &Manga| stats.get(&m.id).and_then(|s| s.follows).unwrap_or(0);
        // The asked-for author's series first, then one named exactly as asked, then the work
        // itself before fans' doujinshi of it, then the most followed: MangaDex's relevance
        // order puts "Sousou no Frieren" 17th for "Frieren".
        kept.sort_by_key(|m| {
            (
                !author_matches(m, author),
                !names_exactly(m, &title),
                is_doujinshi(m),
                std::cmp::Reverse(follows(m)),
            )
        });
        kept.truncate(limit);

        // A volume's own cover for the best match only: covers cost a request a series.
        let best = kept.first().map(|m| m.id.as_str());
        let covers = volume_covers(&state, best, &volume).await;
        let matches: Vec<BookMetadata> = kept
            .iter()
            .map(|m| {
                let own_covers = if Some(m.id.as_str()) == best {
                    covers.as_slice()
                } else {
                    &[]
                };
                map_manga(
                    m,
                    &context(&state, &volume, &language, &stats, m, own_covers),
                )
            })
            .collect();
        Ok::<_, UpstreamError>(matches)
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
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Some(denied) = deny_unauthorized(&state, &headers) {
        return denied;
    }
    let raw = raw.to_lowercase();
    let Some(captures) = BOOK_ID.captures(&raw) else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };
    let id = captures[1].to_string();
    let volume = captures.get(2).map_or("", |m| m.as_str()).to_string();
    let language = language(
        &state,
        q.get("language").map(|v| v.trim()).unwrap_or_default(),
    );

    let result = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let manga = state.md.manga(&id).await?;
        if !rating_allowed(&state, &manga) {
            return Err(UpstreamError::NotFound);
        }
        let ids = [id.as_str()];
        let (stats, covers) = tokio::join!(
            supplement("statistics", state.md.statistics(&ids)),
            volume_covers(&state, Some(&id), &volume),
        );
        Ok(map_manga(
            &manga,
            &context(&state, &volume, &language, &stats, &manga, &covers),
        ))
    })
    .await
    .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));

    match result {
        Ok(book) => Json(book).into_response(),
        Err(UpstreamError::NotFound) => error(StatusCode::NOT_FOUND, "Not found"),
        Err(err) => upstream_error("lookup", err),
    }
}

fn context<'a>(
    state: &'a AppState,
    volume: &'a str,
    language: &'a str,
    stats: &HashMap<String, Statistics>,
    m: &Manga,
    covers: &'a [Cover],
) -> Context<'a> {
    Context {
        volume,
        language,
        site: &state.cfg.site,
        uploads: &state.cfg.uploads,
        rating: stats.get(&m.id).and_then(|s| s.rating.as_ref()?.bayesian),
        covers,
    }
}

/// The covers of the manga when a volume was asked for, so the record can carry that volume's.
async fn volume_covers(state: &AppState, id: Option<&str>, volume: &str) -> Vec<Cover> {
    match (id, parse_volume(volume)) {
        (Some(id), Some(volume)) => supplement("covers", state.md.covers(id, volume)).await,
        _ => Vec::new(),
    }
}

/// Ratings and per-volume covers add to a record; when MangaDex fails to send them the record
/// goes out without them rather than not at all.
async fn supplement<T: Default>(
    what: &str,
    request: impl std::future::Future<Output = Result<T, UpstreamError>>,
) -> T {
    request.await.unwrap_or_else(|err| {
        eprintln!("[provider.{what}] [fail] error={err:?} - left out of the answer");
        T::default()
    })
}

/// MangaDex filters by content rating itself; this keeps a record of another rating out even if
/// one slips through.
fn rating_allowed(state: &AppState, m: &Manga) -> bool {
    m.attributes
        .content_rating
        .as_deref()
        .is_none_or(|rating| state.cfg.content_ratings.iter().any(|r| r == rating))
}

/// The client's language, as a primary subtag (`pt-BR` is `pt`), else the configured one.
fn language(state: &AppState, asked: &str) -> String {
    let asked = asked.to_lowercase();
    let primary = asked.split(['-', '_']).next().unwrap_or_default();
    if primary.len() == 2 && primary.chars().all(|c| c.is_ascii_lowercase()) {
        primary.to_string()
    } else {
        state.cfg.language.clone()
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
            eprintln!("[provider.{op}] [fail] error={message:?} - mangadex request failed");
            error(StatusCode::BAD_GATEWAY, "mangadex unavailable")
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

    use super::*;
    use crate::CONTENT_RATINGS;

    const BERSERK: &str = "801513ba-a712-498c-8f57-cae55b38cc92";

    /// What the fake MangaDex answers instead of its fixtures: 0 for the fixture, else a status.
    #[derive(Clone, Default)]
    struct Faults {
        all: Arc<AtomicU16>,
        statistics: Arc<AtomicU16>,
    }

    /// Answers like api.mangadex.org from the captured fixtures.
    async fn fake_mangadex(faults: Faults) -> String {
        let app = Router::new()
            .route(
                "/manga",
                get({
                    let faults = faults.clone();
                    move |Query(q): Query<Vec<(String, String)>>| async move {
                        let title = q
                            .iter()
                            .find(|(k, _)| k == "title")
                            .map(|(_, v)| v.as_str());
                        fixture(
                            &faults.all,
                            if title == Some("Berserk") {
                                include_str!("../testdata/search-berserk.json")
                            } else {
                                include_str!("../testdata/search-empty.json")
                            },
                        )
                    }
                }),
            )
            .route(
                "/manga/{id}",
                get({
                    let faults = faults.clone();
                    move |Path(id): Path<String>| async move {
                        match id.as_str() {
                            BERSERK => {
                                fixture(&faults.all, include_str!("../testdata/manga-berserk.json"))
                            }
                            _ => (
                                StatusCode::NOT_FOUND,
                                include_str!("../testdata/not-found.json"),
                            )
                                .into_response(),
                        }
                    }
                }),
            )
            .route(
                "/statistics/manga",
                get({
                    let faults = faults.clone();
                    move || async move {
                        match faults.statistics.load(Ordering::SeqCst) {
                            0 => {
                                fixture(&faults.all, include_str!("../testdata/stats-berserk.json"))
                            }
                            code => StatusCode::from_u16(code).unwrap().into_response(),
                        }
                    }
                }),
            )
            .route(
                "/cover",
                get(move |Query(q): Query<Vec<(String, String)>>| async move {
                    let offset = q
                        .iter()
                        .find(|(k, _)| k == "offset")
                        .map(|(_, v)| v.as_str());
                    // Only the first page is captured; asking past it would be a bug.
                    assert_eq!(offset, Some("0"), "asked for a second page of covers");
                    fixture(&faults.all, include_str!("../testdata/covers-berserk.json"))
                }),
            );
        serve(app).await
    }

    fn fixture(status: &AtomicU16, body: &'static str) -> Response {
        match status.load(Ordering::SeqCst) {
            0 => (StatusCode::OK, body).into_response(),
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

    async fn provider_with(auth_token: Option<&str>, ratings: &[&str]) -> (String, Faults) {
        let faults = Faults::default();
        let upstream = fake_mangadex(faults.clone()).await;
        let cfg = Config {
            auth_token: auth_token.map(str::to_string),
            site: "https://mangadex.org".into(),
            uploads: "https://uploads.mangadex.org".into(),
            language: "en".into(),
            content_ratings: ratings.iter().map(|r| r.to_string()).collect(),
            min_interval: Duration::from_millis(300),
        };
        let client = Client::new(&upstream, "test", 2, Duration::ZERO);
        (serve(routes(Arc::new(cfg), Arc::new(client))).await, faults)
    }

    async fn provider(auth_token: Option<&str>) -> (String, Faults) {
        provider_with(auth_token, &CONTENT_RATINGS).await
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
        let (base, _) = provider(None).await;
        let (code, body, _) = get_json(&format!("{base}/provider/info"), None).await;
        assert_eq!(code, 200);
        assert_eq!(
            (
                body["key"].as_str(),
                body["lookup"].as_bool(),
                body["authenticationRequired"].as_bool()
            ),
            (Some("mangadex"), Some(true), Some(false))
        );
        assert_eq!(body["mediaTypes"], json!(["comic"]));
        assert_eq!(body["rateLimit"]["minIntervalMs"], 900);
        assert_eq!(body["color"], "#ff6740");
    }

    #[tokio::test]
    async fn search_strips_the_volume_and_puts_it_on_the_series() {
        let (base, _) = provider(None).await;
        let (code, body, _) = get_json(&format!("{base}/search?query=Berserk+Vol.+3"), None).await;
        assert_eq!(code, 200);
        let matches = body["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 5);
        let first = &matches[0];
        assert_eq!(first["providerId"], format!("{BERSERK}v3"));
        assert_eq!(first["title"], "Berserk, Vol. 3");
        assert_eq!(first["series"][0]["sequence"], "3");
        assert_eq!(first["rating"], 4.85);
        assert!(first["cover"]
            .as_str()
            .unwrap()
            .ends_with("/5ca0c30f-e5b7-405c-8014-39b9cdbfbe91.jpg"));
        assert!(first["genres"]
            .as_array()
            .unwrap()
            .contains(&json!("Adult")));
        // Then the most followed of the rest, fans' doujinshi last: "Berserk of Gluttony" before
        // "Berserk - Heartache (Doujinshi)", which MangaDex ranks second.
        assert_eq!(
            matches[1]["providerId"],
            "30196491-8fc2-4961-8886-a58f898b1b3ev3"
        );
        for m in matches {
            assert!(
                !m["tags"].to_string().contains("Doujinshi"),
                "{}",
                m["title"]
            );
        }
    }

    #[tokio::test]
    async fn search_leaves_out_excluded_ratings() {
        let (base, _) = provider_with(None, &["safe", "suggestive"]).await;
        let (code, body, _) = get_json(&format!("{base}/search?query=Berserk"), None).await;
        assert_eq!(code, 200);
        let matches = body["matches"].as_array().unwrap();
        assert!(!matches.is_empty());
        for m in matches {
            assert_ne!(m["providerId"], BERSERK);
            assert!(!m["genres"].to_string().contains("Adult"), "{}", m["title"]);
        }
        let (code, _, _) = get_json(&format!("{base}/book/{BERSERK}"), None).await;
        assert_eq!(code, 404);
    }

    #[tokio::test]
    async fn search_answers_empty_and_refuses_no_query() {
        let (base, _) = provider(None).await;
        let (code, body, _) = get_json(&format!("{base}/search?query=nothing"), None).await;
        assert_eq!(
            (code, body["matches"].as_array().map(Vec::len)),
            (200, Some(0))
        );
        let (code, body, _) = get_json(
            &format!("{base}/search?query=Berserk&mediaType=audiobook"),
            None,
        )
        .await;
        assert_eq!(
            (code, body["matches"].as_array().map(Vec::len)),
            (200, Some(0))
        );
        let (code, _, _) = get_json(&format!("{base}/search"), None).await;
        assert_eq!(code, 400);
    }

    #[tokio::test]
    async fn search_without_ratings_still_answers() {
        let (base, faults) = provider(None).await;
        faults.statistics.store(500, Ordering::SeqCst);
        let (code, body, _) = get_json(&format!("{base}/search?query=Berserk"), None).await;
        assert_eq!(code, 200);
        assert_eq!(body["matches"][0]["providerId"], BERSERK);
        assert!(body["matches"][0].get("rating").is_none());
    }

    #[tokio::test]
    async fn lookup_answers_a_series_a_volume_and_404() {
        let (base, _) = provider(None).await;
        let (code, body, _) = get_json(&format!("{base}/book/{BERSERK}"), None).await;
        assert_eq!(
            (code, body["providerId"].as_str(), body["title"].as_str()),
            (200, Some(BERSERK), Some("Berserk"))
        );
        // A volume's id answers that volume, as the search did.
        let (code, body, _) =
            get_json(&format!("{base}/book/{}v3", BERSERK.to_uppercase()), None).await;
        assert_eq!(
            (
                code,
                body["title"].as_str(),
                body["series"][0]["sequence"].as_str()
            ),
            (200, Some("Berserk, Vol. 3"), Some("3"))
        );
        assert!(body["cover"]
            .as_str()
            .unwrap()
            .ends_with("/5ca0c30f-e5b7-405c-8014-39b9cdbfbe91.jpg"));
        let unknown = "00000000-0000-0000-0000-000000000000";
        for id in [
            unknown,
            "conformance-unknown-id",
            "..",
            &format!("{BERSERK}v"),
            &format!("{BERSERK}v3v4"),
        ] {
            let (code, _, _) = get_json(&format!("{base}/book/{id}"), None).await;
            assert_eq!(code, 404, "lookup {id}");
        }
    }

    #[tokio::test]
    async fn upstream_throttle_answers_429() {
        let (base, faults) = provider(None).await;
        faults.all.store(429, Ordering::SeqCst);
        let (code, _, headers) = get_json(&format!("{base}/search?query=Berserk"), None).await;
        assert_eq!(
            (
                code,
                headers.get("retry-after").and_then(|v| v.to_str().ok())
            ),
            (429, Some("42"))
        );
        // MangaDex said to wait 42 seconds, so the next caller is not sent upstream at all.
        faults.all.store(0, Ordering::SeqCst);
        let (code, _, headers) = get_json(&format!("{base}/book/{BERSERK}"), None).await;
        assert_eq!(code, 429);
        assert!(headers.contains_key("retry-after"));
    }

    #[tokio::test]
    async fn upstream_failure_answers_502() {
        let (base, faults) = provider(None).await;
        faults.all.store(500, Ordering::SeqCst);
        let (code, _, _) = get_json(&format!("{base}/book/{BERSERK}"), None).await;
        assert_eq!(code, 502);
        let (code, _, _) = get_json(&format!("{base}/search?query=Berserk"), None).await;
        assert_eq!(code, 502);
    }

    #[tokio::test]
    async fn auth_token() {
        let (base, _) = provider(Some("Bearer s3cret")).await;
        assert_eq!(
            get_json(&format!("{base}/search?query=Berserk"), None)
                .await
                .0,
            401
        );
        assert_eq!(
            get_json(&format!("{base}/book/{BERSERK}"), Some("Bearer wrong"))
                .await
                .0,
            401
        );
        assert_eq!(
            get_json(
                &format!("{base}/search?query=Berserk"),
                Some("Bearer s3cret")
            )
            .await
            .0,
            200
        );
        assert_eq!(
            get_json(&format!("{base}/provider/info"), None).await.0,
            200
        );
    }

    #[tokio::test]
    async fn gate_turns_a_long_queue_into_a_429() {
        let gate = crate::mangadex::Gate::new(1, Duration::from_secs(10));
        drop(gate.acquire().await.unwrap());
        gate.hold(Duration::from_secs(20));
        assert!(matches!(
            gate.acquire().await,
            Err(UpstreamError::RateLimited { .. })
        ));
    }
}
