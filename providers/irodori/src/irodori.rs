use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use reqwest::header::{ACCEPT, RETRY_AFTER};
use serde_json::Value;
use tokio::sync::{Semaphore, SemaphorePermit};

/// Product pages run about 750 KB, most of it the shop's menus and styles.
const MAX_BODY_BYTES: usize = 4 << 20;

/// Longer than this in the queue and the caller is told to come back later instead.
const MAX_QUEUE_WAIT: Duration = Duration::from_secs(15);

/// How long the provider stops asking once Cloudflare challenges it. Asking again sooner only
/// deepens the block on the address.
pub const BLOCKED_COOLDOWN: Duration = Duration::from_secs(300);

/// The shop's all-ages category ("Irodori Aqua"), used to narrow a search when adult works are
/// excluded.
pub const ALL_AGES_CATEGORY: &str = "287";

#[derive(Debug)]
pub enum IrodoriError {
    NotFound,
    /// Irodori answered 429, or the provider's own queue is too long.
    RateLimited {
        retry_after_seconds: u64,
    },
    /// Cloudflare answered with a challenge or a refusal instead of the page.
    Blocked {
        retry_after_seconds: u64,
    },
    Failed(String),
}

/// One entry of the search box's suggestions.
#[derive(Debug, Default, Clone)]
pub struct Suggestion {
    pub id: String,
    pub name: String,
}

/// What a product page says, as written there; `mapping` turns it into a record.
#[derive(Debug, Default)]
pub struct Product {
    pub id: String,
    /// The page heading, such as "Ma femme est une oni (FRENCH)".
    pub name: String,
    /// The `<title>`, which ends in the imprint: "... | IRODORI Aqua" for all-ages works.
    pub page_title: String,
    pub url: String,
    pub artist: String,
    /// The shop's `mpn`, which holds the Japanese title.
    pub original_title: String,
    pub image: String,
    pub description: Vec<String>,
    pub pages: String,
    pub tags: Vec<String>,
    /// The badges on the product image: "Irodori Aqua", "Physical Book", "New!", "SALE!".
    pub labels: Vec<String>,
    pub rating: String,
    pub review_count: String,
}

struct Page {
    status: u16,
    body: String,
}

pub struct Client {
    base: String,
    http: reqwest::Client,
    slots: Semaphore,
    interval: Duration,
    next: Mutex<Instant>,
    blocked_until: Mutex<Option<Instant>>,
}

impl Client {
    pub fn new(base: &str, user_agent: &str, in_flight: usize, interval: Duration) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::limited(3))
            .user_agent(user_agent)
            .build()
            .expect("could not build the HTTP client");
        Self {
            base: base.trim_end_matches('/').to_string(),
            http,
            slots: Semaphore::new(in_flight.max(1)),
            interval,
            next: Mutex::new(Instant::now()),
            blocked_until: Mutex::new(None),
        }
    }

    /// The search box's suggestions: up to ten products whose name, artist or tags hold every
    /// word of the query.
    pub async fn search(
        &self,
        query: &str,
        all_ages_only: bool,
    ) -> Result<Vec<Suggestion>, IrodoriError> {
        let mut params = vec![("route", "journal3/search"), ("search", query)];
        if all_ages_only {
            params.push(("category_id", ALL_AGES_CATEGORY));
        }
        let page = self.fetch("search", &params, "application/json").await?;
        if page.status != 200 {
            return Err(match self.unexpected("search", &page) {
                IrodoriError::NotFound => {
                    IrodoriError::Failed("search: irodori answered 404".into())
                }
                error => error,
            });
        }
        match serde_json::from_str::<Value>(&page.body) {
            Ok(answer) if answer["status"] == "success" => Ok(answer["response"]
                .as_array()
                .map(|entries| entries.iter().filter_map(suggestion).collect())
                .unwrap_or_default()),
            Ok(_) => Err(IrodoriError::Failed(
                "search answer is not a success".into(),
            )),
            Err(_) if looks_challenged(&page.body) => Err(self.block("search", 200)),
            Err(error) => Err(IrodoriError::Failed(format!(
                "search answer unreadable: {error}"
            ))),
        }
    }

    pub async fn product(&self, id: &str) -> Result<Product, IrodoriError> {
        let page = self
            .fetch(
                "product",
                &[("route", "product/product"), ("product_id", id)],
                "text/html",
            )
            .await?;
        if page.status != 200 {
            return Err(self.unexpected("product", &page));
        }
        match parse_product(id, &page.body) {
            Some(product) => Ok(product),
            None if looks_challenged(&page.body) => Err(self.block("product", 200)),
            None => Err(IrodoriError::Failed("product: not a product page".into())),
        }
    }

    /// Sorts every answer the callers do not expect: a missing page, a challenge, or a failure.
    fn unexpected(&self, op: &str, page: &Page) -> IrodoriError {
        match page.status {
            404 => IrodoriError::NotFound,
            200 if looks_challenged(&page.body) => self.block(op, 200),
            status => IrodoriError::Failed(format!("{op}: irodori answered {status}")),
        }
    }

    async fn fetch(
        &self,
        op: &str,
        query: &[(&str, &str)],
        accept: &str,
    ) -> Result<Page, IrodoriError> {
        let _permit = self.acquire().await?;
        // reqwest puts the URL in its errors, and the URL carries what someone is reading.
        let failed =
            |error: reqwest::Error| IrodoriError::Failed(format!("{op}: {}", error.without_url()));
        let mut res = self
            .http
            .get(format!("{}/index.php", self.base))
            .query(query)
            .header(ACCEPT, accept)
            .send()
            .await
            .map_err(failed)?;

        let status = res.status().as_u16();
        let challenged = res.headers().contains_key("cf-mitigated");
        match status {
            429 => {
                let seconds = res
                    .headers()
                    .get(RETRY_AFTER)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.trim().parse::<u64>().ok())
                    .filter(|seconds| *seconds > 0)
                    .unwrap_or(60);
                self.pause(Duration::from_secs(seconds));
                eprintln!("[upstream] [fail] op={op} status=429 retryAfterSeconds={seconds} - irodori is rate limiting");
                return Err(IrodoriError::RateLimited {
                    retry_after_seconds: seconds,
                });
            }
            403 => return Err(self.block(op, status)),
            _ if challenged => return Err(self.block(op, status)),
            500..=599 => {
                return Err(IrodoriError::Failed(format!(
                    "{op}: irodori answered {status}"
                )))
            }
            _ => {}
        }

        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(failed)? {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(IrodoriError::Failed(format!("{op}: answer too large")));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Page {
            status,
            body: String::from_utf8_lossy(&body).into_owned(),
        })
    }

    /// At most `in_flight` requests at once, each starting at least `interval` after the last,
    /// and none at all while Cloudflare is challenging the provider.
    async fn acquire(&self) -> Result<SemaphorePermit<'_>, IrodoriError> {
        self.check_blocked()?;
        let start = {
            let mut next = self.next.lock().expect("pacer lock poisoned");
            let now = Instant::now();
            let start = (*next).max(now);
            let wait = start - now;
            if wait > MAX_QUEUE_WAIT {
                return Err(IrodoriError::RateLimited {
                    retry_after_seconds: wait.as_secs_f64().ceil() as u64,
                });
            }
            *next = start + self.interval;
            start
        };
        tokio::time::sleep_until(tokio::time::Instant::from_std(start)).await;
        let permit = self
            .slots
            .acquire()
            .await
            .map_err(|error| IrodoriError::Failed(error.to_string()))?;
        // A challenge may have arrived while this request waited for its turn.
        self.check_blocked()?;
        Ok(permit)
    }

    fn check_blocked(&self) -> Result<(), IrodoriError> {
        let until = *self.blocked_until.lock().expect("block lock poisoned");
        match until {
            Some(until) if until > Instant::now() => Err(IrodoriError::Blocked {
                retry_after_seconds: seconds_until(until),
            }),
            _ => Ok(()),
        }
    }

    fn pause(&self, by: Duration) {
        let mut until = self.blocked_until.lock().expect("block lock poisoned");
        let candidate = Instant::now() + by;
        if until.is_none_or(|current| current < candidate) {
            *until = Some(candidate);
        }
    }

    fn block(&self, op: &str, status: u16) -> IrodoriError {
        self.pause(BLOCKED_COOLDOWN);
        eprintln!(
            "[upstream] [fail] op={op} status={status} cooldownSeconds={} - irodori refused the request; pausing",
            BLOCKED_COOLDOWN.as_secs()
        );
        IrodoriError::Blocked {
            retry_after_seconds: BLOCKED_COOLDOWN.as_secs(),
        }
    }

    #[cfg(test)]
    pub fn push_back(&self, by: Duration) {
        *self.next.lock().unwrap() = Instant::now() + by;
    }
}

fn seconds_until(until: Instant) -> u64 {
    until
        .saturating_duration_since(Instant::now())
        .as_secs_f64()
        .ceil()
        .max(1.0) as u64
}

/// A suggestion that names a product. The list also carries "View More" and "No results found."
/// entries without one.
fn suggestion(entry: &Value) -> Option<Suggestion> {
    let id = match &entry["product_id"] {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    if id.is_empty() || id.len() > 10 || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(Suggestion {
        id,
        name: entry["name"].as_str().map(inline_text).unwrap_or_default(),
    })
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

static STAT: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?s)<li class="product-[a-z]+">\s*<b>(.*?)</b>(.*?)</li>"#));
static TAG_LINK: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)<a\b[^>]*>(.*?)</a>"));
static LABEL: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?s)class="product-label product-label-\d+[^"]*">\s*<b>(.*?)</b>"#));
static DIV: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)<div\b|</div\s*>"));
static BLOCK_BREAK: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)<br\s*/?>|</?(?:p|div|li|ul|ol|h[1-6])\b[^>]*>"));
static TAG: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)<[^>]*>"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| regex(r"[ \t\r\n]+"));

/// A Cloudflare challenge page instead of the shop's own.
pub fn looks_challenged(html: &str) -> bool {
    [
        "<title>Just a moment...</title>",
        "<title>Attention Required! | Cloudflare</title>",
        "cf-browser-verification",
        "cf_chl_opt",
    ]
    .iter()
    .any(|marker| html.contains(marker))
}

/// Reads a product page, or `None` when the page is not one.
pub fn parse_product(id: &str, html: &str) -> Option<Product> {
    let linked = linked_product(html);
    let name = between(html, r#"<h1 class="title page-title">"#, "</h1>")
        .map(inline_text)
        .filter(|name| !name.is_empty())
        .or_else(|| linked["name"].as_str().map(inline_text))
        .filter(|name| !name.is_empty())?;

    // The product itself runs from its heading to the reviews; related products further down
    // carry labels of their own.
    let start = html.find(r#"id="product-product""#).unwrap_or(0);
    let product = &html[start..];
    let product = &product[..product
        .find("product-blocks blocks-default")
        .unwrap_or(product.len())];
    let image_area = &product[..product
        .find(r#"class="product-right""#)
        .unwrap_or(product.len())];

    let mut p = Product {
        id: id.to_string(),
        name,
        page_title: between(html, "<title>", "</title>")
            .map(inline_text)
            .unwrap_or_default(),
        url: between(html, r#"<meta property="og:url" content=""#, "\"")
            .map(|url| html_escape::decode_html_entities(url.trim()).into_owned())
            .filter(|url| !url.is_empty())
            .or_else(|| linked["offers"]["url"].as_str().map(str::to_string))
            .unwrap_or_default(),
        original_title: linked["mpn"].as_str().map(inline_text).unwrap_or_default(),
        image: linked["image"].as_str().unwrap_or_default().to_string(),
        description: description(product),
        tags: tags(product),
        labels: LABEL
            .captures_iter(image_area)
            .map(|c| inline_text(&c[1]))
            .filter(|label| !label.is_empty())
            .collect(),
        rating: json_text(&linked["aggregateRating"]["ratingValue"]),
        review_count: json_text(&linked["aggregateRating"]["reviewCount"]),
        ..Product::default()
    };
    if let Some(stats) = product
        .find(r#"class="product-stats""#)
        .map(|at| &product[at..])
    {
        let stats = &stats[..stats.find("</ul>").unwrap_or(stats.len())];
        for row in STAT.captures_iter(stats) {
            let value = inline_text(&row[2]);
            match inline_text(&row[1]).trim_end_matches(':').trim() {
                "Artist" | "Circle" => p.artist = value,
                "Pages" => p.pages = value,
                _ => {}
            }
        }
    }
    if p.artist.is_empty() {
        p.artist = linked["brand"]["name"]
            .as_str()
            .or_else(|| linked["model"].as_str())
            .map(inline_text)
            .unwrap_or_default();
    }
    Some(p)
}

/// The page's schema.org `Product`; the page also carries a website, an organisation and a
/// breadcrumb.
fn linked_product(html: &str) -> Value {
    const OPEN: &str = r#"<script type="application/ld+json">"#;
    html.match_indices(OPEN)
        .filter_map(|(at, _)| between(&html[at..], OPEN, "</script>"))
        .filter_map(|json| serde_json::from_str::<Value>(json.trim()).ok())
        .find(|value| value["@type"] == "Product")
        .unwrap_or(Value::Null)
}

/// The text between the first `open` and the `close` after it. Pages run 750 KB, so the parser
/// finds its way with plain string search and keeps regular expressions to small pieces.
fn between<'a>(html: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = html.find(open)? + open.len();
    let rest = &html[start..];
    rest.find(close).map(|end| &rest[..end])
}

fn json_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// The text under the "Description" heading, a paragraph per block. The schema.org copy is cut
/// at 300 characters and runs paragraphs together, so the page's own block is read instead.
fn description(product: &str) -> Vec<String> {
    let Some(heading) = product.find(r#"module-title">Description</h3>"#) else {
        return Vec::new();
    };
    let rest = &product[heading..];
    let Some(content) = rest.find(r#"<div class="block-content"#) else {
        return Vec::new();
    };
    let block = inner_div(&rest[content..]);
    let text = BLOCK_BREAK.replace_all(block, "\n");
    let text = TAG.replace_all(&text, "");
    let text = html_escape::decode_html_entities(&text).replace('\u{a0}', " ");
    text.lines()
        .map(|line| SPACES.replace_all(line, " ").trim().to_string())
        .filter(|line| !line.is_empty())
        .collect()
}

/// What is inside the `<div>` the text starts with, up to its own closing tag.
fn inner_div(html: &str) -> &str {
    let Some(open_end) = html.find('>') else {
        return "";
    };
    let mut depth = 0usize;
    for tag in DIV.find_iter(html) {
        if tag.as_str().starts_with("</") {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return &html[open_end + 1..tag.start()];
            }
        } else {
            depth += 1;
        }
    }
    &html[open_end + 1..]
}

/// The "Tags:" row under the price. Its last link is always empty.
fn tags(product: &str) -> Vec<String> {
    let Some(at) = product.find(r#"<div class="tags">"#) else {
        return Vec::new();
    };
    let block = inner_div(&product[at..]);
    TAG_LINK
        .captures_iter(block)
        .map(|c| inline_text(&c[1]))
        .filter(|tag| !tag.is_empty())
        .collect()
}

/// Plain text of an HTML fragment on one line.
pub fn inline_text(html: &str) -> String {
    let text = TAG.replace_all(html, " ");
    let text = html_escape::decode_html_entities(&text).replace('\u{a0}', " ");
    SPACES.replace_all(&text, " ").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn product(id: &str) -> Product {
        let html = match id {
            "6711" => include_str!("../testdata/product-6711.html"),
            "6918" => include_str!("../testdata/product-6918.html"),
            "7158" => include_str!("../testdata/product-7158.html"),
            _ => unreachable!("no fixture for {id}"),
        };
        parse_product(id, html).expect("fixture is a product page")
    }

    #[test]
    fn reads_a_product_page() {
        let p = product("6711");
        assert_eq!(p.name, "Single MILF Balances the Books");
        assert_eq!(p.artist, "Fuzinoe 13B");
        assert_eq!(p.pages, "44");
        assert_eq!(p.original_title, "シングルマザー青木さんの家計術");
        assert_eq!(
            p.url,
            "https://irodoricomics.com/Single-MILF-Balances-the-Books"
        );
        assert_eq!(
            p.image,
            "https://irodoricomics.com/image/cache/catalog/products/6711/Single-MILF-Balances-the-Books_WS_001v2-850x1200.jpg"
        );
        assert!(
            p.page_title.ends_with("| IRODORI Comics"),
            "{}",
            p.page_title
        );
        assert_eq!(p.description.len(), 1);
        assert!(p.description[0].ends_with("getting her finances in order!"));
        assert!(
            p.tags.contains(&"MILF".to_string()) && p.tags.contains(&"Older Woman".to_string())
        );
        assert!(!p.tags.iter().any(String::is_empty));
        assert!(!p.labels.iter().any(|label| label == "Irodori Aqua"));
        assert_eq!((p.rating.as_str(), p.review_count.as_str()), ("5", "1"));
    }

    #[test]
    fn reads_the_main_product_labels_only() {
        let p = product("6918");
        assert!(
            p.labels.contains(&"Irodori Aqua".to_string()),
            "{:?}",
            p.labels
        );
        assert!(p.page_title.ends_with("| IRODORI Aqua"));
        assert_eq!(p.tags.len(), 7, "{:?}", p.tags);
        assert_eq!(p.tags[..3], ["Comedy", "Vanilla", "Romance"]);
        assert_eq!(p.tags[6], "Tsundere female lead");
        assert!(p.rating.is_empty() && p.review_count.is_empty());
    }

    #[test]
    fn reads_a_translation() {
        let p = product("7158");
        assert_eq!(p.name, "C'est qui le patron, maintenant ?! (FRENCH)");
        assert_eq!(p.artist, "Kurosu Gatari");
        assert_eq!(p.pages, "53");
        assert!(p.labels.contains(&"Irodori Citron".to_string()));
    }

    #[test]
    fn keeps_paragraphs_of_a_longer_description() {
        let html = r#"<h1 class="title page-title"><span>X</span></h1><div id="product-product"><h3 class="title module-title">Description</h3><div class="block-body"><div class="block-content "><p>First &amp; one.</p><div><br></div><div>Second</div><ul><li>Item</li></ul></div></div><div class="product-stats"><ul class="list-unstyled"><li class="product-manufacturer"><b>Artist:</b> <a href="x">A</a></li><li class="product-upc"><b>Pages:</b> <span>180</span></li></ul></div>"#;
        let p = parse_product("1", html).unwrap();
        assert_eq!(p.description, ["First & one.", "Second", "Item"]);
        assert_eq!((p.artist.as_str(), p.pages.as_str()), ("A", "180"));
    }

    #[test]
    fn a_page_without_a_product_is_none() {
        let html = include_str!("../testdata/product-not-found.html");
        assert!(parse_product("99999999", html).is_none());
        assert!(!looks_challenged(html));
        assert!(looks_challenged(
            "<html><head><title>Just a moment...</title></head></html>"
        ));
    }

    #[test]
    fn reads_suggestions_and_skips_the_others() {
        let answer: Value =
            serde_json::from_str(include_str!("../testdata/search-my-wife-is-an-oni.json"))
                .unwrap();
        let list: Vec<Suggestion> = answer["response"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(suggestion)
            .collect();
        assert_eq!(list.len(), 10);
        assert_eq!(
            (list[0].id.as_str(), list[0].name.as_str()),
            ("6918", "My Wife is an Oni 13")
        );
        let empty: Value =
            serde_json::from_str(include_str!("../testdata/search-empty.json")).unwrap();
        assert!(empty["response"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(suggestion)
            .next()
            .is_none());
    }
}
