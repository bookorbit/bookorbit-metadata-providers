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

use crate::kodansha::{Client, UpstreamError};
use crate::mapping::{
    author_matches, map_volume, normalize_isbn, parse_volume_id, rank_series, split_bare_number,
    split_volume, BookMetadata, VolumePage,
};
use crate::{Config, VERSION};

const DEFAULT_LIMIT: usize = 5;
const MAX_LIMIT: usize = 20;
/// Records one search answers: the best series, and the next editions or spin-offs beside it.
const MAX_RESULTS_PER_SEARCH: usize = 3;
/// Series one search tries; one without the asked-for volume is passed over.
const MAX_SERIES_PER_SEARCH: usize = 5;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_ID_LENGTH: usize = 128;

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
    site: Arc<Client>,
}

pub fn routes(cfg: Arc<Config>, site: Arc<Client>) -> Router {
    Router::new()
        .route("/provider/info", get(info))
        .route("/search", get(search))
        .route("/book/{id}", get(lookup))
        .with_state(AppState { cfg, site })
}

async fn info(State(state): State<AppState>) -> Response {
    Json(json!({
        "name": "Kodansha USA",
        "version": VERSION,
        "avatarUrl": "https://kodansha.us/apple-touch-icon.png",
        "specVersion": "1",
        "authenticationRequired": state.cfg.auth_token.is_some(),
        // Proposed extensions.
        "key": "kodanshaus",
        "mediaTypes": ["comic", "book"],
        "lookup": true,
        "supportedFields": [
            "title", "description", "cover", "authors", "publisher", "isbn", "publishedYear",
            "language", "pageCount", "seriesName", "seriesIndex", "genres"
        ],
        "searchParams": ["query", "author", "mediaType", "limit"],
        "idMaxLength": MAX_ID_LENGTH,
        "coverShape": "portrait",
        // The red of kodansha.us's own palette (--color-red); its logo is black on white.
        "color": "#f5333f",
        // A search reads a few pages upstream: the series search and one page per volume.
        "rateLimit": {
            "maxConcurrency": 1,
            "minIntervalMs": 2 * state.site.request_interval().as_millis() as u64,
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
    // kodansha.us searches series names only, so an ISBN alone finds nothing; and the provider
    // offers no audiobooks.
    if query.is_empty() || param("mediaType") == "audiobook" {
        return Json(json!({ "matches": [] })).into_response();
    }
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(DEFAULT_LIMIT, |n| n.clamp(1, MAX_LIMIT));
    let asked = Asked {
        query,
        author: param("author"),
        isbn: normalize_isbn(param("isbn")),
        media_type: param("mediaType"),
        limit,
    };

    let found = tokio::time::timeout(REQUEST_TIMEOUT, find(&state, &asked))
        .await
        .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));
    match found {
        Ok(answer) => Json(answer).into_response(),
        Err(err) => upstream_error("search", err),
    }
}

struct Asked<'a> {
    query: &'a str,
    author: &'a str,
    isbn: String,
    media_type: &'a str,
    limit: usize,
}

struct Found {
    book: BookMetadata,
    by_isbn: bool,
    by_author: bool,
    rank: usize,
}

async fn find(state: &AppState, asked: &Asked<'_>) -> Result<SearchAnswer, UpstreamError> {
    let (mut title, mut volume) = split_volume(asked.query);
    let mut hits = state.site.search_series(&title).await?;
    // "Akira 3": the site finds no series named so, but one named "Akira".
    if hits.is_empty() && volume.is_none() {
        if let Some((rest, number)) = split_bare_number(&title) {
            hits = state.site.search_series(&rest).await?;
            if !hits.is_empty() {
                (title, volume) = (rest, Some(number));
            }
        }
    }
    // "Attack on Titan: Before the Fall, Part 2": a subtitle the site does not name.
    if hits.is_empty() {
        if let Some((head, _)) = title
            .split_once(':')
            .filter(|(head, _)| !head.trim().is_empty())
        {
            let head = head.trim().to_string();
            hits = state.site.search_series(&head).await?;
            title = head;
        }
    }
    if state.cfg.exclude_adult {
        hits.retain(|hit| !hit.is_adult());
    }

    let wanted = asked.limit.min(MAX_RESULTS_PER_SEARCH);
    let candidates: Vec<String> = rank_series(&hits, &title, asked.media_type)
        .into_iter()
        // A "...-chapters" series is the site's list of single chapters, not a book.
        .filter(|hit| !hit.slug.ends_with("-chapters"))
        .take(MAX_SERIES_PER_SEARCH)
        .map(|hit| hit.slug.clone())
        .collect();
    let mut found = Vec::new();
    let mut failure = None;
    let mut next = 0;
    // The series most likely to have the volume are read side by side, still paced; the next ones
    // only when some of them lack it.
    while found.len() < wanted && next < candidates.len() && failure.is_none() {
        let batch = (wanted - found.len()).min(candidates.len() - next);
        let mut reads = tokio::task::JoinSet::new();
        for (rank, slug) in candidates.iter().enumerate().skip(next).take(batch) {
            let (site, slug) = (state.site.clone(), slug.clone());
            reads.spawn(async move { (rank, volume_of(&site, &slug, volume).await, slug) });
        }
        next += batch;
        while let Some(read) = reads.join_next().await {
            let (rank, result, slug) =
                read.map_err(|error| UpstreamError::Failed(error.to_string()))?;
            match result {
                // A volume rated 18+ in a series that is not.
                Ok(Some((_, page))) if state.cfg.exclude_adult && page.is_adult() => {}
                Ok(Some((number, page))) => {
                    let book = map_volume(&page, &slug, number);
                    found.push(Found {
                        by_isbn: !asked.isbn.is_empty() && book.isbn == asked.isbn,
                        by_author: author_matches(&book.authors, asked.author),
                        book,
                        rank,
                    });
                }
                Ok(None) => {}
                Err(err) => {
                    eprintln!(
                        "[provider.search] [fail] series={slug:?} error={err:?} - volume unavailable"
                    );
                    // A throttle outranks any other failure: the caller should back off.
                    if !matches!(failure, Some(UpstreamError::RateLimited { .. })) {
                        failure = Some(err);
                    }
                }
            }
        }
    }
    if found.is_empty() {
        if let Some(err) = failure {
            return Err(err);
        }
    }
    // The asked-for ISBN first, then the asked-for author's books, then by series.
    found.sort_by_key(|f| (!f.by_isbn, !f.by_author, f.rank));
    found.truncate(wanted);
    Ok(SearchAnswer {
        matches: found.into_iter().map(|f| f.book).collect(),
        partial: failure.is_some(),
    })
}

/// The asked-for volume of a series, or without one its first: volume 1, or the first the series
/// page lists (a box set's only volume is 0). `None` when the series has no such volume.
async fn volume_of(
    site: &Client,
    slug: &str,
    volume: Option<u32>,
) -> Result<Option<(u32, Arc<VolumePage>)>, UpstreamError> {
    let number = volume.unwrap_or(1);
    match site.volume(slug, number).await {
        Ok(page) => return Ok(Some((number, page))),
        Err(UpstreamError::NotFound) if volume.is_none() => {}
        Err(UpstreamError::NotFound) => return Ok(None),
        Err(err) => return Err(err),
    }
    let first = match site.first_volume(slug).await {
        Ok(Some(first)) if first != number => first,
        Ok(_) | Err(UpstreamError::NotFound) => return Ok(None),
        Err(err) => return Err(err),
    };
    match site.volume(slug, first).await {
        Ok(page) => Ok(Some((first, page))),
        Err(UpstreamError::NotFound) => Ok(None),
        Err(err) => Err(err),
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
    let Some((slug, number)) = Some(id.as_str())
        .filter(|id| id.len() <= MAX_ID_LENGTH)
        .and_then(parse_volume_id)
    else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };

    let result = tokio::time::timeout(REQUEST_TIMEOUT, state.site.volume(slug, number))
        .await
        .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));
    match result {
        Ok(page) if state.cfg.exclude_adult && page.is_adult() => {
            error(StatusCode::NOT_FOUND, "Not found")
        }
        Ok(page) => Json(map_volume(&page, slug, number)).into_response(),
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
            eprintln!("[provider.{op}] [fail] error={message:?} - kodansha.us request failed");
            error(StatusCode::BAD_GATEWAY, "kodansha.us unavailable")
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

    #[derive(Default)]
    struct Upstream {
        /// An error status every route answers with instead, when not zero.
        status: AtomicU16,
        requests: AtomicUsize,
    }

    /// Answers like kodansha.us from the captured fixtures.
    async fn fake_site(upstream: Arc<Upstream>) -> String {
        let app = Router::new()
            .route(
                "/wp-json/kodansha/v1/search-series",
                get({
                    let upstream = upstream.clone();
                    move |Query(q): Query<HashMap<String, String>>| async move {
                        assert_eq!(q.get("count").map(String::as_str), Some("24"));
                        let asked = q.get("q").map(|q| q.to_lowercase()).unwrap_or_default();
                        let fixture = if asked.contains("titan") {
                            include_str!("../testdata/search-attack-on-titan.json")
                        } else if asked.contains("akira") {
                            include_str!("../testdata/search-akira.json")
                        } else if asked.contains("monogatari") {
                            include_str!("../testdata/search-monogatari.json")
                        } else {
                            include_str!("../testdata/search-empty.json")
                        };
                        // Like the site: the series whose name contains the query.
                        let mut body: serde_json::Value = serde_json::from_str(fixture).unwrap();
                        body["data"].as_array_mut().unwrap().retain(|s| {
                            s["name"].as_str().unwrap().to_lowercase().contains(&asked)
                        });
                        answer(&upstream, body.to_string(), "application/json")
                    }
                }),
            )
            .route(
                "/series/{slug}/",
                get({
                    let upstream = upstream.clone();
                    move |Path(slug): Path<String>| async move {
                        match slug.as_str() {
                            "akira-35th-anniversary-box-set" => answer(
                                &upstream,
                                include_str!(
                                    "../testdata/series-akira-35th-anniversary-box-set.html"
                                ),
                                "text/html",
                            ),
                            _ => {
                                upstream.requests.fetch_add(1, Ordering::SeqCst);
                                StatusCode::NOT_FOUND.into_response()
                            }
                        }
                    }
                }),
            )
            .route(
                "/series/{slug}/{volume}/",
                get(
                    move |Path((slug, volume)): Path<(String, String)>| async move {
                        let page = match (slug.as_str(), volume.as_str()) {
                            ("attack-on-titan", "volume-1") => {
                                include_str!("../testdata/volume-attack-on-titan-1.html")
                            }
                            ("attack-on-titan", "volume-5") => {
                                include_str!("../testdata/volume-attack-on-titan-5.html")
                            }
                            ("attack-on-titan-omnibus", "volume-1") => {
                                include_str!("../testdata/volume-attack-on-titan-omnibus-1.html")
                            }
                            ("akira", "volume-1") => {
                                include_str!("../testdata/volume-akira-1.html")
                            }
                            ("akira-35th-anniversary-box-set", "volume-0") => include_str!(
                                "../testdata/volume-akira-35th-anniversary-box-set-0.html"
                            ),
                            ("monogatari", "volume-1") => {
                                include_str!("../testdata/volume-monogatari-1.html")
                            }
                            _ => {
                                // Like the site: a volume it does not have sends the reader up
                                // to the series page.
                                upstream.requests.fetch_add(1, Ordering::SeqCst);
                                return (
                                    StatusCode::FOUND,
                                    [(header::LOCATION, format!("/series/{slug}/"))],
                                )
                                    .into_response();
                            }
                        };
                        answer(&upstream, page, "text/html")
                    },
                ),
            );
        serve(app).await
    }

    fn answer(
        upstream: &Upstream,
        body: impl Into<String>,
        content_type: &'static str,
    ) -> Response {
        upstream.requests.fetch_add(1, Ordering::SeqCst);
        match upstream.status.load(Ordering::SeqCst) {
            0 => (
                StatusCode::OK,
                [(header::CONTENT_TYPE, content_type)],
                body.into(),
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

    async fn provider_with(
        auth_token: Option<&str>,
        exclude_adult: bool,
    ) -> (String, Arc<Upstream>) {
        let upstream = Arc::new(Upstream::default());
        let base = fake_site(upstream.clone()).await;
        let cfg = Config {
            auth_token: auth_token.map(str::to_string),
            request_interval: Duration::ZERO,
            exclude_adult,
        };
        let client = Client::new(&base, "test", Duration::ZERO, Duration::from_secs(3600));
        (
            serve(routes(Arc::new(cfg), Arc::new(client))).await,
            upstream,
        )
    }

    async fn provider(auth_token: Option<&str>) -> (String, Arc<Upstream>) {
        provider_with(auth_token, false).await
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
        let (base, _) = provider(None).await;
        let (code, body, _) = get_json(&format!("{base}/provider/info"), None).await;
        assert_eq!(code, 200);
        assert_eq!(
            (
                body["key"].as_str(),
                body["lookup"].as_bool(),
                body["authenticationRequired"].as_bool(),
                body["specVersion"].as_str(),
            ),
            (Some("kodanshaus"), Some(true), Some(false), Some("1"))
        );
        assert_eq!(body["mediaTypes"], json!(["comic", "book"]));
        assert_eq!(body["color"], "#f5333f");
        assert_eq!(body["coverShape"], "portrait");
        assert_eq!(body["rateLimit"]["maxConcurrency"], 1);
    }

    #[tokio::test]
    async fn search_finds_the_volume_a_title_names() {
        let (base, _) = provider(None).await;
        let (code, body, _) = get_json(
            &format!("{base}/search?query=Attack+on+Titan+Vol.+5&mediaType=comic"),
            None,
        )
        .await;
        assert_eq!(code, 200);
        // Only the main series has a fifth volume among the fixtures.
        assert_eq!(ids(&body), ["attack-on-titan.5"]);
        let book = &body["matches"][0];
        assert_eq!(book["title"], "Attack on Titan, Volume 5");
        assert_eq!(book["mediaType"], "comic");
        assert_eq!(
            book["series"],
            json!([{ "series": "Attack on Titan", "sequence": "5" }])
        );
        assert_eq!(book["authors"], json!(["Hajime Isayama"]));
        // The print edition's ISBN and date, not the ebook's.
        assert_eq!(
            (
                book["isbn"].as_str(),
                book["publishedDate"].as_str(),
                book["publishedYear"].as_str(),
                book["pages"].as_u64(),
            ),
            (
                Some("9781612622545"),
                Some("2013-06-04"),
                Some("2013"),
                Some(192)
            )
        );
        assert_eq!(
            (
                book["publisher"].as_str(),
                book["languageCode"].as_str(),
                book["url"].as_str(),
            ),
            (
                Some("Kodansha"),
                Some("en"),
                Some("https://kodansha.us/series/attack-on-titan/volume-5/")
            )
        );
        assert_eq!(
            book["cover"],
            "https://production.image.azuki.co/2b80ff79-e5ec-4d75-89d7-addbd5e5121b/1200.jpg"
        );
    }

    #[tokio::test]
    async fn search_without_a_volume_offers_first_volumes() {
        let (base, _) = provider(None).await;
        let (code, body, _) = get_json(&format!("{base}/search?query=Attack+on+Titan"), None).await;
        assert_eq!(code, 200);
        // The series named exactly as asked first; the omnibus is the only other one whose first
        // volume the fixtures hold.
        assert_eq!(
            ids(&body),
            ["attack-on-titan.1", "attack-on-titan-omnibus.1"]
        );
        let (_, body, _) = get_json(
            &format!("{base}/search?query=Attack+on+Titan&limit=1"),
            None,
        )
        .await;
        assert_eq!(ids(&body), ["attack-on-titan.1"]);
    }

    #[tokio::test]
    async fn search_reads_a_bare_number_as_the_volume() {
        let (base, _) = provider(None).await;
        let (_, body, _) = get_json(&format!("{base}/search?query=Akira+1"), None).await;
        assert_eq!(ids(&body)[0], "akira.1");
        assert_eq!(body["matches"][0]["series"][0]["sequence"], "1");
    }

    #[tokio::test]
    async fn search_falls_back_to_the_series_page_for_a_box_set() {
        let (base, _) = provider(None).await;
        let (_, body, _) = get_json(
            &format!("{base}/search?query=Akira+35th+Anniversary+Box+Set"),
            None,
        )
        .await;
        assert_eq!(ids(&body), ["akira-35th-anniversary-box-set.0"]);
        // Volume 0 is the box set itself, not a place in the series.
        assert_eq!(
            body["matches"][0]["series"],
            json!([{ "series": "Akira 35th Anniversary Box Set" }])
        );
    }

    #[tokio::test]
    async fn adult_series_are_marked_and_can_be_left_out() {
        let (base, _) = provider(None).await;
        let (_, body, _) = get_json(&format!("{base}/search?query=Akira"), None).await;
        assert_eq!(ids(&body), ["akira.1", "akira-35th-anniversary-box-set.0"]);
        assert_eq!(
            body["matches"][0]["genres"],
            json!(["Made into Anime", "Science-Fiction", "Thriller", "Adult"])
        );

        let (base, _) = provider_with(None, true).await;
        let (code, body, _) = get_json(&format!("{base}/search?query=Akira"), None).await;
        assert_eq!((code, ids(&body).len()), (200, 0));
        // A lookup of an 18+ volume is not found; one rated 16+ still answers.
        let (code, _, _) = get_json(&format!("{base}/book/akira.1"), None).await;
        assert_eq!(code, 404);
        let (code, _, _) = get_json(&format!("{base}/book/attack-on-titan.1"), None).await;
        assert_eq!(code, 200);
    }

    #[tokio::test]
    async fn search_answers_a_novel_as_a_book() {
        let (base, _) = provider(None).await;
        let (_, body, _) = get_json(
            &format!("{base}/search?query=Monogatari&mediaType=book"),
            None,
        )
        .await;
        assert_eq!(ids(&body)[0], "monogatari.1");
        let book = &body["matches"][0];
        assert_eq!(
            (
                book["mediaType"].as_str(),
                book["title"].as_str(),
                book["isbn"].as_str()
            ),
            (
                Some("book"),
                Some("BAKEMONOGATARI, Part 1"),
                Some("9781942993889")
            )
        );
    }

    #[tokio::test]
    async fn search_puts_the_asked_for_isbn_and_author_first() {
        let (base, _) = provider(None).await;
        let (_, body, _) = get_json(
            &format!("{base}/search?query=Attack+on+Titan&isbn=978-1-64651-374-1"),
            None,
        )
        .await;
        assert_eq!(
            ids(&body),
            ["attack-on-titan-omnibus.1", "attack-on-titan.1"]
        );
        let (_, body, _) = get_json(
            &format!("{base}/search?query=Akira&author=otomo+katsuhiro"),
            None,
        )
        .await;
        assert_eq!(ids(&body)[0], "akira.1");
    }

    #[tokio::test]
    async fn search_answers_empty_and_refuses_no_query() {
        let (base, upstream) = provider(None).await;
        for path in [
            "search?query=Xyzzyqqq",
            "search?query=Attack+on+Titan&mediaType=audiobook",
            "search?isbn=9781612622545",
        ] {
            let (code, body, _) = get_json(&format!("{base}/{path}"), None).await;
            assert_eq!(body, json!({ "matches": [] }), "{path}");
            assert_eq!(code, 200, "{path}");
        }
        // Only the title search went upstream.
        assert_eq!(upstream.requests.load(Ordering::SeqCst), 1);
        let (code, _, _) = get_json(&format!("{base}/search"), None).await;
        assert_eq!(code, 400);
        let (code, _, _) = get_json(&format!("{base}/search?query=+"), None).await;
        assert_eq!(code, 400);
    }

    #[tokio::test]
    async fn lookup_answers_a_volume_and_404() {
        let (base, upstream) = provider(None).await;
        let (code, body, _) = get_json(&format!("{base}/book/attack-on-titan.5"), None).await;
        assert_eq!(
            (code, body["providerId"].as_str()),
            (200, Some("attack-on-titan.5"))
        );
        assert_eq!(body["isbn"], "9781612622545");
        let (code, _, _) = get_json(&format!("{base}/book/attack-on-titan.99"), None).await;
        assert_eq!(code, 404);
        let (code, _, _) = get_json(&format!("{base}/book/no-such-series.1"), None).await;
        assert_eq!(code, 404);
        let asked = upstream.requests.load(Ordering::SeqCst);
        for id in [
            "conformance-unknown-id",
            "attack-on-titan",
            "attack-on-titan.",
            "attack-on-titan.05",
            "Attack-On-Titan.5",
            "attack_on_titan.5",
            "attack-on-titan.12345",
            &format!("{}.1", "a".repeat(130)),
        ] {
            let (code, _, _) = get_json(&format!("{base}/book/{id}"), None).await;
            assert_eq!(code, 404, "lookup {id}");
        }
        // None of the malformed ids reached the site.
        assert_eq!(upstream.requests.load(Ordering::SeqCst), asked);
    }

    #[tokio::test]
    async fn lookup_after_a_search_is_answered_from_memory() {
        let (base, upstream) = provider(None).await;
        let (_, body, _) = get_json(&format!("{base}/search?query=Akira+Vol.+1"), None).await;
        let asked = upstream.requests.load(Ordering::SeqCst);
        let id = ids(&body)[0].to_string();
        let (code, book, _) = get_json(&format!("{base}/book/{id}"), None).await;
        assert_eq!(
            (code, book["providerId"].as_str()),
            (200, Some(id.as_str()))
        );
        assert_eq!(upstream.requests.load(Ordering::SeqCst), asked);
    }

    #[tokio::test]
    async fn upstream_throttle_and_failure() {
        let (base, upstream) = provider(None).await;
        upstream.status.store(429, Ordering::SeqCst);
        let (code, _, headers) = get_json(&format!("{base}/search?query=Akira"), None).await;
        assert_eq!(
            (
                code,
                headers.get("retry-after").and_then(|v| v.to_str().ok())
            ),
            (429, Some("42"))
        );
        let (code, _, headers) = get_json(&format!("{base}/book/akira.1"), None).await;
        assert_eq!(
            (
                code,
                headers.get("retry-after").and_then(|v| v.to_str().ok())
            ),
            (429, Some("42"))
        );
        upstream.status.store(500, Ordering::SeqCst);
        let (code, _, _) = get_json(&format!("{base}/book/akira.1"), None).await;
        assert_eq!(code, 502);
        let (code, _, _) = get_json(&format!("{base}/search?query=Akira"), None).await;
        assert_eq!(code, 502);
        // A Cloudflare challenge is a failure too, never "no results".
        upstream.status.store(403, Ordering::SeqCst);
        let (code, _, _) = get_json(&format!("{base}/search?query=Akira"), None).await;
        assert_eq!(code, 502);
        // Once the site answers again, so does the provider.
        upstream.status.store(0, Ordering::SeqCst);
        let (code, body, _) = get_json(&format!("{base}/search?query=Akira"), None).await;
        assert_eq!((code, ids(&body)[0]), (200, "akira.1"));
    }

    #[tokio::test]
    async fn auth_token() {
        let (base, _) = provider(Some("Bearer s3cret")).await;
        let search = format!("{base}/search?query=Akira");
        assert_eq!(get_json(&search, None).await.0, 401);
        assert_eq!(get_json(&search, Some("Bearer s3cret")).await.0, 200);
        assert_eq!(
            get_json(&format!("{base}/book/akira.1"), Some("Bearer nope"))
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
    async fn pacer_turns_a_long_queue_into_a_429() {
        let pacer = crate::kodansha::Pacer::new(Duration::from_secs(10));
        assert!(pacer.wait().await.is_ok());
        pacer.push_back(Duration::from_secs(20));
        assert!(matches!(
            pacer.wait().await,
            Err(UpstreamError::RateLimited { .. })
        ));
    }
}
