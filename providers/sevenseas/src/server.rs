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

use crate::mapping::{
    author_matches, book_record, decode_html, hyphenate, is_ebook, isbn13, names_exactly,
    shares_a_word, split_volume, title_words, volume_number, volume_record, without_format,
    BookMetadata, SeriesPage,
};
use crate::sevenseas::{Client, Post, UpstreamError};
use crate::{Config, VERSION};

const DEFAULT_LIMIT: usize = 5;
const MAX_LIMIT: usize = 20;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Series pages read for one title search: the best match, and the next when the first is the
/// wrong author or lacks the asked-for volume.
const MAX_SERIES_PAGES: usize = 2;
/// A book's WordPress slug, which is also its page: `berserk-of-gluttony-manga-vol-2`.
const MAX_ID_LENGTH: usize = 200;
static BOOK_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,199}$").expect("valid id pattern"));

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
        "name": "Seven Seas Entertainment",
        "version": VERSION,
        "avatarUrl": "https://sevenseasentertainment.com/wp-content/uploads/2017/04/cropped-SS-1-180x180.jpg",
        "specVersion": "1",
        "authenticationRequired": state.cfg.auth_token.is_some(),
        // Proposed extensions.
        "key": "sevenseas",
        "mediaTypes": ["book", "comic"],
        "lookup": true,
        "supportedFields": [
            "title", "description", "cover", "authors", "publisher", "isbn", "publishedYear",
            "language", "pageCount", "seriesName", "seriesIndex", "genres"
        ],
        "searchParams": ["isbn", "limit"],
        "idMaxLength": MAX_ID_LENGTH,
        "bookUrlTemplate": "https://sevenseasentertainment.com/books/{id}/",
        "coverShape": "portrait",
        // The site's link and highlight orange.
        "color": "#f69534",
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
    let param = |key: &str| q.get(key).map(|v| v.trim()).unwrap_or_default();
    let (query, isbn_param) = (param("query"), param("isbn"));
    if query.is_empty() && isbn_param.is_empty() {
        return error(StatusCode::BAD_REQUEST, "query is required");
    }
    let media = param("mediaType");
    // Seven Seas' audiobooks are a separate catalogue (Siren) this provider does not read.
    if media == "audiobook" {
        return Json(json!({ "matches": [] })).into_response();
    }
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(DEFAULT_LIMIT, |n| n.clamp(1, MAX_LIMIT));
    let isbn = [isbn_param, query]
        .into_iter()
        .map(isbn13)
        .find(|isbn| !isbn.is_empty());
    let request = Request {
        query,
        author: param("author"),
        media,
        limit,
    };

    let found = tokio::time::timeout(REQUEST_TIMEOUT, async {
        match isbn {
            Some(isbn) => by_isbn(&state, &isbn).await,
            None => by_title(&state, &request).await,
        }
    })
    .await
    .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));

    match found {
        Ok(mut matches) => {
            matches.truncate(limit);
            Json(json!({ "matches": matches })).into_response()
        }
        Err(err) => upstream_error("search", err),
    }
}

struct Request<'a> {
    query: &'a str,
    author: &'a str,
    media: &'a str,
    limit: usize,
}

/// The site's own search is the only one that reads ISBNs, and only as printed with hyphens.
async fn by_isbn(state: &AppState, isbn: &str) -> Result<Vec<BookMetadata>, UpstreamError> {
    let Some(printed) = hyphenate(isbn) else {
        return Ok(Vec::new());
    };
    let slugs = state.site.site_search(&format!("\"{printed}\"")).await?;
    for slug in slugs.iter().take(3) {
        let book = match state.site.book(slug).await {
            Ok(book) => book,
            Err(UpstreamError::NotFound) => continue,
            Err(err) => return Err(err),
        };
        if book.isbn13 != isbn {
            continue;
        }
        if book.labels.adult && !state.cfg.include_adult {
            return Ok(Vec::new());
        }
        let series = series_of(state, &book.series_slug).await?;
        if series.as_ref().is_some_and(|s| s.labels.adult) && !state.cfg.include_adult {
            return Ok(Vec::new());
        }
        return Ok(vec![book_record(&book, series.as_ref())]);
    }
    Ok(Vec::new())
}

/// The series named in the query, then its volumes: the asked-for volume with its own page, or
/// the first volumes when none was asked for.
async fn by_title(state: &AppState, req: &Request<'_>) -> Result<Vec<BookMetadata>, UpstreamError> {
    let (title, volume) = split_volume(req.query);
    let mut hits = state.site.search_series(&title).await?;
    // WordPress wants every word in the post; a subtitle after a colon often is not.
    if hits.is_empty() {
        if let Some((head, _)) = title
            .split_once(':')
            .filter(|(head, _)| !head.trim().is_empty())
        {
            hits = state.site.search_series(head.trim()).await?;
        }
    }
    let mut ranked: Vec<(&Post, String)> = hits
        .iter()
        .map(|post| (post, decode_html(&post.title.rendered)))
        .filter(|(_, name)| shares_a_word(name, &title))
        .collect();
    // The asked-for medium first (manga when none was asked for: most of the catalogue and most
    // files are manga), then a series named as asked, then the one with the fewest words beyond
    // the query, then the oldest: "Mushoku Tensei" is Jobless Reincarnation, not its sequel.
    let wanted = title_words(&title);
    ranked.sort_by_key(|(post, name)| {
        let novel = is_novel(post);
        let wrong_medium = if req.media == "book" { !novel } else { novel };
        let extra = title_words(&without_format(name))
            .iter()
            .filter(|word| !wanted.contains(word))
            .count();
        (wrong_medium, !names_exactly(name, &title), extra, post.id)
    });

    let mut fallback: Option<Vec<BookMetadata>> = None;
    for (post, _) in ranked.iter().take(MAX_SERIES_PAGES) {
        let series = match state.site.series(&post.slug).await {
            Ok(series) => series,
            Err(UpstreamError::NotFound) => continue,
            Err(err) => return Err(err),
        };
        if series.labels.adult && !state.cfg.include_adult {
            continue;
        }
        let found = if volume.is_empty() {
            series
                .volumes
                .iter()
                .take(req.limit)
                .map(|v| volume_record(v, &series))
                .collect()
        } else {
            match wanted_volume(&series, &volume) {
                Some(slug) => one_book(state, &slug, Some(&series)).await?,
                None => Vec::new(),
            }
        };
        if found.is_empty() {
            continue;
        }
        if author_matches(&series.creators, req.author) {
            return Ok(found);
        }
        fallback.get_or_insert(found);
    }
    if let Some(found) = fallback {
        return Ok(found);
    }

    // No series answers to it: the query may be a volume's own subtitle ("Vampire Cheerleaders
    // Must Die!"), which only the book's title carries.
    let books = state.site.search_books(&title).await?;
    let best = books
        .iter()
        .filter(|post| shares_a_word(&decode_html(&post.title.rendered), &title))
        .find(|post| {
            volume.is_empty() || volume_number(&decode_html(&post.title.rendered)) == volume
        });
    match best {
        Some(post) => one_book(state, &post.slug, None).await,
        None => Ok(Vec::new()),
    }
}

/// The print edition of a volume before its digital-only twin.
fn wanted_volume(series: &SeriesPage, volume: &str) -> Option<String> {
    let mut candidates: Vec<_> = series
        .volumes
        .iter()
        .filter(|v| volume_number(&v.title) == volume)
        .collect();
    candidates.sort_by_key(|v| is_ebook(&v.title));
    candidates.first().map(|v| v.slug.clone())
}

/// One volume from its own page, which has the page count and the volume's own blurb.
async fn one_book(
    state: &AppState,
    slug: &str,
    series: Option<&SeriesPage>,
) -> Result<Vec<BookMetadata>, UpstreamError> {
    let book = match state.site.book(slug).await {
        Ok(book) => book,
        Err(UpstreamError::NotFound) => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let fetched;
    let series = match series {
        Some(series) => Some(series),
        None => {
            fetched = series_of(state, &book.series_slug).await?;
            fetched.as_ref()
        }
    };
    let adult = book.labels.adult || series.is_some_and(|s| s.labels.adult);
    if adult && !state.cfg.include_adult {
        return Ok(Vec::new());
    }
    Ok(vec![book_record(&book, series)])
}

/// The series page for its genres; a book without one, or whose series page is gone, keeps the
/// rest of its record.
async fn series_of(state: &AppState, slug: &str) -> Result<Option<SeriesPage>, UpstreamError> {
    if slug.is_empty() {
        return Ok(None);
    }
    match state.site.series(slug).await {
        Ok(series) => Ok(Some(series)),
        Err(UpstreamError::NotFound) => Ok(None),
        Err(err) => Err(err),
    }
}

fn is_novel(post: &Post) -> bool {
    post.class_list
        .iter()
        .any(|class| class == "tag-light-novels" || class == "tag-novel")
}

async fn lookup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Some(denied) = deny_unauthorized(&state, &headers) {
        return denied;
    }
    if !BOOK_ID.is_match(&id) {
        return error(StatusCode::NOT_FOUND, "Not found");
    }
    let found = tokio::time::timeout(REQUEST_TIMEOUT, one_book(&state, &id, None))
        .await
        .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));
    match found {
        Ok(mut found) if !found.is_empty() => Json(found.remove(0)).into_response(),
        Ok(_) | Err(UpstreamError::NotFound) => error(StatusCode::NOT_FOUND, "Not found"),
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
            eprintln!("[provider.{op}] [fail] error={message:?} - sevenseas request failed");
            error(
                StatusCode::BAD_GATEWAY,
                "sevenseasentertainment.com unavailable",
            )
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

    /// Answers like sevenseasentertainment.com from the captured fixtures.
    async fn fake_site(status: Arc<AtomicU16>) -> String {
        let series_search = |q: &HashMap<String, String>| match q.get("search").map(String::as_str)
        {
            Some("Berserk of Gluttony") => {
                include_str!("../testdata/series-search-berserk-of-gluttony.json")
            }
            Some("Manga Diary of a Male Porn Star") => {
                include_str!("../testdata/series-search-manga-diary-of-a-male-porn-star.json")
            }
            Some("Vampire Cheerleaders Must Die") => {
                include_str!("../testdata/series-search-vampire-cheerleaders-must-die.json")
            }
            _ => include_str!("../testdata/series-search-empty.json"),
        };
        let books_search = |q: &HashMap<String, String>| match q.get("search").map(String::as_str) {
            Some("Vampire Cheerleaders Must Die") => {
                include_str!("../testdata/books-search-vampire-cheerleaders-must-die.json")
            }
            _ => "[]",
        };
        let app = Router::new()
            .route(
                "/wp-json/wp/v2/series",
                get({
                    let status = status.clone();
                    move |Query(q): Query<HashMap<String, String>>| async move {
                        fixture(&status, series_search(&q))
                    }
                }),
            )
            .route(
                "/wp-json/wp/v2/books",
                get({
                    let status = status.clone();
                    move |Query(q): Query<HashMap<String, String>>| async move {
                        fixture(&status, books_search(&q))
                    }
                }),
            )
            .route(
                "/",
                get({
                    let status = status.clone();
                    move |Query(q): Query<HashMap<String, String>>| async move {
                        fixture(
                            &status,
                            if q.get("s").map(String::as_str) == Some("\"978-1-64827-208-0\"") {
                                include_str!("../testdata/isbn-search-978-1-64827-208-0.html")
                            } else {
                                include_str!("../testdata/isbn-search-none.html")
                            },
                        )
                    }
                }),
            )
            .route(
                "/series/{slug}/",
                get({
                    let status = status.clone();
                    move |Path(slug): Path<String>| async move {
                        match slug.as_str() {
                            "berserk-of-gluttony-manga" => fixture(
                                &status,
                                include_str!("../testdata/series-berserk-of-gluttony-manga.html"),
                            ),
                            "berserk-of-gluttony-light-novel" => fixture(
                                &status,
                                include_str!(
                                    "../testdata/series-berserk-of-gluttony-light-novel.html"
                                ),
                            ),
                            "manga-diary-of-a-male-porn-star" => fixture(
                                &status,
                                include_str!(
                                    "../testdata/series-manga-diary-of-a-male-porn-star.html"
                                ),
                            ),
                            _ => not_found(),
                        }
                    }
                }),
            )
            .route(
                "/books/{slug}/",
                get(move |Path(slug): Path<String>| async move {
                    match slug.as_str() {
                        "berserk-of-gluttony-manga-vol-2" => fixture(
                            &status,
                            include_str!("../testdata/book-berserk-of-gluttony-manga-vol-2.html"),
                        ),
                        "berserk-of-gluttony-light-novel-vol-2" => fixture(
                            &status,
                            include_str!(
                                "../testdata/book-berserk-of-gluttony-light-novel-vol-2.html"
                            ),
                        ),
                        "manga-diary-of-a-male-porn-star-vol-1" => fixture(
                            &status,
                            include_str!(
                                "../testdata/book-manga-diary-of-a-male-porn-star-vol-1.html"
                            ),
                        ),
                        "vampire-cheerleaders-must-die" => fixture(
                            &status,
                            include_str!("../testdata/book-vampire-cheerleaders-must-die.html"),
                        ),
                        // WordPress' guess for a slug it does not know.
                        "berserk-of-gluttony-manga-vol" => (
                            StatusCode::MOVED_PERMANENTLY,
                            [(header::LOCATION, "/books/berserk-of-gluttony-manga-vol-1/")],
                        )
                            .into_response(),
                        _ => not_found(),
                    }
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

    fn not_found() -> Response {
        (
            StatusCode::NOT_FOUND,
            "<html><body>Page not found</body></html>",
        )
            .into_response()
    }

    async fn serve(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    async fn provider_with(
        auth_token: Option<&str>,
        include_adult: bool,
    ) -> (String, Arc<AtomicU16>) {
        let status = Arc::new(AtomicU16::new(0));
        let upstream = fake_site(status.clone()).await;
        let cfg = Config {
            auth_token: auth_token.map(str::to_string),
            include_adult,
            max_concurrency: 1,
            min_interval: Duration::from_millis(500),
        };
        let client = Client::new(&upstream, "test", 1, Duration::ZERO);
        (serve(routes(Arc::new(cfg), Arc::new(client))).await, status)
    }

    async fn provider(auth_token: Option<&str>) -> (String, Arc<AtomicU16>) {
        provider_with(auth_token, true).await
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
                body["authenticationRequired"].as_bool(),
                body["color"].as_str()
            ),
            (Some("sevenseas"), Some(true), Some(false), Some("#f69534"))
        );
        assert_eq!(body["rateLimit"]["minIntervalMs"], 500);
        assert_eq!(body["mediaTypes"], json!(["book", "comic"]));
    }

    #[tokio::test]
    async fn search_lists_the_first_volumes_of_the_series() {
        let (base, _) = provider(None).await;
        let (code, body, _) = get_json(
            &format!("{base}/search?query=Berserk+of+Gluttony&limit=3"),
            None,
        )
        .await;
        assert_eq!(code, 200);
        let matches = body["matches"].as_array().unwrap();
        // Without a medium, the manga comes first: WordPress ranks it first.
        let ids: Vec<&str> = matches
            .iter()
            .map(|m| m["providerId"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            [
                "berserk-of-gluttony-manga-vol-1",
                "berserk-of-gluttony-manga-vol-2",
                "berserk-of-gluttony-manga-vol-3"
            ]
        );
        assert_eq!(matches[1]["isbn13"], "9781648272080");
        assert_eq!(matches[1]["series"][0]["sequence"], "2");
        assert_eq!(matches[1]["mediaType"], "comic");
    }

    #[tokio::test]
    async fn search_takes_the_asked_for_volume_and_medium() {
        let (base, _) = provider(None).await;
        let (code, body, _) = get_json(
            &format!("{base}/search?query=Berserk+of+Gluttony+Vol.+2&mediaType=book"),
            None,
        )
        .await;
        assert_eq!(code, 200);
        let matches = body["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(
            matches[0]["providerId"],
            "berserk-of-gluttony-light-novel-vol-2"
        );
        assert_eq!(
            (
                matches[0]["mediaType"].as_str(),
                matches[0]["pages"].as_u64()
            ),
            (Some("book"), Some(320))
        );

        let (_, body, _) = get_json(
            &format!("{base}/search?query=Berserk+of+Gluttony+v02&mediaType=comic"),
            None,
        )
        .await;
        assert_eq!(
            body["matches"][0]["providerId"],
            "berserk-of-gluttony-manga-vol-2"
        );
        assert_eq!(body["matches"][0]["pages"], 180);
    }

    #[tokio::test]
    async fn search_by_isbn() {
        let (base, _) = provider(None).await;
        for url in [
            format!("{base}/search?isbn=978-1-64827-208-0"),
            format!("{base}/search?query=9781648272080"),
            format!("{base}/search?query=anything&isbn=1648272088"),
        ] {
            let (code, body, _) = get_json(&url, None).await;
            assert_eq!(code, 200, "{url}");
            assert_eq!(
                body["matches"][0]["providerId"], "berserk-of-gluttony-manga-vol-2",
                "{url}"
            );
            assert_eq!(body["matches"][0]["genres"], json!(["Fantasy"]));
        }
        let (code, body, _) = get_json(&format!("{base}/search?isbn=9781648276071"), None).await;
        assert_eq!(
            (code, body["matches"].as_array().map(Vec::len)),
            (200, Some(0))
        );
    }

    #[tokio::test]
    async fn search_falls_back_to_a_volume_subtitle() {
        let (base, _) = provider(None).await;
        let (code, body, _) = get_json(
            &format!("{base}/search?query=Vampire+Cheerleaders+Must+Die"),
            None,
        )
        .await;
        assert_eq!(code, 200);
        assert_eq!(
            body["matches"][0]["providerId"],
            "vampire-cheerleaders-must-die"
        );
        assert_eq!(body["matches"][0]["series"][0]["sequence"], "3");
    }

    #[tokio::test]
    async fn adult_titles_are_marked_and_can_be_left_out() {
        let (base, _) = provider(None).await;
        let (_, body, _) = get_json(
            &format!("{base}/search?query=Manga+Diary+of+a+Male+Porn+Star"),
            None,
        )
        .await;
        assert_eq!(
            body["matches"][0]["providerId"],
            "manga-diary-of-a-male-porn-star-vol-1"
        );
        assert_eq!(body["matches"][0]["genres"], json!(["Comedy", "Adult"]));
        let (_, body, _) = get_json(
            &format!("{base}/book/manga-diary-of-a-male-porn-star-vol-1"),
            None,
        )
        .await;
        assert_eq!(body["tags"], json!(["Ghost Ship", "Mature"]));

        let (base, _) = provider_with(None, false).await;
        let (code, body, _) = get_json(
            &format!("{base}/search?query=Manga+Diary+of+a+Male+Porn+Star"),
            None,
        )
        .await;
        assert_eq!(
            (code, body["matches"].as_array().map(Vec::len)),
            (200, Some(0))
        );
        let (code, _, _) = get_json(
            &format!("{base}/book/manga-diary-of-a-male-porn-star-vol-1"),
            None,
        )
        .await;
        assert_eq!(code, 404);
    }

    #[tokio::test]
    async fn search_answers_empty_and_refuses_no_query() {
        let (base, _) = provider(None).await;
        let (code, body, _) = get_json(&format!("{base}/search?query=nothing"), None).await;
        assert_eq!(code, 200);
        assert_eq!(body, json!({ "matches": [] }));
        let (code, body, _) = get_json(
            &format!("{base}/search?query=Berserk+of+Gluttony&mediaType=audiobook"),
            None,
        )
        .await;
        assert_eq!(
            (code, body["matches"].as_array().map(Vec::len)),
            (200, Some(0))
        );
        let (code, _, _) = get_json(&format!("{base}/search"), None).await;
        assert_eq!(code, 400);
        let (code, _, _) = get_json(&format!("{base}/search?query=+"), None).await;
        assert_eq!(code, 400);
    }

    #[tokio::test]
    async fn lookup_and_404() {
        let (base, _) = provider(None).await;
        let (code, body, _) = get_json(
            &format!("{base}/book/berserk-of-gluttony-manga-vol-2"),
            None,
        )
        .await;
        assert_eq!(code, 200);
        assert_eq!(
            (
                body["providerId"].as_str(),
                body["title"].as_str(),
                body["isbn13"].as_str(),
                body["publishedDate"].as_str()
            ),
            (
                Some("berserk-of-gluttony-manga-vol-2"),
                Some("Berserk of Gluttony (Manga) Vol. 2"),
                Some("9781648272080"),
                Some("2021-05-25")
            )
        );
        assert_eq!(body["genres"], json!(["Fantasy"]));
        for id in [
            "conformance-unknown-id",
            "berserk-of-gluttony-manga-vol",
            "Berserk",
            "..",
            "-x",
            &"a".repeat(201),
        ] {
            let (code, _, _) = get_json(&format!("{base}/book/{id}"), None).await;
            assert_eq!(code, 404, "lookup {id}");
        }
    }

    #[tokio::test]
    async fn upstream_throttle_and_failure() {
        let (base, status) = provider(None).await;
        status.store(429, Ordering::SeqCst);
        let (code, _, headers) =
            get_json(&format!("{base}/search?query=Berserk+of+Gluttony"), None).await;
        assert_eq!(
            (
                code,
                headers.get("retry-after").and_then(|v| v.to_str().ok())
            ),
            (429, Some("42"))
        );
        status.store(503, Ordering::SeqCst);
        let (code, _, _) = get_json(
            &format!("{base}/book/berserk-of-gluttony-manga-vol-2"),
            None,
        )
        .await;
        assert_eq!(code, 502);
        let (code, _, _) = get_json(&format!("{base}/search?isbn=9781648272080"), None).await;
        assert_eq!(code, 502);
        let (code, _, _) =
            get_json(&format!("{base}/search?query=Berserk+of+Gluttony"), None).await;
        assert_eq!(code, 502);
    }

    #[tokio::test]
    async fn auth_token() {
        let (base, _) = provider(Some("Bearer s3cret")).await;
        let url = format!("{base}/search?query=Berserk+of+Gluttony");
        assert_eq!(get_json(&url, None).await.0, 401);
        assert_eq!(get_json(&url, Some("Bearer wrong")).await.0, 401);
        assert_eq!(get_json(&url, Some("Bearer s3cret")).await.0, 200);
        assert_eq!(
            get_json(
                &format!("{base}/book/berserk-of-gluttony-manga-vol-2"),
                None
            )
            .await
            .0,
            401
        );
        assert_eq!(
            get_json(&format!("{base}/provider/info"), None).await.0,
            200
        );
    }

    #[tokio::test]
    async fn gate_turns_a_long_queue_into_a_429() {
        let client = Client::new("http://127.0.0.1:9", "test", 1, Duration::from_secs(10));
        client.push_back(Duration::from_secs(20));
        assert!(matches!(
            client.series("x").await,
            Err(UpstreamError::RateLimited { .. })
        ));
    }
}
