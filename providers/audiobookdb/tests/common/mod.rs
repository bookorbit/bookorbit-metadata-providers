#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{to_bytes, Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, Uri};
use axum::response::Response;
use axum::routing::{get as axum_get, post};
use axum::Router;
use serde_json::Value;
use tower::ServiceExt;

use audiobookdb_provider::logging::Logger;
use audiobookdb_provider::server::{self, Config};
use audiobookdb_provider::source::AudioBookDb;

#[derive(Clone, Debug)]
pub struct MockResponse {
    pub status: u16,
    pub body: String,
    pub headers: Vec<(String, String)>,
    pub delay: Duration,
}

impl MockResponse {
    pub fn json(value: Value) -> Self {
        Self::raw(200, value.to_string())
    }

    pub fn raw(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
            headers: Vec::new(),
            delay: Duration::ZERO,
        }
    }

    pub fn status(status: u16) -> Self {
        Self::raw(status, "")
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

#[derive(Clone, Debug)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub raw_query: String,
    pub headers: HashMap<String, String>,
    pub body: Option<Value>,
}

impl RecordedRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub fn query(&self) -> HashMap<String, String> {
        let url = reqwest::Url::parse(&format!(
            "http://mock{}{}",
            self.path,
            if self.raw_query.is_empty() {
                String::new()
            } else {
                format!("?{}", self.raw_query)
            }
        ))
        .expect("valid mock URL");
        url.query_pairs().into_owned().collect()
    }
}

#[derive(Default)]
pub struct MockState {
    pub quota: Option<MockResponse>,
    pub search: Option<MockResponse>,
    pub books: HashMap<String, MockResponse>,
    pub releases: HashMap<String, MockResponse>,
    pub audible_external: HashMap<String, MockResponse>,
    /// Keyed by the `cursor` query value; the first page uses `""`.
    pub release_list: HashMap<String, MockResponse>,
    pub requests: Vec<RecordedRequest>,
    pub active: usize,
    pub max_active: usize,
}

fn default_quota() -> MockResponse {
    MockResponse::json(serde_json::json!({
        "scope": "api_key",
        "grantedScopes": ["catalog:read", "catalog:search"]
    }))
}

struct ActiveGuard(Arc<Mutex<MockState>>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.lock() {
            state.active = state.active.saturating_sub(1);
        }
    }
}

fn record(
    state: &Arc<Mutex<MockState>>,
    method: &str,
    path: &str,
    raw_query: &str,
    headers: &HeaderMap,
    body: Option<Value>,
) -> ActiveGuard {
    let handle = state.clone();
    {
        let mut state = state.lock().expect("mock state lock");
        state.active += 1;
        state.max_active = state.max_active.max(state.active);
        let mut header_map = HashMap::new();
        for (name, value) in headers {
            if let Ok(text) = value.to_str() {
                header_map.insert(name.as_str().to_ascii_lowercase(), text.to_string());
            }
        }
        state.requests.push(RecordedRequest {
            method: method.to_string(),
            path: path.to_string(),
            raw_query: raw_query.to_string(),
            headers: header_map,
            body,
        });
    }
    ActiveGuard(handle)
}

fn build_response(config: MockResponse) -> Response {
    let mut builder = Response::builder()
        .status(StatusCode::from_u16(config.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR));
    let mut has_content_type = false;
    for (name, value) in &config.headers {
        if name.eq_ignore_ascii_case("content-type") {
            has_content_type = true;
        }
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            builder = builder.header(name, value);
        }
    }
    if !has_content_type && !config.body.is_empty() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    builder
        .body(Body::from(config.body))
        .expect("valid mock response")
}

async fn quota_handler(
    State(state): State<Arc<Mutex<MockState>>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let _active = record(
        &state,
        "GET",
        uri.path(),
        uri.query().unwrap_or(""),
        &headers,
        None,
    );
    let response = state
        .lock()
        .expect("mock state lock")
        .quota
        .clone()
        .unwrap_or_else(default_quota);
    if !response.delay.is_zero() {
        tokio::time::sleep(response.delay).await;
    }
    build_response(response)
}

async fn search_handler(
    State(state): State<Arc<Mutex<MockState>>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    let parsed = serde_json::from_slice::<Value>(&body).ok();
    let _active = record(
        &state,
        "POST",
        uri.path(),
        uri.query().unwrap_or(""),
        &headers,
        parsed,
    );
    let response = state
        .lock()
        .expect("mock state lock")
        .search
        .clone()
        .unwrap_or_else(|| MockResponse::json(serde_json::json!([])));
    if !response.delay.is_zero() {
        tokio::time::sleep(response.delay).await;
    }
    build_response(response)
}

async fn book_handler(
    State(state): State<Arc<Mutex<MockState>>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let _active = record(
        &state,
        "GET",
        uri.path(),
        uri.query().unwrap_or(""),
        &headers,
        None,
    );
    let response = state
        .lock()
        .expect("mock state lock")
        .books
        .get(&id)
        .cloned()
        .unwrap_or_else(|| MockResponse::raw(404, r#"{"error":"not found"}"#));
    if !response.delay.is_zero() {
        tokio::time::sleep(response.delay).await;
    }
    build_response(response)
}

async fn release_list_handler(
    State(state): State<Arc<Mutex<MockState>>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let _active = record(
        &state,
        "GET",
        uri.path(),
        uri.query().unwrap_or(""),
        &headers,
        None,
    );
    let url = reqwest::Url::parse(&format!(
        "http://mock{}{}",
        uri.path(),
        uri.query()
            .map(|query| format!("?{query}"))
            .unwrap_or_default()
    ))
    .expect("valid mock URL");
    let query: HashMap<String, String> = url.query_pairs().into_owned().collect();
    let cursor = query.get("cursor").cloned().unwrap_or_default();
    let response = state
        .lock()
        .expect("mock state lock")
        .release_list
        .get(&cursor)
        .cloned()
        .unwrap_or_else(|| MockResponse::json(serde_json::json!([])));
    if !response.delay.is_zero() {
        tokio::time::sleep(response.delay).await;
    }
    build_response(response)
}

async fn release_handler(
    State(state): State<Arc<Mutex<MockState>>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let _active = record(
        &state,
        "GET",
        uri.path(),
        uri.query().unwrap_or(""),
        &headers,
        None,
    );
    let response = state
        .lock()
        .expect("mock state lock")
        .releases
        .get(&id)
        .cloned()
        .unwrap_or_else(|| MockResponse::raw(404, r#"{"error":"not found"}"#));
    if !response.delay.is_zero() {
        tokio::time::sleep(response.delay).await;
    }
    build_response(response)
}

async fn audible_external_handler(
    State(state): State<Arc<Mutex<MockState>>>,
    Path(asin): Path<String>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let _active = record(
        &state,
        "GET",
        uri.path(),
        uri.query().unwrap_or(""),
        &headers,
        None,
    );
    let response = state
        .lock()
        .expect("mock state lock")
        .audible_external
        .get(&asin)
        .cloned()
        .unwrap_or_else(|| MockResponse::raw(404, r#"{"error":"not found"}"#));
    if !response.delay.is_zero() {
        tokio::time::sleep(response.delay).await;
    }
    build_response(response)
}

#[derive(Clone)]
pub struct MockServer {
    pub base_url: String,
    pub state: Arc<Mutex<MockState>>,
}

impl MockServer {
    pub async fn start() -> Self {
        let state = Arc::new(Mutex::new(MockState::default()));
        let app = Router::new()
            .route("/api/auth/quota", axum_get(quota_handler))
            .route("/api/search", post(search_handler))
            .route("/api/books/{id}", axum_get(book_handler))
            .route("/api/releases", axum_get(release_list_handler))
            .route("/api/releases/{id}", axum_get(release_handler))
            .route(
                "/api/audiobooks/external/audible/{asin}",
                axum_get(audible_external_handler),
            )
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock server");
        let address = listener.local_addr().expect("mock address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base_url: format!("http://{address}/api"),
            state,
        }
    }

    pub fn state(&self) -> std::sync::MutexGuard<'_, MockState> {
        self.state.lock().expect("mock state lock")
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state().requests.clone()
    }

    pub fn calls(&self, method: &str, path: &str) -> usize {
        self.state()
            .requests
            .iter()
            .filter(|request| request.method == method && request.path == path)
            .count()
    }

    pub fn book_calls(&self, id: &str) -> usize {
        self.calls("GET", &format!("/api/books/{id}"))
    }

    pub fn release_calls(&self, id: &str) -> usize {
        self.calls("GET", &format!("/api/releases/{id}"))
    }

    pub fn audible_calls(&self, asin: &str) -> usize {
        self.calls("GET", &format!("/api/audiobooks/external/audible/{asin}"))
    }
}

pub fn capture_logger() -> (Logger, Arc<Mutex<Vec<String>>>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let logger = Logger::new(move |line| {
        sink.lock().expect("log lock").push(line.to_string());
    });
    (logger, lines)
}

pub fn provider_app(
    base_url: &str,
    api_key: &str,
    min_interval: Duration,
    request_timeout: Duration,
    auth_token: Option<String>,
    logger: Logger,
) -> Router {
    let source = Arc::new(AudioBookDb::new(
        base_url,
        api_key,
        min_interval,
        Duration::from_secs(5),
        logger.clone(),
    ));
    server::routes(
        source,
        Config {
            auth_token,
            request_timeout,
        },
        logger,
    )
}

pub fn fast_app(base_url: &str, logger: Logger) -> Router {
    provider_app(
        base_url,
        "test-api-key",
        Duration::from_millis(1),
        Duration::from_secs(2),
        None,
        logger,
    )
}

pub struct TestResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}

impl TestResponse {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).expect("JSON response")
    }
}

pub async fn request(app: &Router, method: Method, uri: &str, auth: Option<&str>) -> TestResponse {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(auth) = auth {
        builder = builder.header(header::AUTHORIZATION, auth);
    }
    let request = builder.body(Body::empty()).expect("request");
    let response = app.clone().oneshot(request).await.expect("router response");
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("response body");
    TestResponse {
        status,
        headers,
        body: String::from_utf8(body.to_vec()).expect("UTF-8 response"),
    }
}

pub async fn get(app: &Router, uri: &str, auth: Option<&str>) -> TestResponse {
    request(app, Method::GET, uri, auth).await
}

pub fn search_uri(params: &[(&str, &str)]) -> String {
    let mut url = reqwest::Url::parse("http://mock/search").expect("valid URL");
    {
        let mut pairs = url.query_pairs_mut();
        for (name, value) in params {
            pairs.append_pair(name, value);
        }
    }
    format!("{}?{}", url.path(), url.query().unwrap_or_default())
}

pub fn id(prefix: char, number: u32) -> String {
    format!("{prefix}{number:011}")
}

pub fn fixture_book() -> Value {
    serde_json::from_str(include_str!("../../testdata/book-andorra.json")).expect("book fixture")
}

pub fn fixture_release() -> Value {
    serde_json::from_str(include_str!("../../testdata/release-andorra.json"))
        .expect("release fixture")
}

pub fn fixture_search() -> Value {
    serde_json::from_str(include_str!("../../testdata/search-andorra.json"))
        .expect("search fixture")
}

pub fn book_response(value: Value) -> MockResponse {
    MockResponse::json(value)
}

pub fn release_response(value: Value) -> MockResponse {
    MockResponse::json(value)
}
