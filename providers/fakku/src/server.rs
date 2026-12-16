use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;

use crate::fakku::{Client, SearchPage, UpstreamError};
use crate::mapping::{
    author_matches, map_card, parse_search, parse_work, query_volume, title_series, BookMetadata,
    SLUG,
};
use crate::{Config, VERSION};

const DEFAULT_LIMIT: usize = 10;
/// One search page holds 24 works; more would cost a second page.
const MAX_LIMIT: usize = 24;
const MAX_ID_LENGTH: usize = 200;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
    fakku: Arc<Client>,
}

pub fn routes(cfg: Arc<Config>, fakku: Arc<Client>) -> Router {
    Router::new()
        .route("/provider/info", get(info))
        .route("/search", get(search))
        .route("/book/{id}", get(lookup))
        .layer(middleware::from_fn(log_requests))
        .with_state(AppState { cfg, fakku })
}

async fn info(State(state): State<AppState>) -> Response {
    Json(json!({
        "name": "FAKKU",
        "version": VERSION,
        "avatarUrl": "https://www.fakku.net/static/apple-touch-icon.png",
        "specVersion": "1",
        "authenticationRequired": state.cfg.auth_token.is_some(),
        // Proposed extensions.
        "key": "fakku",
        "mediaTypes": ["comic"],
        "lookup": true,
        "supportedFields": [
            "title", "description", "cover", "authors", "publisher", "publishedYear", "language",
            "pageCount", "seriesName", "seriesIndex", "genres", "communityRating"
        ],
        // `author` puts that artist's works first; FAKKU's own search already matches artists.
        "searchParams": ["author", "limit"],
        "idMaxLength": MAX_ID_LENGTH,
        "bookUrlTemplate": "https://www.fakku.net/hentai/{id}",
        "coverShape": "portrait",
        // FAKKU's `theme-color`.
        "color": "#ab2328",
        "rateLimit": { "maxConcurrency": 1, "minIntervalMs": state.cfg.interval.as_millis() as u64 },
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
    let phrase = param("query");
    if phrase.is_empty() {
        // FAKKU shows no ISBNs, so an ISBN alone gets an honest empty answer.
        if !param("isbn").is_empty() {
            return Json(json!({ "matches": [] })).into_response();
        }
        return error(StatusCode::BAD_REQUEST, "query is required");
    }
    if param("mediaType") == "audiobook" {
        return Json(json!({ "matches": [] })).into_response();
    }
    let limit = param("limit")
        .parse::<usize>()
        .map_or(DEFAULT_LIMIT, |n| n.clamp(1, MAX_LIMIT));

    let page = match tokio::time::timeout(REQUEST_TIMEOUT, state.fakku.search(phrase)).await {
        Ok(Ok(page)) => page,
        Ok(Err(err)) => return upstream_error("search", err),
        Err(_) => return upstream_error("search", UpstreamError::Failed("timed out".into())),
    };
    let SearchPage::Results(html) = page else {
        return Json(json!({ "matches": [] })).into_response();
    };
    let mut cards = parse_search(&html);

    // The asked-for volume first, then the asked-for artist's works, otherwise FAKKU's order.
    let volume = query_volume(phrase);
    let author = param("author");
    cards.sort_by_key(|card| {
        let volume_matches = volume.as_deref().is_some_and(|wanted| {
            title_series(&card.title).is_some_and(|entry| entry.sequence == wanted)
        });
        (!volume_matches, !author_matches(&card.artists, author))
    });
    let matches: Vec<BookMetadata> = cards.iter().take(limit).map(map_card).collect();
    Json(json!({ "matches": matches })).into_response()
}

async fn lookup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Response {
    if let Some(denied) = deny_unauthorized(&state, &headers) {
        return denied;
    }
    if !SLUG.is_match(&slug) {
        return error(StatusCode::NOT_FOUND, "Not found");
    }
    let result = tokio::time::timeout(REQUEST_TIMEOUT, state.fakku.work(&slug))
        .await
        .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));
    match result {
        Ok(html) => match parse_work(&html, &slug) {
            Some(book) => Json(book).into_response(),
            None => upstream_error(
                "lookup",
                UpstreamError::Failed("work page has no title".into()),
            ),
        },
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
            eprintln!("[provider.{op}] [fail] error={message:?} - fakku request failed");
            error(StatusCode::BAD_GATEWAY, "fakku unavailable")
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

async fn log_requests(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    // The path only: a query carries the title someone searched for.
    let path = request.uri().path().to_string();
    let started = Instant::now();
    let response = next.run(request).await;
    eprintln!(
        "[request] [end] method={method} path={path} status={} durationMs={} - request served",
        response.status().as_u16(),
        started.elapsed().as_millis()
    );
    response
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU16, Ordering};

    use super::*;

    /// Answers like www.fakku.net from the captured pages. A status other than 0 is answered
    /// instead of the page: 429 with `Retry-After`, 500, or 403 with a Cloudflare challenge.
    async fn fake_fakku(status: Arc<AtomicU16>) -> String {
        let app = Router::new()
            .route(
                "/search/{phrase}",
                get({
                    let status = status.clone();
                    move |Path(phrase): Path<String>| async move {
                        if phrase.to_lowercase().starts_with("marry me") {
                            page(&status, include_str!("../testdata/search-marry-me.html"))
                        } else {
                            (
                                StatusCode::NOT_FOUND,
                                include_str!("../testdata/search-no-results.html"),
                            )
                                .into_response()
                        }
                    }
                }),
            )
            .route(
                "/hentai/{slug}",
                get(move |Path(slug): Path<String>| async move {
                    match slug.as_str() {
                        "hot-ready-delivery-english" => page(
                            &status,
                            include_str!("../testdata/hot-ready-delivery-english.html"),
                        ),
                        "horny-mama-english_1785361525" => page(
                            &status,
                            include_str!("../testdata/horny-mama-english_1785361525.html"),
                        ),
                        _ => (StatusCode::NOT_FOUND, "<h1>404</h1>").into_response(),
                    }
                }),
            );
        serve(app).await
    }

    fn page(status: &AtomicU16, body: &'static str) -> Response {
        match status.load(Ordering::SeqCst) {
            0 => (StatusCode::OK, body).into_response(),
            403 => (
                StatusCode::FORBIDDEN,
                [("cf-mitigated", "challenge")],
                "<title>Just a moment...</title>",
            )
                .into_response(),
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

    async fn provider(auth_token: Option<&str>) -> (String, Arc<AtomicU16>) {
        let status = Arc::new(AtomicU16::new(0));
        let upstream = fake_fakku(status.clone()).await;
        let cfg = Config {
            auth_token: auth_token.map(str::to_string),
            interval: Duration::from_millis(1000),
        };
        let client = Client::new(&upstream, "test", 1, Duration::ZERO);
        (serve(routes(Arc::new(cfg), Arc::new(client))).await, status)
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
            (Some("fakku"), Some(true), Some(false))
        );
        assert_eq!(body["mediaTypes"], json!(["comic"]));
        assert_eq!(body["rateLimit"]["minIntervalMs"], 1000);
        assert_eq!(body["bookUrlTemplate"], "https://www.fakku.net/hentai/{id}");
        assert_eq!(body["color"], "#ab2328");
    }

    #[tokio::test]
    async fn search_maps_cards_and_puts_the_asked_volume_first() {
        let (base, _) = provider(None).await;
        let (code, body, _) = get_json(&format!("{base}/search?query=marry+me"), None).await;
        assert_eq!(code, 200);
        let matches = body["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 8);
        assert_eq!(
            matches[0]["providerId"],
            "marry-me-ill-fuck-you-until-youre-pregnant-vol8-english"
        );
        assert_eq!(matches[0]["authors"], json!(["Hiroyoshi Kira"]));
        assert_eq!(matches[0]["genres"], json!(["Adult"]));

        let (_, body, _) = get_json(
            &format!("{base}/search?query=marry+me+vol.+3&limit=2"),
            None,
        )
        .await;
        let matches = body["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 2);
        assert_eq!(
            matches[0]["providerId"],
            "marry-me-ill-fuck-you-until-youre-pregnant-vol3-english"
        );
        assert_eq!(matches[0]["series"][0]["sequence"], "3");
    }

    #[tokio::test]
    async fn search_answers_empty_and_refuses_no_query() {
        let (base, _) = provider(None).await;
        for uri in [
            "/search?query=zzqxjwvbnonexistent",
            "/search?query=marry+me&mediaType=audiobook",
            "/search?isbn=9781634420000",
        ] {
            let (code, body, _) = get_json(&format!("{base}{uri}"), None).await;
            assert_eq!(
                (code, body),
                (200, json!({ "matches": [] })),
                "search {uri}"
            );
        }
        let (code, _, _) = get_json(&format!("{base}/search"), None).await;
        assert_eq!(code, 400);
    }

    #[tokio::test]
    async fn lookup_answers_the_work_and_404s() {
        let (base, _) = provider(None).await;
        let (code, body, _) =
            get_json(&format!("{base}/book/hot-ready-delivery-english"), None).await;
        assert_eq!(code, 200);
        assert_eq!(
            (
                body["providerId"].as_str(),
                body["title"].as_str(),
                body["publishedYear"].as_str(),
                body["pages"].as_u64()
            ),
            (
                Some("hot-ready-delivery-english"),
                Some("Hot & Ready Delivery"),
                Some("2026"),
                Some(225)
            )
        );
        let (code, body, _) =
            get_json(&format!("{base}/book/horny-mama-english_1785361525"), None).await;
        assert_eq!(code, 200);
        assert_eq!(body["series"][0]["series"], "Hot & Ready Delivery");

        for id in ["conformance-unknown-id", "..", "-x", &"a".repeat(201)] {
            let (code, _, _) = get_json(&format!("{base}/book/{id}"), None).await;
            assert_eq!(code, 404, "lookup {id}");
        }
    }

    #[tokio::test]
    async fn upstream_throttle_challenge_and_failure() {
        let (base, status) = provider(None).await;
        status.store(429, Ordering::SeqCst);
        let (code, _, headers) = get_json(&format!("{base}/search?query=marry+me"), None).await;
        assert_eq!(
            (
                code,
                headers.get("retry-after").and_then(|v| v.to_str().ok())
            ),
            (429, Some("42"))
        );

        // A fresh provider: the first one now waits out FAKKU's 42 seconds.
        let (base, status) = provider(None).await;
        status.store(500, Ordering::SeqCst);
        let (code, _, _) = get_json(&format!("{base}/book/hot-ready-delivery-english"), None).await;
        assert_eq!(code, 502);
        status.store(403, Ordering::SeqCst);
        let (code, _, _) = get_json(&format!("{base}/search?query=marry+me"), None).await;
        assert_eq!(code, 502);
    }

    #[tokio::test]
    async fn auth_token() {
        let (base, _) = provider(Some("Bearer s3cret")).await;
        assert_eq!(
            get_json(&format!("{base}/search?query=marry+me"), None)
                .await
                .0,
            401
        );
        assert_eq!(
            get_json(
                &format!("{base}/search?query=marry+me"),
                Some("Bearer s3cret")
            )
            .await
            .0,
            200
        );
        assert_eq!(
            get_json(&format!("{base}/book/hot-ready-delivery-english"), None)
                .await
                .0,
            401
        );
        assert_eq!(
            get_json(&format!("{base}/provider/info"), None).await.0,
            200
        );
    }
}
