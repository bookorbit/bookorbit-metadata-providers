use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use reqwest::header::{ACCEPT, RETRY_AFTER};
use serde_json::Value;
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::PUBLIC_SITE;

/// Product pages run 300-500 KB and a search list up to 600 KB; a long series' list can pass 1 MB.
const MAX_BODY_BYTES: usize = 4 << 20;

/// Longer than this in the queue and the caller is told to come back later instead: BookOrbit
/// gives a provider 10 seconds by default.
const MAX_QUEUE_WAIT: Duration = Duration::from_secs(8);

#[derive(Debug)]
pub enum BookwalkerError {
    NotFound,
    /// BookWalker answered 429, or the provider's own queue is too long.
    RateLimited {
        retry_after_seconds: u64,
    },
    Failed(String),
}

/// One entry of a search list, as the list shows it. With series grouping on, an entry stands for
/// a whole series and links its first volume.
#[derive(Debug, Default, Clone)]
pub struct Card {
    pub uuid: String,
    pub title: String,
    /// The list's genre badge: `manga`, `light_novels`, `literature`, or empty.
    pub kind: String,
    /// The first author only, as "著：山田鐘人 他" ("by Yamada Kanehito and others").
    pub author: String,
    pub label: String,
}

/// A person credited on a product page, with BookWalker's role for them ("原作", "作画", "イラスト").
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Credit {
    pub name: String,
    pub role: String,
}

/// What a product page says, as written there; `mapping` turns it into a record.
#[derive(Debug, Default)]
pub struct Product {
    pub uuid: String,
    pub title: String,
    pub description: String,
    /// BookWalker's store category: "マンガ", "ライトノベル", "文芸・小説", ...
    pub category: String,
    pub publisher: String,
    pub label: String,
    pub series: String,
    pub series_id: String,
    pub credits: Vec<Credit>,
    /// 配信開始日, the day the ebook went on sale.
    pub released: String,
    /// 底本発行日, the day the printed edition the ebook is made from came out.
    pub printed: String,
    /// ページ概数, BookWalker's approximate page count in its app.
    pub pages: String,
    pub genres: Vec<String>,
    pub cover: String,
    pub rating: Option<f64>,
    pub rating_count: Option<u64>,
    /// The page's `<meta name="rating">`: "general" on every page the store shows without a login.
    pub audience: String,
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
    paused_until: Mutex<Option<Instant>>,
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
            paused_until: Mutex::new(None),
        }
    }

    /// A search list: one entry per series when `grouped`, else one per volume. The list comes from
    /// the fragment BookWalker's own pages load when the view changes, which is the result list
    /// without the store around it (30 KB instead of 400 KB).
    pub async fn search(&self, word: &str, grouped: bool) -> Result<Vec<Card>, BookwalkerError> {
        let mut params = vec![("word", word)];
        if !grouped {
            // "np": series grouping off.
            params.push(("np", "1"));
        }
        let list_url = reqwest::Url::parse_with_params(&format!("{PUBLIC_SITE}/search/"), &params)
            .map_err(|error| BookwalkerError::Failed(format!("search: {error}")))?;
        let page = self
            .fetch(
                "search",
                "/prx/list-inner-content/",
                &[("listUrl", list_url.as_str())],
            )
            .await?;
        match page.status {
            200 => parse_search(&page.body)
                .ok_or_else(|| BookwalkerError::Failed("search: not a result list".into())),
            status => Err(BookwalkerError::Failed(format!(
                "search: bookwalker answered {status}"
            ))),
        }
    }

    pub async fn product(&self, uuid: &str) -> Result<Product, BookwalkerError> {
        let page = self.fetch("product", &format!("/de{uuid}/"), &[]).await?;
        match page.status {
            200 => match parse_product(uuid, &page.body) {
                Some(product) => Ok(product),
                None if looks_not_found(&page.body) => Err(BookwalkerError::NotFound),
                None => Err(BookwalkerError::Failed(
                    "product: not a product page".into(),
                )),
            },
            404 | 410 => Err(BookwalkerError::NotFound),
            status => Err(BookwalkerError::Failed(format!(
                "product: bookwalker answered {status}"
            ))),
        }
    }

    async fn fetch(
        &self,
        op: &str,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Page, BookwalkerError> {
        let _permit = self.acquire().await?;
        // reqwest puts the URL in its errors, and the URL carries what someone is reading.
        let failed = |error: reqwest::Error| {
            BookwalkerError::Failed(format!("{op}: {}", error.without_url()))
        };
        let mut res = self
            .http
            .get(format!("{}{path}", self.base))
            .query(query)
            .header(ACCEPT, "text/html")
            .send()
            .await
            .map_err(failed)?;

        let status = res.status().as_u16();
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
                eprintln!("[upstream] [fail] op={op} status=429 retryAfterSeconds={seconds} - bookwalker is rate limiting");
                return Err(BookwalkerError::RateLimited {
                    retry_after_seconds: seconds,
                });
            }
            500..=599 => {
                return Err(BookwalkerError::Failed(format!(
                    "{op}: bookwalker answered {status}"
                )))
            }
            _ => {}
        }

        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(failed)? {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(BookwalkerError::Failed(format!("{op}: answer too large")));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Page {
            status,
            body: String::from_utf8_lossy(&body).into_owned(),
        })
    }

    /// At most `in_flight` requests at once, each starting at least `interval` after the last, and
    /// none at all while BookWalker has asked the provider to wait.
    async fn acquire(&self) -> Result<SemaphorePermit<'_>, BookwalkerError> {
        self.check_paused()?;
        let start = {
            let mut next = self.next.lock().expect("pacer lock poisoned");
            let now = Instant::now();
            let start = (*next).max(now);
            let wait = start - now;
            if wait > MAX_QUEUE_WAIT {
                return Err(BookwalkerError::RateLimited {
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
            .map_err(|error| BookwalkerError::Failed(error.to_string()))?;
        // A 429 may have arrived while this request waited for its turn.
        self.check_paused()?;
        Ok(permit)
    }

    fn check_paused(&self) -> Result<(), BookwalkerError> {
        let until = *self.paused_until.lock().expect("pause lock poisoned");
        match until {
            Some(until) if until > Instant::now() => Err(BookwalkerError::RateLimited {
                retry_after_seconds: until
                    .saturating_duration_since(Instant::now())
                    .as_secs_f64()
                    .ceil()
                    .max(1.0) as u64,
            }),
            _ => Ok(()),
        }
    }

    fn pause(&self, by: Duration) {
        let mut until = self.paused_until.lock().expect("pause lock poisoned");
        let candidate = Instant::now() + by;
        if until.is_none_or(|current| current < candidate) {
            *until = Some(candidate);
        }
    }

    #[cfg(test)]
    pub fn push_back(&self, by: Duration) {
        *self.next.lock().unwrap() = Instant::now() + by;
    }
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

static LIST_CONTENT: LazyLock<Regex> = LazyLock::new(|| regex(r#"class="t-c-list-main-content""#));
static CARD_TITLE: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r#"(?s)<a\s[^>]*?class="t-o-heading-book-title__link[^"]*"[^>]*?title="([^"]*)"[^>]*?data-uuid="([0-9a-f-]{36})""#,
    )
});
static CARD_KIND: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"class="t-o-genre-label --([a-z_]+)""#));
static CARD_AUTHOR: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?s)class="t-c-tile-card__info --author">(.*?)</p>"#));
static CARD_LABEL: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?s)class="t-c-tile-card__info --label">(.*?)</p>"#));

static LINKED_DATA: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?s)<script type="application/ld\+json">(.*?)</script>"#));
static OG_IMAGE: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"<meta property="og:image" content="([^"]+)""#));
static AUDIENCE: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"<meta name="rating" content="([^"]*)""#));
static INFO: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?s)<dl class="t-c-detail-about-information__data">(.*?)</dl>"#));
static INFO_ROW: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)<dt>(.*?)</dt>\s*<dd>(.*?)</dd>"));
static SERIES_LINK: LazyLock<Regex> = LazyLock::new(|| regex(r"/series/([0-9]+)/"));
static PAGE_COUNT: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"js-page-count-modal-open"[^>]*>\s*([0-9][0-9,]*)"#));
static GENRES: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?s)<ul class="t-c-detail-about-genre__tag-list">(.*?)</ul>"#));
static LIST_ITEM: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)<li\b[^>]*>(.*?)</li>"));
static LINK_TEXT: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)<a\b[^>]*>(.*?)</a>"));
// "山田鐘人(原作)", "アベツカサ(原作・イラスト)": the role in ASCII brackets after the name.
static CREDIT: LazyLock<Regex> = LazyLock::new(|| regex(r"^(.*?)\s*[(（]([^()（）]+)[)）]$"));
static LINE_BREAK: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)<br\s*/?>"));
static TAG: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)<[^>]*>"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| regex(r"[ \t\r\n]+"));

/// Reads a search list, or `None` when the page is not one. A list without entries is a search
/// that found nothing.
pub fn parse_search(html: &str) -> Option<Vec<Card>> {
    if !LIST_CONTENT.is_match(html) {
        return None;
    }
    let mut cards = Vec::new();
    for card in html.split(r#"<article class="t-c-tile-card"#).skip(1) {
        let Some(title) = CARD_TITLE.captures(card) else {
            continue;
        };
        let field = |re: &Regex| {
            re.captures(card)
                .map(|c| inline_text(&c[1]))
                .unwrap_or_default()
        };
        cards.push(Card {
            uuid: title[2].to_string(),
            title: inline_text(&title[1]),
            kind: CARD_KIND
                .captures(card)
                .map(|c| c[1].to_string())
                .unwrap_or_default(),
            author: field(&CARD_AUTHOR),
            label: field(&CARD_LABEL),
        });
    }
    Some(cards)
}

/// BookWalker's "Not Found" page, which it may also answer with a 200.
pub fn looks_not_found(html: &str) -> bool {
    html.contains("<h1>Not Found</h1>") || html.contains("指定されたページは存在しません")
}

/// Reads a product page, or `None` when the page is not one. The page describes itself in
/// schema.org JSON-LD; the rest (series, credits with roles, label, dates, pages, genres) is in its
/// "作品情報" (about this work) and "ジャンル" (genre) sections.
pub fn parse_product(uuid: &str, html: &str) -> Option<Product> {
    let linked = LINKED_DATA
        .captures_iter(html)
        .filter_map(|c| serde_json::from_str::<Value>(c[1].trim()).ok())
        .find(|data| data["@type"] == "Product")?;
    let text = |value: &Value| value.as_str().map(decode).unwrap_or_default();
    let title = inline_text(&text(&linked["name"]));
    if title.is_empty() {
        return None;
    }
    let rating = &linked["aggregateRating"];
    let mut product = Product {
        uuid: uuid.to_string(),
        title,
        description: text(&linked["description"]),
        category: inline_text(&text(&linked["category"])),
        publisher: inline_text(&text(&linked["brand"]["name"])),
        // The page's large cover; the JSON-LD one is a 220-pixel thumbnail.
        cover: OG_IMAGE
            .captures(html)
            .map(|c| decode(&c[1]))
            .filter(|url| url.starts_with("https://"))
            .unwrap_or_else(|| text(&linked["image"])),
        rating: rating["ratingValue"].as_f64(),
        rating_count: rating["reviewCount"].as_u64(),
        audience: AUDIENCE
            .captures(html)
            .map(|c| c[1].trim().to_string())
            .unwrap_or_default(),
        ..Product::default()
    };

    let info = INFO
        .captures(html)
        .map(|c| c[1].to_string())
        .unwrap_or_default();
    for row in INFO_ROW.captures_iter(&info) {
        let value = &row[2];
        match inline_text(&row[1]).as_str() {
            "シリーズ" => {
                product.series = inline_text(value);
                product.series_id = SERIES_LINK
                    .captures(value)
                    .map(|c| c[1].to_string())
                    .unwrap_or_default();
            }
            "著者" => product.credits = credits(value),
            "レーベル" => product.label = inline_text(value),
            // The table names the house; the JSON-LD brand is the fallback.
            "出版社" => {
                let publisher = inline_text(value);
                if !publisher.is_empty() {
                    product.publisher = publisher;
                }
            }
            "カテゴリ" if product.category.is_empty() => product.category = inline_text(value),
            "配信開始日" => product.released = inline_text(value),
            "底本発行日" => product.printed = inline_text(value),
            "ページ概数" => {
                product.pages = PAGE_COUNT
                    .captures(value)
                    .map(|c| c[1].replace(',', ""))
                    .unwrap_or_default()
            }
            _ => {}
        }
    }

    product.genres = GENRES
        .captures(html)
        .map(|c| {
            LINK_TEXT
                .captures_iter(&c[1])
                .map(|link| inline_text(&link[1]))
                .filter(|genre| !genre.is_empty())
                .collect()
        })
        .unwrap_or_default();
    Some(product)
}

/// The credits row: one list item per person, "name(role)".
fn credits(value: &str) -> Vec<Credit> {
    LIST_ITEM
        .captures_iter(value)
        .map(|c| inline_text(&c[1]))
        .filter(|entry| !entry.is_empty())
        .map(|entry| match CREDIT.captures(&entry) {
            Some(c) => Credit {
                name: c[1].trim().to_string(),
                role: c[2].trim().to_string(),
            },
            None => Credit {
                name: entry,
                role: String::new(),
            },
        })
        .filter(|credit| !credit.name.is_empty())
        .collect()
}

fn decode(text: &str) -> String {
    html_escape::decode_html_entities(text).into_owned()
}

/// Plain text of an HTML fragment on one line. Japanese text keeps its ideographic spaces; only
/// runs of ASCII whitespace from the markup are collapsed.
pub fn inline_text(html: &str) -> String {
    let text = LINE_BREAK.replace_all(html, " ");
    let text = TAG.replace_all(&text, "");
    let text = decode(&text).replace('\u{a0}', " ");
    SPACES.replace_all(&text, " ").trim().to_string()
}
