use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use serde_json::json;

use crate::mapping::{
    author_matches, is_adult, isbn13, map_hit, map_page, rank_hits, split_volume, valid_id,
    BookMetadata, Hit, MAX_ID_LENGTH,
};
use crate::yenpress::{Client, UpstreamError};
use crate::{Config, VERSION};

const DEFAULT_LIMIT: usize = 5;
/// Every record is one title page read, so a search stays small.
const MAX_LIMIT: usize = 10;
/// Title pages read past the limit, for hits that turn out gone, rated M or of another medium.
const SPARE_READS: usize = 3;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
    yen: Arc<Client>,
}

pub fn routes(cfg: Arc<Config>, yen: Arc<Client>) -> Router {
    Router::new()
        .route("/provider/info", get(info))
        .route("/search", get(search))
        .route("/book/{id}", get(lookup))
        .with_state(AppState { cfg, yen })
}

async fn info(State(state): State<AppState>) -> Response {
    let site = state.yen.site();
    Json(json!({
        "name": "Yen Press",
        "version": VERSION,
        "avatarUrl": format!("{site}/images/favicon.png"),
        "specVersion": "1",
        "authenticationRequired": state.cfg.auth_token.is_some(),
        // Proposed extensions.
        "key": "yenpress",
        "mediaTypes": ["book", "comic", "audiobook"],
        "lookup": true,
        "supportedFields": [
            "title", "subtitle", "description", "cover", "authors", "narrators", "publisher",
            "isbn", "publishedYear", "language", "pageCount", "seriesName", "seriesIndex", "genres"
        ],
        "searchParams": ["isbn", "limit"],
        "idMaxLength": MAX_ID_LENGTH,
        "bookUrlTemplate": format!("{site}/titles/{{id}}"),
        "coverShape": "portrait",
        // The green of Yen Press's leaf logo and its site's links.
        "color": "#6ebe44",
        // A search is one search request and a title page per record.
        "rateLimit": {
            "maxConcurrency": 1,
            "minIntervalMs": 2 * state.yen.gate().interval().as_millis() as u64,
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

struct Asked<'a> {
    query: &'a str,
    isbn: &'a str,
    author: &'a str,
    media: &'a str,
    limit: usize,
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
    let asked = Asked {
        query: param("query"),
        isbn: param("isbn"),
        author: param("author"),
        // An unknown medium is no filter.
        media: match param("mediaType") {
            media @ ("book" | "comic" | "audiobook") => media,
            _ => "",
        },
        limit: q
            .get("limit")
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map_or(DEFAULT_LIMIT, |n| n.clamp(1, MAX_LIMIT)),
    };
    if asked.query.is_empty() && asked.isbn.is_empty() {
        return error(StatusCode::BAD_REQUEST, "query is required");
    }

    let found = tokio::time::timeout(REQUEST_TIMEOUT, find(&state, &asked))
        .await
        .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));
    match found {
        Ok(answer) => Json(answer).into_response(),
        Err(err) => upstream_error("search", err),
    }
}

async fn find(state: &AppState, asked: &Asked<'_>) -> Result<SearchAnswer, UpstreamError> {
    let query_isbn = isbn13(asked.query);
    if let Some(isbn) = isbn13(asked.isbn).or_else(|| query_isbn.clone()) {
        let hits = state.yen.by_isbn(&isbn).await?;
        let answer = read_pages(state, asked, hits.iter().collect()).await?;
        // An ISBN Yen Press does not know may still be a title it does.
        if !answer.matches.is_empty() || asked.query.is_empty() || query_isbn.is_some() {
            return Ok(answer);
        }
    } else if asked.query.is_empty() {
        // Not an ISBN at all.
        return Ok(SearchAnswer {
            matches: Vec::new(),
            partial: false,
        });
    }

    let kinds = kinds_for(asked.media);
    let (title, volume) = split_volume(asked.query);
    // The engine reads "Vol. 3", not "v03"; without a number, the first volume is the one asked
    // for, and a one-shot still matches on its title.
    let number = if volume.is_empty() { "1" } else { &volume };
    let hits = state
        .yen
        .search(&format!("{title} Vol. {number}"), kinds)
        .await?;
    let mut ranked = rank_hits(&hits, asked.query, asked.media);
    let plain;
    if ranked.is_empty() && volume.is_empty() {
        plain = state.yen.search(&title, kinds).await?;
        ranked = rank_hits(&plain, asked.query, asked.media);
    }
    read_pages(state, asked, ranked).await
}

/// The site's search filters: ebooks are filed apart from their manga and novels, and audiobooks
/// only answer when asked for.
fn kinds_for(media: &str) -> &'static [&'static str] {
    match media {
        "audiobook" => &["books-audio"],
        "book" => &["books-light-novels", "books-digital"],
        "comic" => &["books-manga", "books-comics", "books-digital"],
        _ => &[
            "books-light-novels",
            "books-manga",
            "books-comics",
            "books-digital",
        ],
    }
}

/// Reads the title pages of the best hits. When Yen Press stops answering part way, the hits not
/// read yet are answered from the search alone and the answer is marked partial; when it fails
/// before anything was read, the failure is the answer. With `EXCLUDE_ADULT` a hit not read is left
/// out, since only its title page tells whether it is rated 18+.
async fn read_pages(
    state: &AppState,
    asked: &Asked<'_>,
    hits: Vec<&Hit>,
) -> Result<SearchAnswer, UpstreamError> {
    let site = state.yen.site();
    let mut matches = Vec::new();
    let mut failure: Option<UpstreamError> = None;
    for hit in hits.into_iter().take(asked.limit + SPARE_READS) {
        if matches.len() >= asked.limit {
            break;
        }
        let Some(id) = hit.id() else { continue };
        if failure.is_some() {
            if !state.cfg.exclude_adult {
                matches.extend(map_hit(hit, site));
            }
            continue;
        }
        match state.yen.page(id).await {
            Ok(page) => {
                if state.cfg.exclude_adult && is_adult(&page) {
                    continue;
                }
                let book = map_page(&page, id, site);
                if asked.media.is_empty() || book.media_type == asked.media {
                    matches.push(book);
                }
            }
            // The search engine still lists a page the site has taken down.
            Err(UpstreamError::NotFound) => {}
            Err(err) => {
                eprintln!(
                    "[provider.search] [partial] id={id:?} error={:?} - title page unavailable",
                    err.message()
                );
                if matches.is_empty() && matches!(err, UpstreamError::RateLimited { .. }) {
                    // Nothing read yet: the client is better off backing off and asking again.
                    return Err(err);
                }
                failure = Some(err);
                if !state.cfg.exclude_adult {
                    matches.extend(map_hit(hit, site));
                }
            }
        }
    }
    if !asked.author.is_empty() {
        matches.sort_by_key(|book| !author_matches(book, asked.author));
    }
    Ok(SearchAnswer {
        matches,
        partial: failure.is_some(),
    })
}

async fn lookup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Some(denied) = deny_unauthorized(&state, &headers) {
        return denied;
    }
    if !valid_id(&id) {
        return error(StatusCode::NOT_FOUND, "Not found");
    }
    let result = tokio::time::timeout(REQUEST_TIMEOUT, state.yen.page(&id))
        .await
        .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));
    match result {
        Ok(page) if state.cfg.exclude_adult && is_adult(&page) => {
            error(StatusCode::NOT_FOUND, "Not found")
        }
        Ok(page) => Json(map_page(&page, &id, state.yen.site())).into_response(),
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
            eprintln!("[provider.{op}] [fail] error={message:?} - yen press request failed");
            error(StatusCode::BAD_GATEWAY, "yen press unavailable")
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

    use axum::routing::post;

    use super::*;
    use crate::yenpress::{Gate, SearchEngine};

    const KEY: &str = "search-vhfh3tijxttuxhjjmzgajcd4";

    #[derive(Default)]
    struct Upstream {
        /// An error status every route answers with instead, when not zero.
        status: AtomicU16,
        /// The same, for title pages only.
        page_status: AtomicU16,
        searches: AtomicUsize,
        pages: AtomicUsize,
        search_pages: AtomicUsize,
    }

    fn testdata(name: &str) -> Option<String> {
        std::fs::read_to_string(format!("{}/testdata/{name}", env!("CARGO_MANIFEST_DIR"))).ok()
    }

    /// Answers like yenpress.com and its search engine, from the captured fixtures.
    async fn fake_yen(upstream: Arc<Upstream>) -> String {
        let app = Router::new()
            .route(
                "/api/as/v1/engines/yenpress/search.json",
                post({
                    let upstream = upstream.clone();
                    move |headers: HeaderMap, body: String| async move {
                        upstream.searches.fetch_add(1, Ordering::SeqCst);
                        if let Some(failed) = failing(&upstream.status) {
                            return failed;
                        }
                        if headers.get("authorization").and_then(|v| v.to_str().ok())
                            != Some(&format!("Bearer {KEY}"))
                        {
                            return (
                                StatusCode::UNAUTHORIZED,
                                r#"{"error":"Invalid credentials"}"#,
                            )
                                .into_response();
                        }
                        let body: serde_json::Value = serde_json::from_str(&body).unwrap();
                        let types = &body["filters"]["type"];
                        let name = match (
                            body["query"].as_str().unwrap(),
                            body["filters"]["isbn"].as_str(),
                        ) {
                            ("", Some("9780316318280")) => "search-isbn-9780316318280.json",
                            ("Spice and Wolf Vol. 3", _) => "search-spice-and-wolf-vol-3.json",
                            ("Spice and Wolf Vol. 1", _) if *types == json!(["books-audio"]) => {
                                "search-audio-spice-and-wolf-vol-1.json"
                            }
                            ("Spice and Wolf Vol. 1", _) => "search-spice-and-wolf-vol-1.json",
                            _ => "search-empty.json",
                        };
                        (StatusCode::OK, testdata(name).unwrap()).into_response()
                    }
                }),
            )
            .route(
                "/search",
                get({
                    let upstream = upstream.clone();
                    move || async move {
                        upstream.search_pages.fetch_add(1, Ordering::SeqCst);
                        (StatusCode::OK, testdata("search-page.html").unwrap()).into_response()
                    }
                }),
            )
            .route(
                "/titles/{id}",
                get(move |Path(id): Path<String>| async move {
                    upstream.pages.fetch_add(1, Ordering::SeqCst);
                    if let Some(failed) =
                        failing(&upstream.status).or_else(|| failing(&upstream.page_status))
                    {
                        return failed;
                    }
                    match testdata(&format!("title-{id}.html")) {
                        Some(html) => (StatusCode::OK, html).into_response(),
                        None => (StatusCode::NOT_FOUND, "<h1>Not found</h1>").into_response(),
                    }
                }),
            );
        serve(app).await
    }

    fn failing(status: &AtomicU16) -> Option<Response> {
        match status.load(Ordering::SeqCst) {
            0 => None,
            code => Some(
                (
                    StatusCode::from_u16(code).unwrap(),
                    [(header::RETRY_AFTER, "42")],
                    "",
                )
                    .into_response(),
            ),
        }
    }

    async fn serve(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    struct Setup {
        auth_token: Option<&'static str>,
        exclude_adult: bool,
        key: &'static str,
    }

    impl Default for Setup {
        fn default() -> Self {
            Self {
                auth_token: None,
                exclude_adult: false,
                key: KEY,
            }
        }
    }

    async fn provider(setup: Setup) -> (String, Arc<Upstream>) {
        let upstream = Arc::new(Upstream::default());
        let base = fake_yen(upstream.clone()).await;
        let cfg = Config {
            auth_token: setup.auth_token.map(str::to_string),
            exclude_adult: setup.exclude_adult,
        };
        let client = Client::new(
            &base,
            SearchEngine {
                api: base.clone(),
                engine: "yenpress".into(),
                key: setup.key.into(),
            },
            "test",
            Gate::new(2, Duration::ZERO),
            Duration::from_secs(3600),
        );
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

    fn ids(body: &serde_json::Value) -> Vec<&str> {
        body["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["providerId"].as_str().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn info_declares_the_contract() {
        let (base, _) = provider(Setup::default()).await;
        let (code, body, _) = get_json(&format!("{base}/provider/info"), None).await;
        assert_eq!(code, 200);
        assert_eq!(
            (
                body["key"].as_str(),
                body["lookup"].as_bool(),
                body["authenticationRequired"].as_bool()
            ),
            (Some("yenpress"), Some(true), Some(false))
        );
        assert_eq!(body["mediaTypes"], json!(["book", "comic", "audiobook"]));
        assert_eq!(body["color"], "#6ebe44");
        assert_eq!(body["idMaxLength"], 255);
        assert_eq!(body["rateLimit"]["maxConcurrency"], 1);
    }

    #[tokio::test]
    async fn search_finds_the_asked_for_volume() {
        let (base, upstream) = provider(Setup::default()).await;
        let (code, body, _) =
            get_json(&format!("{base}/search?query=Spice+and+Wolf+Vol.+3"), None).await;
        assert_eq!(code, 200);
        assert_eq!(
            ids(&body),
            [
                "9780316102346-spice-and-wolf-vol-3-manga",
                "9780759531079-spice-and-wolf-vol-3-light-novel"
            ]
        );
        let manga = &body["matches"][0];
        assert_eq!(manga["mediaType"], "comic");
        assert_eq!(manga["isbn13"], "9780316102346");
        assert_eq!(manga["authors"], json!(["Isuna Hasekura", "Keito Koume"]));
        assert_eq!(
            manga["series"],
            json!([{ "series": "Spice and Wolf (manga)", "sequence": "3" }])
        );
        let novel = &body["matches"][1];
        assert_eq!(
            (novel["mediaType"].as_str(), novel["publisher"].as_str()),
            (Some("book"), Some("Yen On"))
        );
        assert_eq!(novel["languageCode"], "en");
        assert!(body.get("partial").is_none());
        // One search, one page per hit; the Collector's Edition volume is gone from the site.
        assert_eq!(
            (
                upstream.searches.load(Ordering::SeqCst),
                upstream.pages.load(Ordering::SeqCst)
            ),
            (1, 3)
        );
    }

    #[tokio::test]
    async fn search_without_a_volume_offers_first_volumes() {
        let (base, _) = provider(Setup::default()).await;
        let (code, body, _) = get_json(&format!("{base}/search?query=Spice+and+Wolf"), None).await;
        assert_eq!(code, 200);
        assert_eq!(
            ids(&body)[..2],
            [
                "9780316073394-spice-and-wolf-vol-1-manga",
                "9780759531048-spice-and-wolf-vol-1-light-novel"
            ]
        );
        assert_eq!(body["matches"][1]["series"][0]["sequence"], "1");
    }

    #[tokio::test]
    async fn search_by_media_type() {
        let (base, _) = provider(Setup::default()).await;
        let (_, body, _) = get_json(
            &format!("{base}/search?query=Spice+and+Wolf+v03&mediaType=book"),
            None,
        )
        .await;
        assert_eq!(
            ids(&body),
            ["9780759531079-spice-and-wolf-vol-3-light-novel"]
        );
        let (_, body, _) = get_json(
            &format!("{base}/search?query=Spice+and+Wolf+Vol.+1&mediaType=audiobook"),
            None,
        )
        .await;
        assert_eq!(ids(&body), ["9781975337193-spice-and-wolf-vol-1"]);
        assert_eq!(body["matches"][0]["mediaType"], "audiobook");
        assert_eq!(body["matches"][0]["narrators"], json!(["J. Michael Tatum"]));
    }

    #[tokio::test]
    async fn search_by_isbn() {
        let (base, _) = provider(Setup::default()).await;
        for path in [
            "search?isbn=9780316318280",
            "search?isbn=978-0-316-31828-0&query=Spice+and+Wolf",
            "search?query=9780316318280",
        ] {
            let (code, body, _) = get_json(&format!("{base}/{path}"), None).await;
            assert_eq!(code, 200, "{path}");
            assert_eq!(
                ids(&body),
                ["9780316318280-spice-and-wolf-vol-3-manga"],
                "{path}"
            );
            assert_eq!(body["matches"][0]["isbn13"], "9780316318280");
        }
        // An ISBN Yen Press does not know falls back to the title.
        let (_, body, _) = get_json(
            &format!("{base}/search?isbn=9780000000002&query=Spice+and+Wolf+Vol.+3"),
            None,
        )
        .await;
        assert_eq!(ids(&body).len(), 2);
    }

    #[tokio::test]
    async fn search_answers_empty_and_refuses_no_query() {
        let (base, _) = provider(Setup::default()).await;
        for path in [
            "search?query=Qwxzv+Plmkn",
            "search?query=Qwxzv+Vol.+2",
            "search?isbn=9780000000002",
            "search?isbn=not-an-isbn",
            "search?query=Spice+and+Wolf+Vol.+3&mediaType=audiobook",
        ] {
            let (code, body, _) = get_json(&format!("{base}/{path}"), None).await;
            assert_eq!((code, &body), (200, &json!({ "matches": [] })), "{path}");
        }
        let (code, _, _) = get_json(&format!("{base}/search"), None).await;
        assert_eq!(code, 400);
        let (code, _, _) = get_json(&format!("{base}/search?query=+"), None).await;
        assert_eq!(code, 400);
    }

    #[tokio::test]
    async fn adult_books_are_marked_and_can_be_left_out() {
        let (base, _) = provider(Setup::default()).await;
        let search = format!("{base}/search?query=Spice+and+Wolf+Vol.+3");
        let (_, body, _) = get_json(&search, None).await;
        // Yen Press rates the manga 18+ and the novel Teen.
        assert!(body["matches"][0]["genres"]
            .as_array()
            .unwrap()
            .contains(&json!("Adult")));
        assert!(!body["matches"][1]["genres"]
            .as_array()
            .unwrap()
            .contains(&json!("Adult")));

        let (base, _) = provider(Setup {
            exclude_adult: true,
            ..Setup::default()
        })
        .await;
        let search = format!("{base}/search?query=Spice+and+Wolf+Vol.+3");
        let (_, body, _) = get_json(&search, None).await;
        assert_eq!(
            ids(&body),
            ["9780759531079-spice-and-wolf-vol-3-light-novel"]
        );
        // A lookup of the 18+ manga is not found; the Teen novel still answers.
        let (code, _, _) = get_json(
            &format!("{base}/book/9780316102346-spice-and-wolf-vol-3-manga"),
            None,
        )
        .await;
        assert_eq!(code, 404);
        let (code, _, _) = get_json(
            &format!("{base}/book/9780759531079-spice-and-wolf-vol-3-light-novel"),
            None,
        )
        .await;
        assert_eq!(code, 200);
    }

    #[tokio::test]
    async fn unread_hits_are_left_out_when_adult_books_are() {
        let (base, upstream) = provider(Setup {
            exclude_adult: true,
            ..Setup::default()
        })
        .await;
        upstream.page_status.store(500, Ordering::SeqCst);
        let (code, body, _) =
            get_json(&format!("{base}/search?query=Spice+and+Wolf+Vol.+3"), None).await;
        // Without its title page a hit's rating is unknown, so none is answered.
        assert_eq!((code, &body["partial"]), (200, &json!(true)));
        assert!(ids(&body).is_empty());
    }

    #[tokio::test]
    async fn lookup_answers_a_title_and_404() {
        let (base, upstream) = provider(Setup::default()).await;
        let (code, body, _) = get_json(
            &format!("{base}/book/9781975302788-spice-and-wolf-vol-20-light-novel"),
            None,
        )
        .await;
        assert_eq!(code, 200);
        assert_eq!(
            (body["title"].as_str(), body["subtitle"].as_str()),
            (
                Some("Spice and Wolf, Vol. 20 (light novel)"),
                Some("Spring Log III")
            )
        );
        assert_eq!(body["pages"], 216);
        assert_eq!(body["publishedYear"], "2018");
        assert!(body["url"]
            .as_str()
            .unwrap()
            .ends_with("/titles/9781975302788-spice-and-wolf-vol-20-light-novel"));
        let asked = upstream.pages.load(Ordering::SeqCst);
        for id in [
            "9780000000002-no-such-title",
            "conformance-unknown-id",
            "9780316102346",
            "9780316102346-Spice-And-Wolf",
            &format!("9780316102346-{}", "a".repeat(300)),
        ] {
            let (code, _, _) = get_json(&format!("{base}/book/{id}"), None).await;
            assert_eq!(code, 404, "lookup {id}");
        }
        // Only the well-formed unknown id reached Yen Press.
        assert_eq!(upstream.pages.load(Ordering::SeqCst), asked + 1);
    }

    #[tokio::test]
    async fn lookup_after_a_search_is_answered_from_memory() {
        let (base, upstream) = provider(Setup::default()).await;
        let (_, body, _) =
            get_json(&format!("{base}/search?query=Spice+and+Wolf+Vol.+3"), None).await;
        let asked = upstream.pages.load(Ordering::SeqCst);
        let id = ids(&body)[0].to_string();
        let (code, book, _) = get_json(&format!("{base}/book/{id}"), None).await;
        assert_eq!((code, &book), (200, &body["matches"][0]));
        assert_eq!(upstream.pages.load(Ordering::SeqCst), asked);
    }

    #[tokio::test]
    async fn upstream_throttle_and_failure() {
        let (base, upstream) = provider(Setup::default()).await;
        upstream.status.store(429, Ordering::SeqCst);
        for path in [
            "search?query=Spice+and+Wolf+Vol.+3",
            "book/9780316102346-spice-and-wolf-vol-3-manga",
        ] {
            let (code, _, headers) = get_json(&format!("{base}/{path}"), None).await;
            assert_eq!(
                (
                    code,
                    headers.get("retry-after").and_then(|v| v.to_str().ok())
                ),
                (429, Some("42")),
                "{path}"
            );
        }
        upstream.status.store(500, Ordering::SeqCst);
        let (code, _, _) = get_json(
            &format!("{base}/book/9780316102346-spice-and-wolf-vol-3-manga"),
            None,
        )
        .await;
        assert_eq!(code, 502);
        let (code, _, _) =
            get_json(&format!("{base}/search?query=Spice+and+Wolf+Vol.+3"), None).await;
        assert_eq!(code, 502);
        // Once Yen Press answers again, so does the provider.
        upstream.status.store(0, Ordering::SeqCst);
        let (code, body, _) =
            get_json(&format!("{base}/search?query=Spice+and+Wolf+Vol.+3"), None).await;
        assert_eq!((code, ids(&body).len()), (200, 2));
    }

    #[tokio::test]
    async fn failing_title_pages_leave_a_partial_answer() {
        let (base, upstream) = provider(Setup::default()).await;
        upstream.page_status.store(500, Ordering::SeqCst);
        let (code, body, _) =
            get_json(&format!("{base}/search?query=Spice+and+Wolf+Vol.+3"), None).await;
        assert_eq!(code, 200);
        assert_eq!(body["partial"], true);
        assert_eq!(
            ids(&body),
            [
                "9780316102346-spice-and-wolf-vol-3-manga",
                "9780759531079-spice-and-wolf-vol-3-light-novel",
                "9798855417630-spice-and-wolf-collector-s-edition-vol-3-manga"
            ]
        );
        assert_eq!(body["matches"][0]["isbn13"], "9780316102346");
        // The first page failed; the second was not asked for.
        assert_eq!(upstream.pages.load(Ordering::SeqCst), 1);

        // Throttled before anything was read: the client backs off instead.
        upstream.page_status.store(429, Ordering::SeqCst);
        let (code, _, _) =
            get_json(&format!("{base}/search?query=Spice+and+Wolf+Vol.+1"), None).await;
        assert_eq!(code, 429);
    }

    #[tokio::test]
    async fn a_replaced_search_key_is_read_off_the_site() {
        let (base, upstream) = provider(Setup {
            key: "search-retired",
            ..Setup::default()
        })
        .await;
        for _ in 0..2 {
            let (code, body, _) =
                get_json(&format!("{base}/search?query=Spice+and+Wolf+Vol.+3"), None).await;
            assert_eq!((code, ids(&body).len()), (200, 2));
        }
        assert_eq!(upstream.search_pages.load(Ordering::SeqCst), 1);
        assert_eq!(upstream.searches.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn auth_token() {
        let (base, _) = provider(Setup {
            auth_token: Some("Bearer s3cret"),
            ..Setup::default()
        })
        .await;
        let search = format!("{base}/search?query=Spice+and+Wolf+Vol.+3");
        assert_eq!(get_json(&search, None).await.0, 401);
        assert_eq!(get_json(&search, Some("Bearer s3cret")).await.0, 200);
        assert_eq!(
            get_json(
                &format!("{base}/book/9780316102346-spice-and-wolf-vol-3-manga"),
                Some("Bearer nope")
            )
            .await
            .0,
            401
        );
        let (code, body, _) = get_json(&format!("{base}/provider/info"), None).await;
        assert_eq!(
            (code, body["authenticationRequired"].as_bool()),
            (200, Some(true))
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
