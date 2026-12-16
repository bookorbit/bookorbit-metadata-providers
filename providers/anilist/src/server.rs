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

use crate::anilist::{Client, Media, UpstreamError};
use crate::mapping::{
    author_matches, map_media, media_type, names_exactly, shares_a_word, split_volume, BookMetadata,
};
use crate::{Config, VERSION};

const DEFAULT_LIMIT: usize = 5;
const MAX_LIMIT: usize = 20;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// An AniList id, then `v` and a volume for one volume of it: `30002`, `30002v3`, `30002v10.5`.
const MAX_ID_LENGTH: usize = 20;
static BOOK_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([0-9]{1,9})(?:v([0-9]{1,4}(?:\.[0-9]{1,2})?))?$").expect("valid id pattern")
});

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
    anilist: Arc<Client>,
}

pub fn routes(cfg: Arc<Config>, anilist: Arc<Client>) -> Router {
    Router::new()
        .route("/provider/info", get(info))
        .route("/search", get(search))
        .route("/book/{id}", get(lookup))
        .with_state(AppState { cfg, anilist })
}

async fn info(State(state): State<AppState>) -> Response {
    Json(json!({
        "name": "AniList",
        "version": VERSION,
        "avatarUrl": "https://anilist.co/img/icons/android-chrome-512x512.png",
        "specVersion": "1",
        "authenticationRequired": state.cfg.auth_token.is_some(),
        // Proposed extensions.
        "key": "anilist",
        "mediaTypes": ["book", "comic"],
        "lookup": true,
        "supportedFields": [
            "title", "description", "cover", "authors", "publishedYear", "seriesName",
            "seriesIndex", "genres", "communityRating"
        ],
        "searchParams": ["limit"],
        "idMaxLength": MAX_ID_LENGTH,
        // No `bookUrlTemplate`: a volume's id is not a page. Every record carries its work's page.
        "coverShape": "portrait",
        // The blue of AniList's logo.
        "color": "#02a9ff",
        "rateLimit": { "maxConcurrency": 1, "minIntervalMs": state.cfg.interval.as_millis() as u64 },
    }))
    .into_response()
}

/// `Some(false)` asks AniList for all-ages works only; `None` asks for everything.
fn adult_filter(cfg: &Config) -> Option<bool> {
    cfg.exclude_adult.then_some(false)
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
    let asked_type = q.get("mediaType").map(String::as_str).unwrap_or_default();
    if asked_type == "audiobook" {
        return Json(json!({ "matches": [] })).into_response();
    }
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(DEFAULT_LIMIT, |n| n.clamp(1, MAX_LIMIT));
    let (title, volume) = split_volume(query);

    let found = match tokio::time::timeout(
        REQUEST_TIMEOUT,
        state
            .anilist
            .search(&title, limit, adult_filter(&state.cfg)),
    )
    .await
    {
        Ok(Ok(found)) => found,
        Ok(Err(err)) => return upstream_error("search", err),
        Err(_) => return upstream_error("search", UpstreamError::Failed("timed out".into())),
    };

    let author = q.get("author").map(|v| v.trim()).unwrap_or_default();
    let mut kept: Vec<&Media> = found
        .iter()
        .filter(|m| !(state.cfg.exclude_adult && m.is_adult == Some(true)))
        .filter(|m| shares_a_word(m, &title))
        .collect();
    // The asked-for author's work first, then one named exactly as asked, then one of the asked-for
    // medium (the light novel or its manga of the same name), otherwise AniList's own order.
    kept.sort_by_key(|m| {
        (
            !author_matches(m, author),
            !names_exactly(m, &title),
            !asked_type.is_empty() && media_type(m) != asked_type,
        )
    });
    let matches: Vec<BookMetadata> = kept
        .into_iter()
        .map(|m| map_media(m, &volume, state.cfg.tag_min_rank))
        .collect();
    Json(json!({ "matches": matches })).into_response()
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
    // AniList ids are 32-bit.
    let Some(id) = captures[1]
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0 && *id <= i64::from(i32::MAX))
    else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };
    let volume = captures.get(2).map_or("", |m| m.as_str()).to_string();

    let result = tokio::time::timeout(
        REQUEST_TIMEOUT,
        state.anilist.media(id, adult_filter(&state.cfg)),
    )
    .await
    .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));

    match result {
        Ok(found) if state.cfg.exclude_adult && found.is_adult == Some(true) => {
            error(StatusCode::NOT_FOUND, "Not found")
        }
        Ok(found) => Json(map_media(&found, &volume, state.cfg.tag_min_rank)).into_response(),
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
            eprintln!("[provider.{op}] [fail] error={message:?} - anilist request failed");
            error(StatusCode::BAD_GATEWAY, "anilist unavailable")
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

    use axum::routing::post;

    use super::*;

    /// What the fake AniList was last asked, and the status it answers with (0 for the fixtures).
    #[derive(Default)]
    struct Fake {
        status: AtomicU16,
        last_variables: Mutex<serde_json::Value>,
    }

    /// Answers like graphql.anilist.co from the captured fixtures.
    async fn fake_anilist(fake: Arc<Fake>) -> String {
        let app = Router::new().route(
            "/",
            post(move |Json(body): Json<serde_json::Value>| async move {
                let variables = body["variables"].clone();
                *fake.last_variables.lock().unwrap() = variables.clone();
                let status = fake.status.load(Ordering::SeqCst);
                if status != 0 {
                    return (
                        StatusCode::from_u16(status).unwrap(),
                        [(header::RETRY_AFTER, "42")],
                        r#"{"errors":[{"message":"Too Many Requests.","status":429}],"data":null}"#,
                    )
                        .into_response();
                }
                let query = body["query"].as_str().unwrap_or_default();
                if query.contains("Page(") {
                    let fixture = match variables["search"].as_str() {
                        Some("Berserk") => include_str!("../testdata/search-berserk.json"),
                        _ => include_str!("../testdata/search-empty.json"),
                    };
                    return (StatusCode::OK, fixture).into_response();
                }
                match variables["id"].as_i64() {
                    Some(30002) => (StatusCode::OK, include_str!("../testdata/media-30002.json"))
                        .into_response(),
                    Some(86283) => (StatusCode::OK, include_str!("../testdata/media-86283.json"))
                        .into_response(),
                    _ => (
                        StatusCode::NOT_FOUND,
                        include_str!("../testdata/not-found.json"),
                    )
                        .into_response(),
                }
            }),
        );
        serve(app).await
    }

    async fn serve(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    async fn provider(auth_token: Option<&str>, exclude_adult: bool) -> (String, Arc<Fake>) {
        let fake = Arc::new(Fake::default());
        let upstream = fake_anilist(fake.clone()).await;
        let cfg = Config {
            auth_token: auth_token.map(str::to_string),
            interval: Duration::from_secs(2),
            exclude_adult,
            tag_min_rank: 60,
        };
        let client = Client::new(&format!("{upstream}/"), "test", Duration::ZERO);
        (serve(routes(Arc::new(cfg), Arc::new(client))).await, fake)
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
        let (base, _) = provider(None, false).await;
        let (code, body, _) = get_json(&format!("{base}/provider/info"), None).await;
        assert_eq!(code, 200);
        assert_eq!(
            (
                body["key"].as_str(),
                body["lookup"].as_bool(),
                body["authenticationRequired"].as_bool()
            ),
            (Some("anilist"), Some(true), Some(false))
        );
        assert_eq!(body["rateLimit"]["minIntervalMs"], 2000);
        assert_eq!(body["color"], "#02a9ff");
    }

    #[tokio::test]
    async fn search_strips_the_volume_and_puts_it_on_the_series() {
        let (base, fake) = provider(None, false).await;
        let (code, body, _) = get_json(&format!("{base}/search?query=Berserk+Vol.+3"), None).await;
        assert_eq!(code, 200);
        let matches = body["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 5);
        assert_eq!(matches[0]["providerId"], "30002v3");
        assert_eq!(matches[0]["title"], "Berserk, Vol. 3");
        assert_eq!(matches[0]["series"][0]["sequence"], "3");
        // AniList was asked for the title alone, adult works included: no `isAdult` at all.
        let asked = fake.last_variables.lock().unwrap().clone();
        assert_eq!(
            (asked["search"].as_str(), asked.get("isAdult").is_none()),
            (Some("Berserk"), true)
        );
    }

    #[tokio::test]
    async fn search_puts_the_asked_for_author_and_medium_first() {
        let (base, _) = provider(None, false).await;
        let (_, body, _) = get_json(
            &format!("{base}/search?query=Berserk&author=Ichika+Isshiki&mediaType=book"),
            None,
        )
        .await;
        // The light novel before its manga of the same name.
        assert_eq!(body["matches"][0]["providerId"], "100687");
        assert_eq!(body["matches"][0]["mediaType"], "book");
        assert_eq!(body["matches"][1]["providerId"], "101625");
    }

    #[tokio::test]
    async fn search_answers_empty_and_refuses_no_query() {
        let (base, _) = provider(None, false).await;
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
        let (code, _, _) = get_json(&format!("{base}/search?isbn=9781593070205"), None).await;
        assert_eq!(code, 400);
    }

    #[tokio::test]
    async fn lookup_answers_a_volume_and_404() {
        let (base, _) = provider(None, false).await;
        let (code, body, _) = get_json(&format!("{base}/book/30002"), None).await;
        assert_eq!((code, body["providerId"].as_str()), (200, Some("30002")));
        let (code, body, _) = get_json(&format!("{base}/book/30002v3"), None).await;
        assert_eq!(
            (
                code,
                body["title"].as_str(),
                body["series"][0]["sequence"].as_str()
            ),
            (200, Some("Berserk, Vol. 3"), Some("3"))
        );
        for id in [
            "5",
            "abc",
            "..",
            &"9".repeat(10),
            "30002v",
            "30002v3v4",
            "0",
        ] {
            let (code, _, _) = get_json(&format!("{base}/book/{id}"), None).await;
            assert_eq!(code, 404, "lookup {id}");
        }
    }

    #[tokio::test]
    async fn adult_works_are_marked_and_can_be_left_out() {
        let (base, _) = provider(None, false).await;
        let (code, body, _) = get_json(&format!("{base}/book/86283"), None).await;
        assert_eq!(code, 200);
        let genres = body["genres"].as_array().unwrap();
        assert!(genres.iter().any(|g| g == "Adult"));

        let (base, fake) = provider(None, true).await;
        let (code, _, _) = get_json(&format!("{base}/book/86283"), None).await;
        assert_eq!(code, 404);
        get_json(&format!("{base}/search?query=Berserk"), None).await;
        assert_eq!(fake.last_variables.lock().unwrap()["isAdult"], false);
    }

    #[tokio::test]
    async fn upstream_throttle_and_failure() {
        let (base, fake) = provider(None, false).await;
        fake.status.store(429, Ordering::SeqCst);
        let (code, _, headers) = get_json(&format!("{base}/search?query=Berserk"), None).await;
        assert_eq!(
            (
                code,
                headers.get("retry-after").and_then(|v| v.to_str().ok())
            ),
            (429, Some("42"))
        );

        let (base, fake) = provider(None, false).await;
        fake.status.store(500, Ordering::SeqCst);
        let (code, _, _) = get_json(&format!("{base}/book/30002"), None).await;
        assert_eq!(code, 502);
        let (code, _, _) = get_json(&format!("{base}/search?query=Berserk"), None).await;
        assert_eq!(code, 502);
    }

    #[tokio::test]
    async fn auth_token() {
        let (base, _) = provider(Some("Bearer s3cret"), false).await;
        assert_eq!(
            get_json(&format!("{base}/search?query=Berserk"), None)
                .await
                .0,
            401
        );
        assert_eq!(
            get_json(&format!("{base}/book/30002"), Some("Bearer wrong"))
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
}
