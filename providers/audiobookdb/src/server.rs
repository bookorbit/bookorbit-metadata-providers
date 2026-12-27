use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, Query as QueryParams, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use subtle::ConstantTimeEq;

use crate::logging::Logger;
use crate::mapping;
use crate::source::{AudioBookDb, Query, SourceError};
use crate::VERSION;

pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(9);

#[derive(Debug, Clone)]
pub struct Config {
    pub auth_token: Option<String>,
    pub request_timeout: Duration,
}

struct AppState {
    source: Arc<AudioBookDb>,
    config: Config,
    logger: Logger,
}

pub fn routes(source: Arc<AudioBookDb>, config: Config, logger: Logger) -> Router {
    Router::new()
        .route("/provider/info", get(handle_info))
        .route("/search", get(handle_search))
        .route("/book/{id}", get(handle_lookup))
        .with_state(Arc::new(AppState {
            source,
            config,
            logger,
        }))
}

fn info_json(config: &Config) -> Value {
    json!({
        "name": "AudiobookDB",
        "key": "audiobookdb",
        "version": VERSION,
        "avatarUrl": "https://audiobookdb.org/apple-touch-icon.png",
        "authenticationRequired": config.auth_token.is_some(),
        "mediaTypes": ["audiobook"],
        "lookup": true,
        "searchParams": ["isbn", "limit", "asin"],
        "supportedFields": [
            "title",
            "subtitle",
            "description",
            "cover",
            "audioCover",
            "authors",
            "publisher",
            "isbn",
            "publishedYear",
            "language",
            "genres",
            "seriesName",
            "seriesIndex",
            "narrators",
            "duration",
            "abridged"
        ],
        "bookUrlTemplate": "https://audiobookdb.org/releases/{id}",
        "idMaxLength": 12,
        "coverShape": "square",
        "color": "#f287e7",
        "rateLimit": { "maxConcurrency": 1, "minIntervalMs": crate::source::MIN_CALL_INTERVAL.as_millis() as u64 }
    })
}

async fn handle_info(State(app): State<Arc<AppState>>) -> Response {
    let started = Instant::now();
    let response = Json(info_json(&app.config)).into_response();
    log_http(&app.logger, "/provider/info", started, &response);
    response
}

async fn handle_search(
    State(app): State<Arc<AppState>>,
    headers: HeaderMap,
    QueryParams(params): QueryParams<HashMap<String, String>>,
) -> Response {
    let started = Instant::now();
    let response = search_inner(&app, &headers, &params).await;
    log_http(&app.logger, "/search", started, &response);
    response
}

async fn search_inner(
    app: &AppState,
    headers: &HeaderMap,
    params: &HashMap<String, String>,
) -> Response {
    if let Some(denied) = deny_unauthorized(app.config.auth_token.as_deref(), headers) {
        return denied;
    }
    let param = |key: &str| {
        params
            .get(key)
            .map(|value| value.trim().to_string())
            .unwrap_or_default()
    };
    let query = Query {
        title: param("query"),
        author: param("author"),
        isbn: param("isbn"),
        asin: param("asin"),
        limit: param("limit")
            .parse::<usize>()
            .map_or(5, |limit| limit.clamp(1, 50)),
    };
    if query.title.is_empty() && query.isbn.is_empty() && query.asin.is_empty() {
        return error(StatusCode::BAD_REQUEST, "query, isbn or asin is required");
    }
    let deadline = tokio::time::Instant::now() + app.config.request_timeout;
    match app.source.search(&query, deadline).await {
        Ok(answer) => Json(answer).into_response(),
        Err(source_error) => source_error_response(&app.logger, "search", source_error),
    }
}

async fn handle_lookup(
    State(app): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let started = Instant::now();
    let response = lookup_inner(&app, &headers, &id).await;
    log_http(&app.logger, "/book/{id}", started, &response);
    response
}

async fn lookup_inner(app: &AppState, headers: &HeaderMap, id: &str) -> Response {
    if let Some(denied) = deny_unauthorized(app.config.auth_token.as_deref(), headers) {
        return denied;
    }
    if !mapping::is_valid_id(id) {
        return error(StatusCode::NOT_FOUND, "Not found");
    }
    let deadline = tokio::time::Instant::now() + app.config.request_timeout;
    match app.source.lookup(id, deadline).await {
        Ok(Some(book)) => Json(book).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "Not found"),
        Err(source_error) => source_error_response(&app.logger, "lookup", source_error),
    }
}

fn source_error_response(logger: &Logger, operation: &str, source_error: SourceError) -> Response {
    match source_error {
        SourceError::RateLimited {
            retry_after_seconds,
        } => {
            logger.line(&format!(
                "[provider] [{operation}] [throttled] retry_after_seconds={retry_after_seconds:?} - audiobookdb rate limited"
            ));
            let mut response = error(StatusCode::TOO_MANY_REQUESTS, "rate limited");
            if let Some(seconds) = retry_after_seconds {
                if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
                    response.headers_mut().insert(header::RETRY_AFTER, value);
                }
            }
            response
        }
        SourceError::NotFound => {
            logger.line(&format!(
                "[provider] [{operation}] [fail] error=\"record not found\" - audiobookdb request failed"
            ));
            error(StatusCode::NOT_FOUND, "Not found")
        }
        SourceError::Unauthorized { status } => {
            logger.line(&format!(
                "[provider] [{operation}] [fail] configured AudiobookDB API key rejected (status={status}) - audiobookdb request failed"
            ));
            error(StatusCode::BAD_GATEWAY, "audiobookdb unavailable")
        }
        SourceError::Failed(message) => {
            logger.line(&format!(
                "[provider] [{operation}] [fail] error={message:?} - audiobookdb request failed"
            ));
            error(StatusCode::BAD_GATEWAY, "audiobookdb unavailable")
        }
    }
}

fn log_http(logger: &Logger, path: &str, started: Instant, response: &Response) {
    logger.line(&format!(
        "[provider] [http] method=GET path={path} status={} duration_ms={}",
        response.status().as_u16(),
        started.elapsed().as_millis()
    ));
}

fn deny_unauthorized(token: Option<&str>, headers: &HeaderMap) -> Option<Response> {
    let token = token?;
    let given = headers
        .get(header::AUTHORIZATION)
        .map(HeaderValue::as_bytes)
        .unwrap_or_default();
    let matches = bool::from(given.ct_eq(token.as_bytes()));
    (!matches).then(|| error(StatusCode::UNAUTHORIZED, "Unauthorized"))
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}
