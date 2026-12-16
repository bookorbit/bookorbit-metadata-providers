use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{Semaphore, SemaphorePermit};

const MAX_BODY_BYTES: usize = 4 << 20;

/// Longer than this in the queue and the caller is told to come back later instead.
const MAX_QUEUE_WAIT: Duration = Duration::from_secs(15);

/// The API answers at most 25 galleries a request.
pub const MAX_GDATA: usize = 25;

/// When the ban page names no duration, the caller is asked to wait an hour, E-Hentai's usual ban.
const DEFAULT_BAN_SECONDS: u64 = 60 * 60;

/// Categories the search leaves out, as E-Hentai's `f_cats` bitmask of excluded categories.
/// Searches cover Doujinshi (2), Manga (4), Artist CG (8) and Non-H (256): the categories that hold
/// books. Misc, Game CG, Image Set, Cosplay, Asian Porn and Western are excluded.
pub const BOOK_CATEGORIES_EXCLUDED: u32 = 1023 - (2 + 4 + 8 + 256);
/// The same with only Non-H, E-Hentai's category for galleries with no sexual content.
pub const NON_H_ONLY_EXCLUDED: u32 = 1023 - 256;

#[derive(Debug)]
pub enum UpstreamError {
    NotFound,
    RateLimited { retry_after_seconds: u64 },
    Failed(String),
}

/// A gallery's id and token, as in its address `/g/{gid}/{token}/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GalleryRef {
    pub gid: u64,
    pub token: String,
}

/// One entry of the API's `gmetadata` list. An unknown gallery or a wrong token comes back as an
/// entry with only `gid` and `error`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Gallery {
    pub gid: u64,
    pub token: String,
    pub title: String,
    pub title_jpn: String,
    pub category: String,
    pub thumb: String,
    /// UNIX time of the upload, as a string.
    pub posted: String,
    pub filecount: String,
    pub expunged: bool,
    pub rating: String,
    /// `namespace:tag`, since the request asks for namespaces.
    pub tags: Vec<String>,
    pub error: Option<String>,
}

#[derive(Deserialize)]
struct GdataBody {
    #[serde(default)]
    gmetadata: Vec<Gallery>,
    error: Option<String>,
}

pub struct Client {
    site: String,
    api: String,
    http: reqwest::Client,
    pacer: Pacer,
}

impl Client {
    /// `site` is the gallery site (`https://e-hentai.org`), `api` the API's full address.
    pub fn new(site: &str, api: &str, user_agent: &str, interval: Duration) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::limited(3))
            .user_agent(user_agent)
            .build()
            .expect("could not build the HTTP client");
        Self {
            site: site.trim_end_matches('/').to_string(),
            api: api.to_string(),
            http,
            pacer: Pacer::new(interval),
        }
    }

    /// The galleries a search lists, in E-Hentai's order (newest first), first page only.
    pub async fn search(
        &self,
        terms: &str,
        excluded_categories: u32,
    ) -> Result<Vec<GalleryRef>, UpstreamError> {
        let cats = excluded_categories.to_string();
        let req = self
            .http
            .get(format!("{}/", self.site))
            .query(&[("f_cats", cats.as_str()), ("f_search", terms)]);
        let page = self.send(req).await?;
        parse_search(&page)
    }

    /// Metadata for up to 25 galleries, in the order asked.
    pub async fn gdata(&self, galleries: &[GalleryRef]) -> Result<Vec<Gallery>, UpstreamError> {
        if galleries.is_empty() {
            return Ok(Vec::new());
        }
        let list: Vec<_> = galleries
            .iter()
            .take(MAX_GDATA)
            .map(|g| json!([g.gid, g.token]))
            .collect();
        let body = json!({ "method": "gdata", "gidlist": list, "namespace": 1 });
        let req = self
            .http
            .post(&self.api)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .body(body.to_string());
        let text = self.send(req).await?;
        let parsed: GdataBody = serde_json::from_str(&text).map_err(|error| {
            UpstreamError::Failed(format!("E-Hentai API answer unreadable: {error}"))
        })?;
        if let Some(error) = parsed.error {
            return Err(UpstreamError::Failed(format!("E-Hentai API: {error}")));
        }
        Ok(parsed.gmetadata)
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Result<String, UpstreamError> {
        let _permit = self.pacer.wait().await?;
        let failed = |error: reqwest::Error| UpstreamError::Failed(error_chain(&error));
        let mut res = req.send().await.map_err(failed)?;
        let status = res.status().as_u16();
        let retry_after = res
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|seconds| *seconds > 0);

        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(failed)? {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(UpstreamError::Failed("E-Hentai answer too large".into()));
            }
            body.extend_from_slice(&chunk);
        }
        let text = String::from_utf8_lossy(&body).into_owned();

        // The ban page arrives with any status, often 200, so it is looked for first.
        if let Some(seconds) = ban_seconds(&text) {
            return Err(UpstreamError::RateLimited {
                retry_after_seconds: seconds,
            });
        }
        match status {
            200..=299 => Ok(text),
            404 => Err(UpstreamError::NotFound),
            429 | 509 => Err(UpstreamError::RateLimited {
                retry_after_seconds: retry_after.unwrap_or(60),
            }),
            status => Err(UpstreamError::Failed(format!("E-Hentai answered {status}"))),
        }
    }
}

/// The error with its causes, since reqwest's own message stops at "error sending request".
fn error_chain(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

static GALLERY_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/g/([0-9]{1,10})/([0-9a-f]{10})/").expect("valid pattern"));

/// Reads the galleries off a search page. The result table is `table.itg` in every display mode;
/// a page with neither that table nor E-Hentai's "No hits found" is not a search page, and is an
/// error rather than an empty answer.
pub fn parse_search(page: &str) -> Result<Vec<GalleryRef>, UpstreamError> {
    let Some(start) = page.find("class=\"itg") else {
        if page.contains("No hits found") {
            return Ok(Vec::new());
        }
        return Err(UpstreamError::Failed(
            "E-Hentai answered a page that is not a search result".into(),
        ));
    };
    let table = &page[start..];
    let table = &table[..table.find("</table>").unwrap_or(table.len())];
    let mut found: Vec<GalleryRef> = Vec::new();
    for captures in GALLERY_LINK.captures_iter(table) {
        let Ok(gid) = captures[1].parse::<u64>() else {
            continue;
        };
        if !found.iter().any(|g| g.gid == gid) {
            found.push(GalleryRef {
                gid,
                token: captures[2].to_string(),
            });
        }
    }
    Ok(found)
}

static BAN_EXPIRES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)ban expires in ((?:\d+\s+(?:days?|hours?|minutes?|seconds?)(?:,|\s|and)*)+)")
        .expect("valid pattern")
});
static BAN_PART: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(\d+)\s+(day|hour|minute|second)").expect("valid pattern"));

/// E-Hentai answers a client that loads too fast with a plain page: "Your IP address has been
/// temporarily banned for excessive pageloads ... The ban expires in 59 minutes and 48 seconds".
/// Returns how long the ban lasts, or `None` when the text is not that page.
pub fn ban_seconds(text: &str) -> Option<u64> {
    // A real page is large; the ban page is a few hundred bytes. Checking only short answers keeps
    // a gallery titled "temporarily banned" from reading as a ban.
    if text.len() > 4096 || !text.contains("temporarily banned") {
        return None;
    }
    let Some(expires) = BAN_EXPIRES.captures(text) else {
        return Some(DEFAULT_BAN_SECONDS);
    };
    let seconds = BAN_PART
        .captures_iter(&expires[1])
        .map(|part| {
            let n: u64 = part[1].parse().unwrap_or(0);
            n * match part[2].to_lowercase().as_str() {
                "day" => 86_400,
                "hour" => 3_600,
                "minute" => 60,
                _ => 1,
            }
        })
        .sum::<u64>();
    Some(seconds.max(1))
}

/// One request at a time, starts at least `interval` apart, across all callers. E-Hentai bans an IP
/// that loads pages too fast, so the provider never sends two at once.
pub struct Pacer {
    slot: Semaphore,
    interval: Duration,
    next: Mutex<Instant>,
}

impl Pacer {
    pub fn new(interval: Duration) -> Self {
        Self {
            slot: Semaphore::new(1),
            interval,
            next: Mutex::new(Instant::now()),
        }
    }

    pub async fn wait(&self) -> Result<SemaphorePermit<'_>, UpstreamError> {
        let start = {
            let mut next = self.next.lock().expect("pacer lock poisoned");
            let now = Instant::now();
            let start = (*next).max(now);
            let wait = start - now;
            if wait > MAX_QUEUE_WAIT {
                return Err(UpstreamError::RateLimited {
                    retry_after_seconds: wait.as_secs_f64().ceil() as u64,
                });
            }
            *next = start + self.interval;
            start
        };
        tokio::time::sleep_until(tokio::time::Instant::from_std(start)).await;
        self.slot
            .acquire()
            .await
            .map_err(|error| UpstreamError::Failed(error.to_string()))
    }

    #[cfg(test)]
    pub fn push_back(&self, by: Duration) {
        *self.next.lock().unwrap() = Instant::now() + by;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_page_lists_galleries_in_order() {
        let found = parse_search(include_str!("../testdata/search-onna-yuusha-no-tabi.html"))
            .expect("a search page");
        assert_eq!(found.len(), 18);
        assert_eq!(
            found[0],
            GalleryRef {
                gid: 4281003,
                token: "38e52032a0".into()
            }
        );
        assert_eq!(found[16].gid, 2524726);
    }

    #[test]
    fn no_hits_is_empty_and_another_page_is_an_error() {
        let none = parse_search(include_str!("../testdata/search-no-hits.html"));
        assert!(matches!(none, Ok(found) if found.is_empty()));
        assert!(matches!(
            parse_search("<html><body>Something else</body></html>"),
            Err(UpstreamError::Failed(_))
        ));
    }

    #[test]
    fn ban_page_reads_as_its_duration() {
        let page = "Your IP address has been temporarily banned for excessive pageloads which \
                    indicates that you are using automated mirroring/harvesting software. The ban \
                    expires in 1 hour, 2 minutes and 3 seconds";
        assert_eq!(ban_seconds(page), Some(3723));
        assert_eq!(
            ban_seconds("This IP address has been temporarily banned."),
            Some(3600)
        );
        assert_eq!(
            ban_seconds(include_str!("../testdata/search-no-hits.html")),
            None
        );
    }

    #[test]
    fn gdata_fixture_parses() {
        let body: GdataBody =
            serde_json::from_str(include_str!("../testdata/gdata-onna-yuusha-no-tabi.json"))
                .unwrap();
        assert_eq!(body.gmetadata.len(), 18);
        assert!(body.gmetadata.iter().all(|g| g.error.is_none()));
    }

    #[tokio::test]
    async fn pacer_turns_a_long_queue_into_a_429() {
        let pacer = Pacer::new(Duration::from_millis(10));
        assert!(pacer.wait().await.is_ok());
        pacer.push_back(Duration::from_secs(60));
        assert!(matches!(
            pacer.wait().await,
            Err(UpstreamError::RateLimited { retry_after_seconds }) if retry_after_seconds >= 59
        ));
    }
}
