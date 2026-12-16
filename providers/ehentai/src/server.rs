use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use regex::Regex;
use serde_json::json;

use crate::ehentai::{
    Client, Gallery, GalleryRef, UpstreamError, BOOK_CATEGORIES_EXCLUDED, NON_H_ONLY_EXCLUDED,
};
use crate::mapping::{
    clean_title, gallery_language, is_adult, known_language_code, language_code, map_gallery,
    squash, words, BookMetadata,
};
use crate::{Config, VERSION};

const DEFAULT_LIMIT: usize = 5;
const MAX_LIMIT: usize = 20;
/// A search is up to three upstream requests 1.5 seconds apart, plus any queue in front of it.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// `<gid>_<token>`: a gallery id of up to 10 digits and its 10-character token.
const MAX_ID_LENGTH: usize = 21;
static BOOK_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([0-9]{1,10})_([0-9a-f]{10})$").expect("valid id pattern"));
/// A gallery address pasted as the query: `https://e-hentai.org/g/2524726/c02c4f3d91/`.
static GALLERY_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:e-hentai|exhentai)\.org/g/([0-9]{1,10})/([0-9a-f]{10})").expect("valid")
});
static BRACKETED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\[(]([^\[\]()]*)[\])]").expect("valid"));

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
    eh: Arc<Client>,
}

pub fn routes(cfg: Arc<Config>, eh: Arc<Client>) -> Router {
    Router::new()
        .route("/provider/info", get(info))
        .route("/search", get(search))
        .route("/book/{id}", get(lookup))
        .layer(middleware::from_fn(log_requests))
        .with_state(AppState { cfg, eh })
}

async fn info(State(state): State<AppState>) -> Response {
    Json(json!({
        "name": "E-Hentai",
        "version": VERSION,
        "avatarUrl": "https://e-hentai.org/favicon.ico",
        "specVersion": "1",
        "authenticationRequired": state.cfg.auth_token.is_some(),
        // Proposed extensions.
        "key": "ehentai",
        "mediaTypes": ["comic"],
        "lookup": true,
        "supportedFields": [
            "title", "cover", "authors", "publisher", "publishedYear", "language", "pageCount",
            "communityRating", "genres"
        ],
        "searchParams": ["query", "author", "language", "limit", "mediaType"],
        "idMaxLength": MAX_ID_LENGTH,
        // No `bookUrlTemplate`: the page address holds the gid and the token in two path segments.
        // Every record carries it as `url`.
        "coverShape": "portrait",
        // The dark red of E-Hentai's own stylesheet.
        "color": "#5c0d12",
        "rateLimit": {
            "maxConcurrency": 1,
            "minIntervalMs": state.cfg.interval.as_millis() as u64,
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
    let limit = param("limit")
        .parse::<usize>()
        .map_or(DEFAULT_LIMIT, |n| n.clamp(1, MAX_LIMIT));

    let answer = tokio::time::timeout(REQUEST_TIMEOUT, async {
        if let Some(c) = GALLERY_URL.captures(query) {
            let wanted = GalleryRef {
                gid: c[1].parse().unwrap_or_default(),
                token: c[2].to_string(),
            };
            let found = state.eh.gdata(&[wanted]).await?;
            return Ok(found
                .iter()
                .filter(|g| g.error.is_none() && allowed(&state, g))
                .map(|g| map_gallery(g, &state.cfg.site_base))
                .collect());
        }
        search_by_text(&state, query, param("author"), param("language"), limit).await
    })
    .await
    .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));

    match answer {
        Ok(matches) => Json(json!({ "matches": matches })).into_response(),
        Err(err) => upstream_error("search", err),
    }
}

async fn search_by_text(
    state: &AppState,
    query: &str,
    author: &str,
    language: &str,
    limit: usize,
) -> Result<Vec<BookMetadata>, UpstreamError> {
    let terms = search_terms(query);
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let cats = if state.cfg.exclude_adult {
        NON_H_ONLY_EXCLUDED
    } else {
        BOOK_CATEGORIES_EXCLUDED
    };
    let author_terms = search_words(author);
    let mut hits = if author_terms.is_empty() {
        Vec::new()
    } else {
        state
            .eh
            .search(&format!("{terms} {author_terms}"), cats)
            .await?
    };
    if hits.is_empty() {
        // The author may be spelled otherwise than E-Hentai tags them ("Shindo L" for "shindol");
        // the title alone still finds the gallery.
        hits = state.eh.search(&terms, cats).await?;
    }

    let galleries = state.eh.gdata(&hits).await?;
    let wanted_language = query_language(query, language);
    let query_words = words(&clean_title(query, |_| true).0);
    let author_key = squash(author);

    // Sorted by: the asked-for author's first, then the asked-for language, then the most title
    // words in common, then E-Hentai's own order, newest first.
    let mut ranked: Vec<_> = galleries
        .iter()
        .filter(|g| g.error.is_none() && !g.expunged && allowed(state, g))
        .enumerate()
        .map(|(index, g)| {
            let by_author = !author_key.is_empty()
                && g.tags.iter().any(|tag| {
                    tag.split_once(':').is_some_and(|(ns, name)| {
                        (ns == "artist" || ns == "group") && squash(name) == author_key
                    })
                });
            let in_language = wanted_language.is_some() && gallery_language(g) == wanted_language;
            // Thousandths are plenty to order 25 galleries and keep the key totally ordered.
            let score = (title_score(&query_words, g) * 1000.0).round() as u32;
            ((!by_author, !in_language, Reverse(score), index), g)
        })
        .collect();
    ranked.sort_by_key(|(key, _)| *key);
    Ok(ranked
        .into_iter()
        .take(limit)
        .map(|(_, g)| map_gallery(g, &state.cfg.site_base))
        .collect())
}

/// How much of the query's title and the gallery's agree, as shared words over all words.
fn title_score(query_words: &HashSet<String>, g: &Gallery) -> f64 {
    let title = html_escape::decode_html_entities(&g.title);
    let gallery_words = words(&clean_title(&title, |_| true).0);
    let union = query_words.union(&gallery_words).count();
    if union == 0 {
        return 0.0;
    }
    query_words.intersection(&gallery_words).count() as f64 / union as f64
}

/// What to send as `f_search`. A query is often a file name in E-Hentai's own convention:
/// `(C101) [Circle (Artist)] Title (Parody) [English] [Translator]`. The event, credits and notes
/// would rule out every other release of the same work, so only the title is searched.
fn search_terms(query: &str) -> String {
    let (title, _) = clean_title(query, |_| true);
    let title = title.split(" | ").next().unwrap_or_default();
    let terms = search_words(title);
    if terms.is_empty() {
        search_words(query)
    } else {
        terms
    }
}

/// Words only. E-Hentai's search reads `-word` as "not", `word:x` as a tag and quotes as a phrase,
/// so punctuation is dropped rather than passed on.
fn search_words(text: &str) -> String {
    text.split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .map(|w| w.trim_matches('\''))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The language to put first: the client's, else one the file name names ("[English]").
fn query_language(query: &str, requested: &str) -> Option<&'static str> {
    let requested = requested.trim().to_lowercase();
    let primary = requested.split(['-', '_']).next().unwrap_or_default();
    if let Some(code) = known_language_code(primary) {
        return Some(code);
    }
    BRACKETED
        .captures_iter(query)
        .find_map(|c| c[1].split_whitespace().next().and_then(language_code))
}

fn allowed(state: &AppState, g: &Gallery) -> bool {
    !(state.cfg.exclude_adult && is_adult(g))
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
    let Ok(gid) = captures[1].parse::<u64>() else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };
    let wanted = GalleryRef {
        gid,
        token: captures[2].to_string(),
    };
    let result = tokio::time::timeout(REQUEST_TIMEOUT, state.eh.gdata(&[wanted]))
        .await
        .unwrap_or_else(|_| Err(UpstreamError::Failed("timed out".into())));

    match result {
        Ok(found) => match found.first() {
            Some(g) if g.error.is_none() && g.gid == gid && allowed(&state, g) => {
                Json(map_gallery(g, &state.cfg.site_base)).into_response()
            }
            _ => error(StatusCode::NOT_FOUND, "Not found"),
        },
        Err(UpstreamError::NotFound) => error(StatusCode::NOT_FOUND, "Not found"),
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
            eprintln!(
                "[provider.{op}] [throttled] retryAfter={retry_after_seconds} - E-Hentai is limiting this provider"
            );
            let mut res = error(
                StatusCode::TOO_MANY_REQUESTS,
                "E-Hentai is rate limiting this provider",
            );
            res.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(retry_after_seconds));
            res
        }
        UpstreamError::NotFound => error(StatusCode::NOT_FOUND, "Not found"),
        UpstreamError::Failed(message) => {
            eprintln!("[provider.{op}] [fail] error={message:?} - E-Hentai request failed");
            error(StatusCode::BAD_GATEWAY, "E-Hentai is unavailable")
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

async fn log_requests(req: Request, next: Next) -> Response {
    let (method, path, started) = (
        req.method().clone(),
        req.uri().path().to_string(),
        Instant::now(),
    );
    let res = next.run(req).await;
    eprintln!(
        "[request] [end] method={method} path={path} status={} durationMs={}",
        res.status().as_u16(),
        started.elapsed().as_millis()
    );
    res
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU16, Ordering};
    use std::sync::Mutex;

    use axum::routing::post;
    use serde_json::Value;

    use super::*;

    const SITE: &str = "https://e-hentai.org";
    const BAN_PAGE: &str = "Your IP address has been temporarily banned for excessive pageloads \
        which indicates that you are using automated mirroring/harvesting software. The ban \
        expires in 1 hour, 2 minutes and 3 seconds";

    /// Answers like e-hentai.org and its API from the captured fixtures, records every search it
    /// was sent, and can be told to fail: any status code, or 1 for the ban page.
    #[derive(Default)]
    struct Fake {
        searches: Mutex<Vec<HashMap<String, String>>>,
        api_calls: Mutex<usize>,
        fail: AtomicU16,
        api_error: Mutex<bool>,
    }

    impl Fake {
        fn failure(&self) -> Option<Response> {
            match self.fail.load(Ordering::SeqCst) {
                0 => None,
                1 => Some((StatusCode::OK, BAN_PAGE).into_response()),
                429 => Some(
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        [(header::RETRY_AFTER, "42")],
                        "",
                    )
                        .into_response(),
                ),
                code => Some(StatusCode::from_u16(code).unwrap().into_response()),
            }
        }
    }

    fn fixture_galleries() -> Vec<Value> {
        let mut all = Vec::new();
        for fixture in [
            include_str!("../testdata/gdata-onna-yuusha-no-tabi.json"),
            include_str!("../testdata/gdata-yoki-tsuma.json"),
        ] {
            let body: Value = serde_json::from_str(fixture).unwrap();
            all.extend(body["gmetadata"].as_array().unwrap().iter().cloned());
        }
        all
    }

    async fn fake_ehentai(fake: Arc<Fake>) -> String {
        let search_fake = fake.clone();
        let app = Router::new()
            .route(
                "/",
                get(move |Query(q): Query<HashMap<String, String>>| {
                    let fake = search_fake.clone();
                    async move {
                        fake.searches.lock().unwrap().push(q.clone());
                        if let Some(res) = fake.failure() {
                            return res;
                        }
                        let terms = q
                            .get("f_search")
                            .cloned()
                            .unwrap_or_default()
                            .to_lowercase();
                        let page = if terms.contains("onna") && !terms.contains("nobody") {
                            include_str!("../testdata/search-onna-yuusha-no-tabi.html")
                        } else {
                            include_str!("../testdata/search-no-hits.html")
                        };
                        (StatusCode::OK, page).into_response()
                    }
                }),
            )
            .route(
                "/api.php",
                post(move |body: String| {
                    let fake = fake.clone();
                    async move {
                        *fake.api_calls.lock().unwrap() += 1;
                        if let Some(res) = fake.failure() {
                            return res;
                        }
                        if *fake.api_error.lock().unwrap() {
                            return (StatusCode::OK, r#"{"error":"Invalid JSON Request"}"#)
                                .into_response();
                        }
                        let request: Value = serde_json::from_str(&body).unwrap();
                        assert_eq!(request["method"], "gdata");
                        assert_eq!(request["namespace"], 1);
                        let known = fixture_galleries();
                        let answer: Vec<Value> = request["gidlist"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|pair| {
                                known
                                    .iter()
                                    .find(|g| g["gid"] == pair[0] && g["token"] == pair[1])
                                    .cloned()
                                    .unwrap_or_else(|| {
                                        json!({
                                            "gid": pair[0],
                                            "error": "Key missing, or incorrect key provided."
                                        })
                                    })
                            })
                            .collect();
                        (StatusCode::OK, json!({ "gmetadata": answer }).to_string()).into_response()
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

    async fn provider_with(fake: Arc<Fake>, token: Option<&str>, exclude_adult: bool) -> String {
        let upstream = fake_ehentai(fake).await;
        let cfg = Config {
            site_base: SITE.into(),
            auth_token: token.map(str::to_string),
            exclude_adult,
            interval: Duration::from_millis(1500),
        };
        let client = Client::new(
            &upstream,
            &format!("{upstream}/api.php"),
            "test",
            Duration::ZERO,
        );
        serve(routes(Arc::new(cfg), Arc::new(client))).await
    }

    async fn provider(fake: Arc<Fake>) -> String {
        provider_with(fake, None, false).await
    }

    async fn call(base: &str, path: &str, auth: Option<&str>) -> (u16, Value, HeaderMap) {
        let mut req = reqwest::Client::new().get(format!("{base}{path}"));
        if let Some(auth) = auth {
            req = req.header("Authorization", auth);
        }
        let res = req.send().await.unwrap();
        let (status, headers) = (res.status().as_u16(), res.headers().clone());
        let body = serde_json::from_slice(&res.bytes().await.unwrap()).unwrap_or(Value::Null);
        (status, body, headers)
    }

    fn ids(body: &Value) -> Vec<&str> {
        body["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["providerId"].as_str().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn search_by_file_name_finds_that_release_first() {
        let fake = Arc::new(Fake::default());
        let base = provider(fake.clone()).await;
        let query = "[DA HOOTCH (ShindoL)] Onna Yuusha no Tabi 5 Yoru no Machi no Onna Boukensha (Dragon Quest III) [English]";
        let (status, body, _) =
            call(&base, &format!("/search?query={}", urlencode(query)), None).await;
        assert_eq!(status, 200);
        assert_eq!(ids(&body).len(), DEFAULT_LIMIT);
        assert_eq!(ids(&body)[0], "2524726_c02c4f3d91");
        let first = &body["matches"][0];
        assert_eq!(
            first["title"],
            "Onna Yuusha no Tabi 5 Yoru no Machi no Onna Boukensha"
        );
        assert_eq!(first["authors"], json!(["ShindoL"]));
        assert_eq!(first["url"], "https://e-hentai.org/g/2524726/c02c4f3d91/");
        // Only the title is searched, in the book categories.
        let searches = fake.searches.lock().unwrap();
        assert_eq!(searches.len(), 1);
        assert_eq!(
            searches[0]["f_search"],
            "Onna Yuusha no Tabi 5 Yoru no Machi no Onna Boukensha"
        );
        assert_eq!(searches[0]["f_cats"], "753");
    }

    #[tokio::test]
    async fn search_puts_the_asked_for_language_first() {
        let base = provider(Arc::new(Fake::default())).await;
        let (_, body, _) = call(
            &base,
            "/search?query=Onna+Yuusha+no+Tabi+5+Injoku+no+Pyramid&language=ko&limit=20",
            None,
        )
        .await;
        let ids = ids(&body);
        assert_eq!(ids.len(), 18);
        assert_eq!(ids[0], "2638119_b04b0ecb87");
    }

    #[tokio::test]
    async fn search_puts_the_asked_for_author_first() {
        let base = provider(Arc::new(Fake::default())).await;
        let (_, body, _) = call(&base, "/search?query=Onna+Yuusha+no+Tabi&author=hato", None).await;
        assert_eq!(ids(&body)[0], "1104015_42976e07ea");
    }

    #[tokio::test]
    async fn search_retries_without_an_author_e_hentai_does_not_know() {
        let fake = Arc::new(Fake::default());
        let base = provider(fake.clone()).await;
        let (status, body, _) = call(
            &base,
            "/search?query=Onna+Yuusha+no+Tabi&author=Nobody",
            None,
        )
        .await;
        assert_eq!((status, ids(&body).len()), (200, DEFAULT_LIMIT));
        let searches = fake.searches.lock().unwrap();
        let sent: Vec<&str> = searches.iter().map(|q| q["f_search"].as_str()).collect();
        assert_eq!(sent, ["Onna Yuusha no Tabi Nobody", "Onna Yuusha no Tabi"]);
    }

    #[tokio::test]
    async fn search_with_nothing_found_is_an_empty_list() {
        let fake = Arc::new(Fake::default());
        let base = provider(fake.clone()).await;
        let (status, body, _) = call(&base, "/search?query=Dune", None).await;
        assert_eq!((status, body), (200, json!({ "matches": [] })));
        // Nothing found, nothing to ask the API for.
        assert_eq!(*fake.api_calls.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn search_requires_a_query_and_has_no_audiobooks() {
        let fake = Arc::new(Fake::default());
        let base = provider(fake.clone()).await;
        assert_eq!(call(&base, "/search", None).await.0, 400);
        assert_eq!(call(&base, "/search?query=+", None).await.0, 400);
        let (status, body, _) = call(&base, "/search?query=Onna&mediaType=audiobook", None).await;
        assert_eq!((status, body), (200, json!({ "matches": [] })));
        assert!(fake.searches.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn search_by_gallery_address_looks_it_up() {
        let fake = Arc::new(Fake::default());
        let base = provider(fake.clone()).await;
        let (_, body, _) = call(
            &base,
            "/search?query=https%3A%2F%2Fe-hentai.org%2Fg%2F4227109%2F6c89ff5eb9%2F",
            None,
        )
        .await;
        assert_eq!(ids(&body), ["4227109_6c89ff5eb9"]);
        assert!(fake.searches.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn lookup() {
        let base = provider(Arc::new(Fake::default())).await;
        let (status, book, _) = call(&base, "/book/2524726_c02c4f3d91", None).await;
        assert_eq!(status, 200);
        assert_eq!(book["providerId"], "2524726_c02c4f3d91");
        assert_eq!(book["pages"], 33);
        assert_eq!(book["languageCode"], "en");
        assert_eq!(book["publisher"], "DA HOOTCH");
        assert_eq!(book["mediaType"], "comic");
        for missing in [
            "/book/2524726_0000000000",
            "/book/999_c02c4f3d91",
            "/book/2524726",
            "/book/abc",
            "/book/conformance-unknown-id",
        ] {
            assert_eq!(call(&base, missing, None).await.0, 404, "{missing}");
        }
    }

    #[tokio::test]
    async fn adult_galleries_can_be_left_out() {
        let fake = Arc::new(Fake::default());
        let base = provider_with(fake.clone(), None, true).await;
        let (_, body, _) = call(&base, "/search?query=Onna+Yuusha+no+Tabi", None).await;
        // Every gallery in the fixture is a Doujinshi, so none is left.
        assert_eq!(body, json!({ "matches": [] }));
        assert_eq!(fake.searches.lock().unwrap()[0]["f_cats"], "767");
        assert_eq!(call(&base, "/book/2524726_c02c4f3d91", None).await.0, 404);
    }

    #[tokio::test]
    async fn upstream_rate_limit_is_passed_on() {
        let fake = Arc::new(Fake::default());
        fake.fail.store(429, Ordering::SeqCst);
        let base = provider(fake).await;
        let (status, _, headers) = call(&base, "/search?query=Onna", None).await;
        assert_eq!(
            (
                status,
                headers.get("retry-after").and_then(|v| v.to_str().ok())
            ),
            (429, Some("42"))
        );
        assert_eq!(call(&base, "/book/2524726_c02c4f3d91", None).await.0, 429);
    }

    #[tokio::test]
    async fn ban_page_is_a_rate_limit() {
        let fake = Arc::new(Fake::default());
        fake.fail.store(1, Ordering::SeqCst);
        let base = provider(fake).await;
        for path in ["/search?query=Onna", "/book/2524726_c02c4f3d91"] {
            let (status, _, headers) = call(&base, path, None).await;
            assert_eq!(
                (
                    status,
                    headers.get("retry-after").and_then(|v| v.to_str().ok())
                ),
                (429, Some("3723")),
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn upstream_failure_is_a_bad_gateway() {
        let fake = Arc::new(Fake::default());
        fake.fail.store(500, Ordering::SeqCst);
        let base = provider(fake.clone()).await;
        assert_eq!(call(&base, "/search?query=Onna", None).await.0, 502);
        assert_eq!(call(&base, "/book/2524726_c02c4f3d91", None).await.0, 502);

        fake.fail.store(0, Ordering::SeqCst);
        *fake.api_error.lock().unwrap() = true;
        assert_eq!(call(&base, "/search?query=Onna", None).await.0, 502);
        assert_eq!(call(&base, "/book/2524726_c02c4f3d91", None).await.0, 502);
    }

    #[tokio::test]
    async fn auth_token_and_info() {
        let base = provider_with(Arc::new(Fake::default()), Some("Bearer s3cret"), false).await;
        assert_eq!(call(&base, "/book/2524726_c02c4f3d91", None).await.0, 401);
        assert_eq!(
            call(&base, "/search?query=Onna", Some("Bearer nope"))
                .await
                .0,
            401
        );
        assert_eq!(
            call(&base, "/book/2524726_c02c4f3d91", Some("Bearer s3cret"))
                .await
                .0,
            200
        );
        let (status, info, _) = call(&base, "/provider/info", None).await;
        assert_eq!(status, 200);
        assert_eq!(info["authenticationRequired"], true);
        assert_eq!(info["key"], "ehentai");
        assert_eq!(info["version"], VERSION);
        assert_eq!(info["mediaTypes"], json!(["comic"]));
        assert_eq!(info["color"], "#5c0d12");
        assert_eq!(
            info["rateLimit"],
            json!({ "maxConcurrency": 1, "minIntervalMs": 1500 })
        );
    }

    #[test]
    fn search_terms_keep_only_the_title() {
        assert_eq!(
            search_terms(
                "(C94) [DA HOOTCH (ShindoL)] Raku 20 (Fate/Grand Order) [English] =P666HF="
            ),
            "Raku 20"
        );
        assert_eq!(search_terms("Namaiki | Cheeky"), "Namaiki");
        assert_eq!(search_terms("-x- tag:y \"quoted\""), "x tag y quoted");
        assert_eq!(search_terms("[Only Brackets]"), "Only Brackets");
        assert_eq!(
            query_language("Raku 20 [English] [Digital]", ""),
            Some("en")
        );
        assert_eq!(query_language("Raku 20 [English]", "ko-KR"), Some("ko"));
        assert_eq!(query_language("Raku 20", "xx"), None);
    }

    fn urlencode(s: &str) -> String {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect()
    }
}
