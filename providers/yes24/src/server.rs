use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use serde_json::json;

use crate::author_normalizer::{author_names_match, normalize_author_query};
use crate::mapping::{is_valid_isbn10, is_valid_isbn13, normalize_isbn, BookMetadata, Yes24Item};
use crate::yes24::{Client, UpstreamError};
use crate::{Config, VERSION};

const DEFAULT_LIMIT: usize = 5;
const MAX_LIMIT: usize = 20;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(25);

const MAX_ID_LENGTH: usize = 20;

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
    yes24: Arc<Client>,
}

pub fn routes(cfg: Arc<Config>, yes24: Arc<Client>) -> Router {
    Router::new()
        .route("/provider/info", get(info))
        .route("/search", get(search))
        .route("/book/{id}", get(lookup))
        .with_state(AppState { cfg, yes24 })
}

async fn info(State(state): State<AppState>) -> Response {
    Json(json!({
        "name": "YES24",
        "version": VERSION,
        "avatarUrl": "https://www.yes24.com/favicon.ico",
        "specVersion": "1",
        "authenticationRequired": state.cfg.auth_token.is_some(),
        "key": "yes24",
        "mediaTypes": ["book", "comic"],
        "lookup": true,
        "supportedFields": ["title", "subtitle", "description", "cover", "authors", "publisher", "isbn", "publishedYear", "pageCount", "seriesName", "communityRating", "genres"],
        "searchParams": ["isbn", "language", "limit"],
        "idMaxLength": MAX_ID_LENGTH,
        "coverShape": "portrait",
        "color": "#0080ff",
        "rateLimit": { "maxConcurrency": state.cfg.max_inflight_requests, "minIntervalMs": if state.cfg.requests_per_second == 0 { 0 } else { (1000.0 / state.cfg.requests_per_second as f64).ceil() as u64 } }
    })).into_response()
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
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    if let Some(denied) = deny_unauthorized(&state, &headers) {
        return denied;
    }
    let param = |key: &str| q.get(key).map(|v| v.trim()).unwrap_or_default();
    let title_query = param("query").to_string();
    let isbn = param("isbn");
    let isbn_first = !isbn.is_empty();
    let mut query = if isbn_first {
        isbn.to_string()
    } else {
        title_query.clone()
    };
    let target = if isbn_first {
        "isbn".to_string()
    } else {
        param("target").to_string()
    };

    // Remove contributor role labels before sending a person search upstream.
    if target == "person" {
        query = normalize_author_query(&query);
    }

    if query.is_empty() {
        return error(StatusCode::BAD_REQUEST, "query is required");
    }
    if !target.is_empty() && !["title", "isbn", "publisher", "person"].contains(&target.as_str()) {
        return error(StatusCode::BAD_REQUEST, "invalid target");
    }
    let sort = match param("sort") {
        "" | "accuracy" => "DEFAULT",
        "latest" => "RECENT",
        _ => return error(StatusCode::BAD_REQUEST, "invalid sort"),
    };
    let page = q
        .get("page")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(1)
        .clamp(1, 10_000);
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(DEFAULT_LIMIT, |n| n.clamp(1, MAX_LIMIT));
    let category = match param("category") {
        "" => "BOOK",
        "ALL" | "BOOK" | "FOREIGN" | "EBOOK" | "MUSIC" | "DVD" => param("category"),
        _ => return error(StatusCode::BAD_REQUEST, "invalid category"),
    };

    // ISBN-13 uses the exact detail endpoint. ISBN-10 is searched as-is:
    // it must not be blindly rewritten as a 978 ISBN-13 (the pair may be 979).
    let normalized_isbn = normalize_isbn(isbn);
    let fetched: Result<Vec<Yes24Item>, UpstreamError> = if is_valid_isbn13(&normalized_isbn) {
        match tokio::time::timeout(
            REQUEST_TIMEOUT,
            state.yes24.detail_by_isbn13(&normalized_isbn),
        )
        .await
        .unwrap_or_else(|_| Err(UpstreamError::Failed("request timed out".into())))
        {
            Ok(Some(item)) if item.is_supported_media() => Ok(vec![item]),
            Ok(_) if !title_query.is_empty() => tokio::time::timeout(
                REQUEST_TIMEOUT,
                state
                    .yes24
                    .search(&title_query, category, sort, page, limit.max(20) as u32),
            )
            .await
            .unwrap_or_else(|_| Err(UpstreamError::Failed("request timed out".into()))),
            Ok(_) => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    } else if is_valid_isbn10(&normalized_isbn) {
        match tokio::time::timeout(
            REQUEST_TIMEOUT,
            state.yes24.search(
                &normalized_isbn,
                category,
                "DEFAULT",
                page,
                limit.max(20) as u32,
            ),
        )
        .await
        .unwrap_or_else(|_| Err(UpstreamError::Failed("request timed out".into())))
        {
            Ok(items) => {
                let exact: Vec<Yes24Item> = items
                    .into_iter()
                    .filter(Yes24Item::is_supported_media)
                    .filter(|item| normalize_isbn(&item.isbn10) == normalized_isbn)
                    .collect();
                if exact.is_empty() && !title_query.is_empty() {
                    tokio::time::timeout(
                        REQUEST_TIMEOUT,
                        state.yes24.search(
                            &title_query,
                            category,
                            sort,
                            page,
                            limit.max(20) as u32,
                        ),
                    )
                    .await
                    .unwrap_or_else(|_| Err(UpstreamError::Failed("request timed out".into())))
                } else {
                    Ok(exact)
                }
            }
            Err(error) => Err(error),
        }
    } else {
        let fallback_query = if isbn_first { &title_query } else { &query };
        if fallback_query.is_empty() {
            return error(StatusCode::BAD_REQUEST, "query is required");
        }
        let page_size =
            if !param("author").is_empty() || target == "person" || target == "publisher" {
                100
            } else {
                limit.max(20) as u32
            };
        tokio::time::timeout(
            REQUEST_TIMEOUT,
            state
                .yes24
                .search(fallback_query, category, sort, page, page_size),
        )
        .await
        .unwrap_or_else(|_| Err(UpstreamError::Failed("request timed out".into())))
    };

    match fetched {
        Ok(items) => {
            let author_filter = param("author").to_lowercase();
            let publisher_filter = if target == "publisher" {
                query.to_lowercase()
            } else {
                String::new()
            };
            let person_filter = if target == "person" {
                query.to_lowercase()
            } else {
                String::new()
            };
            let mut items: Vec<Yes24Item> = items
                .into_iter()
                .filter(Yes24Item::is_supported_media)
                .filter(|item| {
                    publisher_filter.is_empty()
                        || item.publisher.to_lowercase().contains(&publisher_filter)
                })
                .collect();
            if !author_filter.is_empty() || !person_filter.is_empty() {
                let author_query = if !author_filter.is_empty() {
                    author_filter.as_str()
                } else {
                    person_filter.as_str()
                };
                items.sort_by_key(|item| !author_names_match(&item.author, author_query));
            }
            let mut matches: Vec<BookMetadata> =
                items.into_iter().map(Yes24Item::into_metadata).collect();
            matches.truncate(limit);
            Json(SearchAnswer {
                matches,
                partial: false,
            })
            .into_response()
        }
        Err(UpstreamError::NotFound) => upstream_error(
            "search",
            UpstreamError::Failed("YES24 /itemList returned HTTP 404".into()),
        ),
        Err(err) => upstream_error("search", err),
    }
}

async fn lookup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Some(denied) = deny_unauthorized(&state, &headers) {
        return denied;
    }
    let raw_id = id;
    if raw_id.len() > MAX_ID_LENGTH
        || raw_id.is_empty()
        || !raw_id.bytes().all(|b| b.is_ascii_digit())
    {
        return error(StatusCode::NOT_FOUND, "Not found");
    }
    let Ok(item_id) = raw_id.parse::<u64>() else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };
    if item_id == 0 {
        return error(StatusCode::NOT_FOUND, "Not found");
    }
    let result = tokio::time::timeout(REQUEST_TIMEOUT, state.yes24.detail_by_item_id(item_id))
        .await
        .unwrap_or_else(|_| Err(UpstreamError::Failed("request timed out".into())));
    match result {
        Ok(Some(item)) if item.is_supported_media() => Json(item.into_metadata()).into_response(),
        Ok(Some(_)) => error(StatusCode::NOT_FOUND, "Unsupported media type"),
        Ok(None) | Err(UpstreamError::NotFound) => error(StatusCode::NOT_FOUND, "Book not found"),
        Err(err) => upstream_error("lookup", err),
    }
}

fn upstream_error(op: &str, err: UpstreamError) -> Response {
    match err {
        UpstreamError::RateLimited {
            retry_after_seconds,
        } => {
            let mut res = error(StatusCode::TOO_MANY_REQUESTS, "rate limited by YES24");
            res.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(retry_after_seconds));
            res
        }
        UpstreamError::Unauthorized => {
            error(StatusCode::BAD_GATEWAY, "YES24 API authentication failed")
        }
        UpstreamError::NotFound => error(StatusCode::NOT_FOUND, "Not found"),
        UpstreamError::Failed(message) => {
            eprintln!("[provider.{op}] [fail] upstream request failed: {message:?}");
            error(StatusCode::BAD_GATEWAY, "YES24 API unavailable")
        }
    }
}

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
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};

    const SEARCH_FIXTURE: &str = include_str!("../testdata/response-search.json");
    const DETAIL_FIXTURE: &str = include_str!("../testdata/response-detail-isbn13.json");
    const NOT_FOUND_FIXTURE: &str = include_str!("../testdata/response-detail-not-found.json");
    const AUDIOBOOK_ISBN13: &str = "9791189995225";
    const AUDIOBOOK_ISBN10: &str = "1189995220";

    fn audiobook_only_fixture() -> serde_json::Value {
        let mut body: serde_json::Value = serde_json::from_str(SEARCH_FIXTURE).unwrap();
        let mut audiobook = body["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["isbn13"] == AUDIOBOOK_ISBN13)
            .unwrap()
            .clone();
        audiobook["isbn10"] = json!(AUDIOBOOK_ISBN10);
        body["data"]["items"] = json!([audiobook]);
        body
    }

    async fn mock_yes24(status: Arc<AtomicU16>, calls: Arc<AtomicUsize>) -> String {
        let app = Router::new()
            .route(
                "/itemList",
                get({
                    let status = status.clone();
                    let calls = calls.clone();
                    move |Query(params): Query<HashMap<String, String>>| {
                        let status = status.clone();
                        let calls = calls.clone();
                        async move {
                            calls.fetch_add(1, Ordering::SeqCst);
                            let code = status.load(Ordering::SeqCst);
                            if code != 0 {
                                return (
                                    StatusCode::from_u16(code).unwrap(),
                                    Json(json!({"success":false,"message":"mock failure"})),
                                )
                                    .into_response();
                            }
                            let body = if params.get("query").map(String::as_str)
                                == Some(AUDIOBOOK_ISBN10)
                            {
                                audiobook_only_fixture()
                            } else {
                                serde_json::from_str(SEARCH_FIXTURE).unwrap()
                            };
                            Json(body).into_response()
                        }
                    }
                }),
            )
            .route(
                "/itemDetail",
                get({
                    let status = status.clone();
                    let calls = calls.clone();
                    move |Query(params): Query<HashMap<String, String>>| {
                        let status = status.clone();
                        let calls = calls.clone();
                        async move {
                            calls.fetch_add(1, Ordering::SeqCst);
                            let code = status.load(Ordering::SeqCst);
                            if code != 0 {
                                return (
                                    StatusCode::from_u16(code).unwrap(),
                                    Json(json!({"success":false,"message":"mock failure"})),
                                )
                                    .into_response();
                            }
                            let body = match params.get("query").map(String::as_str) {
                                Some(AUDIOBOOK_ISBN13) => audiobook_only_fixture(),
                                Some("999999" | "9780140328721") => {
                                    serde_json::from_str(NOT_FOUND_FIXTURE).unwrap()
                                }
                                _ => serde_json::from_str(DETAIL_FIXTURE).unwrap(),
                            };
                            Json(body).into_response()
                        }
                    }
                }),
            );
        serve(app).await
    }

    async fn serve(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    async fn get_json(url: &str) -> (StatusCode, serde_json::Value) {
        let response = reqwest::Client::new().get(url).send().await.unwrap();
        let status = response.status();
        let body = response.json().await.unwrap_or(serde_json::Value::Null);
        (status, body)
    }

    async fn test_provider(status: Arc<AtomicU16>, calls: Arc<AtomicUsize>) -> String {
        let upstream = mock_yes24(status, calls).await;
        let cfg = Arc::new(Config {
            auth_token: None,
            yes24_api_key: "test-key".into(),
            user_agent: "test-agent".into(),
            requests_per_second: 2,
            max_inflight_requests: 2,
        });
        let client = Arc::new(Client::with_base_url(
            "test-key",
            "test-agent",
            &upstream,
            0,
            2,
        ));
        serve(routes(cfg, client)).await
    }

    #[tokio::test]
    async fn search_uses_local_upstream_and_maps_response() {
        let calls = Arc::new(AtomicUsize::new(0));
        let base = test_provider(Arc::new(AtomicU16::new(0)), calls.clone()).await;
        let (status, body) = get_json(&format!("{base}/search?query=%EB%AF%B8%EC%9B%80")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!body["matches"].as_array().unwrap().is_empty());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "provider must call the local mock HTTP server"
        );
    }

    #[tokio::test]
    async fn isbn_detail_uses_local_upstream() {
        let calls = Arc::new(AtomicUsize::new(0));
        let base = test_provider(Arc::new(AtomicU16::new(0)), calls.clone()).await;
        let (status, body) = get_json(&format!(
            "{base}/search?query=%EB%AF%B8%EC%9B%80&isbn=9791168340770"
        ))
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(!body["matches"].as_array().unwrap().is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn unsupported_isbn_matches_fall_back_to_title_search() {
        let calls = Arc::new(AtomicUsize::new(0));
        let base = test_provider(Arc::new(AtomicU16::new(0)), calls.clone()).await;
        for isbn in [AUDIOBOOK_ISBN13, AUDIOBOOK_ISBN10] {
            let (status, body) = get_json(&format!(
                "{base}/search?query=%EB%AF%B8%EC%9B%80&isbn={isbn}"
            ))
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body["matches"][0]["providerId"], "116599423");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn placeholder_isbn_is_rejected_before_calling_upstream() {
        let calls = Arc::new(AtomicUsize::new(0));
        let base = test_provider(Arc::new(AtomicU16::new(0)), calls.clone()).await;
        let (status, _) = get_json(&format!("{base}/search?isbn=0000000000")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let (status, body) = get_json(&format!(
            "{base}/search?query=%EB%AF%B8%EC%9B%80&isbn=0000000000"
        ))
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["matches"][0]["providerId"], "116599423");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn null_detail_data_is_a_lookup_miss_and_allows_title_fallback() {
        let calls = Arc::new(AtomicUsize::new(0));
        let base = test_provider(Arc::new(AtomicU16::new(0)), calls.clone()).await;
        let (status, _) = get_json(&format!("{base}/book/999999")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, body) = get_json(&format!(
            "{base}/search?query=%EB%AF%B8%EC%9B%80&isbn=9780140328721"
        ))
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["matches"][0]["providerId"], "116599423");
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn lookup_fetches_detail_from_local_upstream() {
        let calls = Arc::new(AtomicUsize::new(0));
        let base = test_provider(Arc::new(AtomicU16::new(0)), calls.clone()).await;
        let (status, body) = get_json(&format!("{base}/book/116599423")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["providerId"], "116599423");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "lookup must call the local mock HTTP server"
        );
    }

    #[tokio::test]
    async fn upstream_error_is_mapped_to_bad_gateway() {
        for upstream_status in [404, 500] {
            let calls = Arc::new(AtomicUsize::new(0));
            let base =
                test_provider(Arc::new(AtomicU16::new(upstream_status)), calls.clone()).await;
            let (status, _) = get_json(&format!("{base}/search?query=test")).await;
            assert_eq!(status, StatusCode::BAD_GATEWAY);
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn provider_info_exposes_contract_and_rate_limit() {
        let calls = Arc::new(AtomicUsize::new(0));
        let base = test_provider(Arc::new(AtomicU16::new(0)), calls.clone()).await;
        let (status, body) = get_json(&format!("{base}/provider/info")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["key"], "yes24");
        assert!(body["supportedFields"]
            .as_array()
            .unwrap()
            .contains(&json!("cover")));
        assert!(!body["supportedFields"]
            .as_array()
            .unwrap()
            .contains(&json!("language")));
        assert_eq!(body["rateLimit"]["minIntervalMs"], 500);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}
