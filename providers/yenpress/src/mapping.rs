use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

/// The spec's schema. Fields after the blank line are proposed extensions that a client which
/// does not know them ignores.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BookMetadata {
    pub media_type: &'static str,
    pub provider_id: String,
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub subtitle: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub narrators: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub publisher: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub published_year: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cover: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub isbn13: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub series: Vec<SeriesEntry>,
    pub language_code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,

    #[serde(skip_serializing_if = "String::is_empty")]
    pub published_date: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SeriesEntry {
    pub series: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sequence: String,
}

/// One result of Yen Press's site search: enough to rank it, not enough to describe it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Hit {
    pub title: String,
    /// The title page's path, `/titles/<isbn>-<slug>`.
    pub url: String,
    /// `books-manga`, `books-comics`, `books-light-novels`, `books-audio` or `books-digital`.
    pub kind: String,
    pub isbn: String,
    pub image: String,
    pub imprint_id: String,
}

impl Hit {
    pub fn id(&self) -> Option<&str> {
        self.url.strip_prefix("/titles/").filter(|id| valid_id(id))
    }
}

/// What a title page says about one edition.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Page {
    pub title: String,
    /// `light-novels`, `manga`, `comics`, `audio-books` or `digital-ebooks`.
    pub category: String,
    /// Label and name, as credited: ("Author", "Isuna Hasekura"), ("Translated by", ...).
    pub credits: Vec<(String, String)>,
    pub description: String,
    pub cover: String,
    pub genres: Vec<String>,
    pub series: String,
    pub pages: Option<u32>,
    pub isbn: String,
    /// `YYYY-MM-DD`.
    pub release_date: String,
    pub age_rating: String,
    pub imprint: String,
}

/// The genre given to a book Yen Press rates "18+ M (Mature)", so a user can tell it apart, as the
/// other BookOrbit providers mark their adult works.
pub const ADULT_GENRE: &str = "Adult";

pub const PUBLISHER: &str = "Yen Press";

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

static ID: LazyLock<Regex> = LazyLock::new(|| regex(r"^[0-9]{13}-[a-z0-9]+(?:-[a-z0-9]+)*$"));
pub const MAX_ID_LENGTH: usize = 255;

/// A title page's id: the ISBN and slug Yen Press addresses it by.
pub fn valid_id(id: &str) -> bool {
    id.len() <= MAX_ID_LENGTH && ID.is_match(id)
}

// "Berserk Vol. 3", "Berserk v03", "Berserk volume 3", "One Piece #3". A bare trailing number is
// left alone, since it is as often part of a title ("Mob Psycho 100").
static VOLUME: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)(?:(?-u:\b)(?:vol(?:ume)?|v)\.?\s*|#\s*)0*([0-9]{1,4}(?:\.[0-9]+)?)(?-u:\b)")
});
static BARE_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^(.*\S)\s+0*([0-9]{1,4}(?:\.[0-9]+)?)$"));
static EMPTY_BRACKETS: LazyLock<Regex> = LazyLock::new(|| regex(r"\(\s*\)|\[\s*\]"));
static TRAILING_JUNK: LazyLock<Regex> =
    LazyLock::new(|| regex(r"[\s,.:;_\-\x{2013}\x{2014}(\[]+$"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| regex(r"\s+"));

/// Takes a volume number off a search query: the title is the series, the number is which book
/// of it the file is.
pub fn split_volume(query: &str) -> (String, String) {
    let Some(captures) = VOLUME.captures(query) else {
        return (query.trim().to_string(), String::new());
    };
    let whole = captures.get(0).expect("whole match");
    let rest = format!("{} {}", &query[..whole.start()], &query[whole.end()..]);
    let rest = EMPTY_BRACKETS.replace_all(&rest, " ");
    let rest = SPACES.replace_all(&rest, " ");
    let rest = TRAILING_JUNK.replace_all(rest.trim(), "").into_owned();
    if rest.is_empty() {
        return (query.trim().to_string(), String::new());
    }
    (rest, captures[1].to_string())
}

/// A Yen Press title taken apart: "Spice and Wolf, Vol. 20 (light novel): Spring Log III" is the
/// series "Spice and Wolf", volume 20, format "light novel" and subtitle "Spring Log III".
#[derive(Debug, Default, PartialEq)]
pub struct TitleParts {
    /// The title without the subtitle: "Spice and Wolf, Vol. 20 (light novel)".
    pub main: String,
    pub series: String,
    pub volume: String,
    pub format: String,
    pub subtitle: String,
}

static TITLE_VOLUME: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)^(.+?)(?:,\s*|:\s*|\s+)(?:vol\.|volume)\s*0*([0-9]{1,4}(?:\.[0-9]+)?)(?-u:\b)(.*)$")
});
static FORMAT: LazyLock<Regex> = LazyLock::new(|| regex(r"^\s*\(([^)]*)\)"));
static SUBTITLE: LazyLock<Regex> = LazyLock::new(|| regex(r"^\s*:\s*(.+)$"));
static TRAILING_FORMAT: LazyLock<Regex> = LazyLock::new(|| regex(r"\s*\(([^)]*)\)\s*$"));

pub fn parse_title(title: &str) -> TitleParts {
    let title = title.trim();
    let Some(captures) = TITLE_VOLUME.captures(title) else {
        // No volume: a one-shot, an artbook. A trailing "(manga)" says the format.
        let (series, format) = match TRAILING_FORMAT.captures(title) {
            Some(c) => (
                title[..c.get(0).expect("whole match").start()].to_string(),
                c[1].to_string(),
            ),
            None => (title.to_string(), String::new()),
        };
        return TitleParts {
            main: title.to_string(),
            series,
            format,
            ..TitleParts::default()
        };
    };
    let mut rest = captures.get(3).map_or("", |m| m.as_str());
    let mut format = String::new();
    if let Some(c) = FORMAT.captures(rest) {
        format = c[1].trim().to_string();
        rest = &rest[c.get(0).expect("whole match").end()..];
    }
    let subtitle = SUBTITLE
        .captures(rest)
        .map(|c| c[1].trim().to_string())
        .unwrap_or_default();
    let main = if subtitle.is_empty() {
        title.to_string()
    } else {
        title[..title.len() - rest.len()].trim_end().to_string()
    };
    TitleParts {
        main,
        series: captures[1].trim().to_string(),
        volume: captures[2].to_string(),
        format,
        subtitle,
    }
}

/// `comic` for manga, manhwa and comics, `book` for novels, `audiobook` for Yen Audio. An ebook is
/// filed under "Digital", so its title and imprint say which it is.
pub fn media_of(kind: &str, title: &str, imprint: &str) -> &'static str {
    match kind.trim_start_matches("books-") {
        "audio" | "audio-books" => "audiobook",
        "light-novels" => "book",
        "manga" | "comics" => "comic",
        _ => {
            let format = parse_title(title).format.to_lowercase();
            if format.contains("novel") {
                "book"
            } else if format.contains("manga") || format.contains("comic") {
                "comic"
            } else if matches!(imprint, "2" | "Yen On") {
                "book"
            } else {
                "comic"
            }
        }
    }
}

/// English, except the few Spanish editions: "Solo Leveling, Vol. 1 (Spanish Edition Comic)".
pub fn language_of(title: &str) -> &'static str {
    if parse_title(title)
        .format
        .to_lowercase()
        .contains("spanish edition")
    {
        "es"
    } else {
        "en"
    }
}

/// Lower case, "&" read as "and", everything that is not a letter or digit a single space:
/// "86--EIGHTY-SIX" and "86 Eighty Six" are the same.
pub fn normalize(text: &str) -> String {
    let text = text.to_lowercase().replace('&', " and ");
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out.trim().to_string()
}

fn same_number(a: &str, b: &str) -> bool {
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The hits worth reading, best first. With a volume in the query, only that volume of the
/// matching series; without, the first volume (or a one-shot) of each. Print editions come before
/// their ebook, which is left out when the print one is there.
pub fn rank_hits<'a>(hits: &'a [Hit], query: &str, media: &str) -> Vec<&'a Hit> {
    let (title, volume) = split_volume(query);
    let wanted = normalize(&title);
    let whole = normalize(query);
    if wanted.is_empty() {
        return Vec::new();
    }
    let wanted_words: Vec<&str> = wanted.split(' ').collect();
    // "Kiniro Mosaic 8": a bare trailing number is the volume when a series has exactly the rest
    // of the title as its name, else part of the title ("Mob Psycho 100").
    let bare = if volume.is_empty() {
        BARE_NUMBER
            .captures(title.trim())
            .map(|c| (normalize(&c[1]), c[2].to_string()))
    } else {
        None
    };

    struct Candidate<'a> {
        hit: &'a Hit,
        score: u8,
        first: bool,
        numbered: bool,
        digital: bool,
        foreign: bool,
        rank: usize,
        media: &'static str,
    }
    let mut candidates = Vec::new();
    for (rank, hit) in hits.iter().enumerate() {
        if hit.id().is_none() {
            continue;
        }
        let hit_media = media_of(&hit.kind, &hit.title, &hit.imprint_id);
        if !media.is_empty() && media != hit_media {
            continue;
        }
        let parts = parse_title(&hit.title);
        let series = normalize(&parts.series);
        let full = normalize(&hit.title);
        let main = normalize(&parts.main);
        let numbered = bare
            .as_ref()
            .is_some_and(|(name, number)| *name == series && same_number(&parts.volume, number));
        let score = if full == whole || main == whole || numbered {
            4
        } else if series == wanted {
            3
        } else if series.starts_with(&format!("{wanted} "))
            || wanted.starts_with(&format!("{series} "))
        {
            2
        } else {
            let words: HashSet<&str> = full.split(' ').collect();
            u8::from(wanted_words.iter().all(|w| words.contains(w)))
        };
        if score == 0 {
            continue;
        }
        if !volume.is_empty() && score < 4 && !same_number(&parts.volume, &volume) {
            continue;
        }
        candidates.push(Candidate {
            hit,
            score,
            first: parts.volume.is_empty() || same_number(&parts.volume, "1"),
            numbered,
            digital: hit.kind == "books-digital",
            foreign: language_of(&hit.title) != "en",
            rank,
            media: hit_media,
        });
    }
    // A series named as asked keeps its own editions ("Collector's Edition") but not other series
    // that merely share the words.
    if candidates.iter().any(|c| c.score >= 3) {
        candidates.retain(|c| c.score >= 2);
    }
    // Without a volume asked for, a series' first volume stands for it.
    if candidates.iter().any(|c| c.numbered) {
        candidates.retain(|c| c.numbered);
    } else if volume.is_empty() && candidates.iter().any(|c| c.first) {
        candidates.retain(|c| c.first);
    }
    candidates.sort_by_key(|c| (Reverse(c.score), c.foreign, c.digital, c.rank));
    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|c| seen.insert((normalize(&c.hit.title), c.media)))
        .map(|c| c.hit)
        .collect()
}

static H1: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?s)<h1 class="heading title-52[^"]*">(.*?)</h1>"#));
static CATEGORY: LazyLock<Regex> = LazyLock::new(|| regex(r#"href="/category/([a-z-]+)""#));
static CREDIT: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?s)<p[^>]*>\s*([^<:]+?)\s*:\s*<span>(.*?)</span>"));
static H2: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)<h2\b.*?</h2>"));
static COVER: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?s)class="book-cover-img[^"]*">\s*<img[^>]*?data-src="([^"]+)""#));
static GENRE: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"<a [^>]*class="white-label"[^>]*>([^<]+)</a>"#));
static DETAIL: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?s)<span[^>]*>\s*([^<]+?)\s*</span>\s*<p class="info">(.*?)</p>"#));
static NUMBER: LazyLock<Regex> = LazyLock::new(|| regex(r"[0-9]+"));
static BREAK: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)<br\s*/?>"));
static PARAGRAPH_END: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)</p\s*>"));
static TAG: LazyLock<Regex> = LazyLock::new(|| regex(r"<[^>]*>"));
static BLANK_LINES: LazyLock<Regex> = LazyLock::new(|| regex(r"\n{3,}"));
static DATE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^([A-Za-z]{3})[a-z]*\.?\s+([0-9]{1,2}),\s*([0-9]{4})$"));

/// The text between `start` and the next `end` after it.
fn section<'a>(html: &'a str, start: &str, end: &str) -> &'a str {
    let Some(from) = html.find(start) else {
        return "";
    };
    let rest = &html[from..];
    rest.find(end).map_or(rest, |to| &rest[..to])
}

fn text(html: &str) -> String {
    let decoded =
        html_escape::decode_html_entities(&TAG.replace_all(html, "")).replace('\u{a0}', " ");
    SPACES.replace_all(&decoded, " ").trim().to_string()
}

/// HTML paragraphs as plain text: the page's own line wrapping is undone, paragraphs and line
/// breaks are kept.
fn plain_text(html: &str) -> String {
    let flat = SPACES.replace_all(html, " ");
    let broken = BREAK.replace_all(&flat, "\n");
    let broken = PARAGRAPH_END.replace_all(&broken, "\n\n");
    let stripped = TAG.replace_all(&broken, "");
    let decoded = html_escape::decode_html_entities(&stripped).replace('\u{a0}', " ");
    let lines: Vec<&str> = decoded.split('\n').map(str::trim).collect();
    BLANK_LINES
        .replace_all(&lines.join("\n"), "\n\n")
        .trim()
        .to_string()
}

fn iso_date(date: &str) -> String {
    let Some(c) = DATE.captures(date.trim()) else {
        return String::new();
    };
    let month = match c[1].to_lowercase().as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return String::new(),
    };
    let day: u32 = c[2].parse().unwrap_or(0);
    if day == 0 || day > 31 {
        return String::new();
    }
    format!("{}-{month:02}-{day:02}", &c[3])
}

/// Reads a title page. `None` when it does not look like one, so a change in Yen Press's markup
/// shows as a failure, never as an empty record.
pub fn parse_page(html: &str) -> Option<Page> {
    let title = text(&H1.captures(html)?[1]);
    if title.is_empty() {
        return None;
    }
    let category = CATEGORY
        .captures(section(html, "class=\"breadcrumbs white", "</div>"))
        .map(|c| c[1].to_string())
        .unwrap_or_default();
    let credits = CREDIT
        .captures_iter(section(
            html,
            "class=\"story-details desktop-only",
            "</div>",
        ))
        .map(|c| (text(&c[1]), text(&c[2])))
        .filter(|(label, name)| !label.is_empty() && !name.is_empty())
        .collect();
    let blurb = section(html, "class=\"content-heading-txt\"", "</div>");
    let description =
        plain_text(&H2.replace_all(blurb.split_once('>').map_or("", |(_, inner)| inner), ""));
    let cover = COVER
        .captures(html)
        .map(|c| html_escape::decode_html_entities(&c[1]).into_owned())
        .unwrap_or_default();
    let mut genres: Vec<String> = Vec::new();
    for c in GENRE.captures_iter(section(
        html,
        "class=\"detail-labels desktop-only",
        "</div>",
    )) {
        let genre = text(&c[1]);
        if !genre.is_empty() && !genres.contains(&genre) {
            genres.push(genre);
        }
    }

    let mut page = Page {
        title,
        category,
        credits,
        description,
        cover,
        genres,
        ..Page::default()
    };
    // The first block of details is the edition the page is for; the next, its other format.
    for c in DETAIL.captures_iter(section(
        html,
        "<div class=\"detail-info",
        "class=\"social-share",
    )) {
        let value = text(&c[2]);
        match text(&c[1]).as_str() {
            "Series" => page.series = value,
            "Page Count" => {
                page.pages = NUMBER
                    .find(&value)
                    .and_then(|n| n.as_str().parse().ok())
                    .filter(|n| *n > 0)
            }
            "ISBN" => page.isbn = value.chars().filter(char::is_ascii_digit).collect(),
            "Release Date" => page.release_date = iso_date(&value),
            "Age Rating" => page.age_rating = value,
            "Imprint" => page.imprint = value,
            _ => {}
        }
    }
    Some(page)
}

/// Rated M: Yen Press's 18+ books.
pub fn is_adult(page: &Page) -> bool {
    let rating = page.age_rating.to_lowercase();
    rating.contains("18+") || rating.contains("mature")
}

fn credit_kind(label: &str) -> Credit {
    let label = label.to_lowercase();
    if label.starts_with("read by") || label.starts_with("narrat") {
        Credit::Narrator
    } else if label.contains("design") || label.contains("translat") || label.contains("letter") {
        // Character and cover designers, translators, letterers.
        Credit::Other
    } else if label.starts_with("art") || label.starts_with("illustrat") {
        Credit::Artist
    } else if [
        "author", "story", "original", "created", "creator", "writ", "script", "adapt",
    ]
    .iter()
    .any(|prefix| label.starts_with(prefix))
    {
        Credit::Writer
    } else {
        // Editors and anything else.
        Credit::Other
    }
}

#[derive(PartialEq)]
enum Credit {
    Writer,
    Artist,
    Narrator,
    Other,
}

/// The names credited with any of `kinds`, in the page's order, each once.
fn credited(page: &Page, kinds: &[Credit]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for (label, name) in &page.credits {
        if kinds.contains(&credit_kind(label)) && !names.contains(name) {
            names.push(name.clone());
        }
    }
    names
}

pub fn map_page(page: &Page, id: &str, site: &str) -> BookMetadata {
    let parts = parse_title(&page.title);
    let media_type = media_of(&page.category, &page.title, &page.imprint);
    // A comic's artist is one of its authors; a novel's is its illustrator.
    let mut authors = if media_type == "comic" {
        credited(page, &[Credit::Writer, Credit::Artist])
    } else {
        credited(page, &[Credit::Writer])
    };
    if authors.is_empty() {
        authors = credited(page, &[Credit::Artist]);
    }
    let mut genres = page.genres.clone();
    if is_adult(page) && !genres.iter().any(|g| g == ADULT_GENRE) {
        genres.push(ADULT_GENRE.to_string());
    }
    let series = if page.series.is_empty() {
        parts.series.clone()
    } else {
        page.series.clone()
    };
    BookMetadata {
        media_type,
        provider_id: id.to_string(),
        title: parts.main,
        subtitle: parts.subtitle,
        authors,
        narrators: credited(page, &[Credit::Narrator]),
        publisher: if page.imprint.is_empty() {
            PUBLISHER.to_string()
        } else {
            page.imprint.clone()
        },
        published_year: page.release_date.get(..4).unwrap_or_default().to_string(),
        description: page.description.clone(),
        cover: page.cover.clone(),
        isbn13: checked_isbn(&page.isbn),
        genres,
        series: vec![SeriesEntry {
            series,
            sequence: parts.volume,
        }],
        language_code: language_of(&page.title),
        pages: page.pages,
        published_date: page.release_date.clone(),
        url: format!("{site}/titles/{id}"),
    }
}

/// A record from the search answer alone, for when the title page could not be read.
pub fn map_hit(hit: &Hit, site: &str) -> Option<BookMetadata> {
    let id = hit.id()?;
    let parts = parse_title(&hit.title);
    Some(BookMetadata {
        media_type: media_of(&hit.kind, &hit.title, &hit.imprint_id),
        provider_id: id.to_string(),
        title: parts.main,
        subtitle: parts.subtitle,
        authors: Vec::new(),
        narrators: Vec::new(),
        publisher: PUBLISHER.to_string(),
        published_year: String::new(),
        description: String::new(),
        cover: hit.image.clone(),
        isbn13: checked_isbn(&hit.isbn),
        genres: Vec::new(),
        series: vec![SeriesEntry {
            series: parts.series,
            sequence: parts.volume,
        }],
        language_code: language_of(&hit.title),
        pages: None,
        published_date: String::new(),
        url: format!("{site}/titles/{id}"),
    })
}

fn checked_isbn(isbn: &str) -> String {
    if valid_isbn13(isbn) {
        isbn.to_string()
    } else {
        String::new()
    }
}

fn valid_isbn13(isbn: &str) -> bool {
    isbn.len() == 13
        && isbn.bytes().all(|b| b.is_ascii_digit())
        && isbn
            .bytes()
            .enumerate()
            .map(|(i, b)| u32::from(b - b'0') * if i % 2 == 0 { 1 } else { 3 })
            .sum::<u32>()
            % 10
            == 0
}

/// An ISBN-10 or ISBN-13 as ISBN-13, or `None` when `text` is not one.
pub fn isbn13(text: &str) -> Option<String> {
    let compact: String = text
        .chars()
        .filter(|c| !matches!(c, '-' | ' '))
        .collect::<String>()
        .to_uppercase();
    match compact.len() {
        13 if valid_isbn13(&compact) => Some(compact),
        10 => {
            let body = &compact[..9];
            let check = match compact.as_bytes()[9] {
                b'X' => 10,
                b if b.is_ascii_digit() => u32::from(b - b'0'),
                _ => return None,
            };
            if !body.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let sum: u32 = body
                .bytes()
                .enumerate()
                .map(|(i, b)| u32::from(b - b'0') * (10 - i as u32))
                .sum::<u32>()
                + check;
            if !sum.is_multiple_of(11) {
                return None;
            }
            let stem = format!("978{body}");
            let total: u32 = stem
                .bytes()
                .enumerate()
                .map(|(i, b)| u32::from(b - b'0') * if i % 2 == 0 { 1 } else { 3 })
                .sum();
            Some(format!("{stem}{}", (10 - total % 10) % 10))
        }
        _ => None,
    }
}

/// Whether one of the record's authors or narrators is the asked-for person, names in any order.
pub fn author_matches(book: &BookMetadata, author: &str) -> bool {
    let wanted: HashSet<String> = normalize(author).split(' ').map(str::to_string).collect();
    if wanted.iter().all(String::is_empty) {
        return false;
    }
    book.authors.iter().chain(&book.narrators).any(|name| {
        let words: HashSet<String> = normalize(name).split(' ').map(str::to_string).collect();
        wanted.is_subset(&words) || words.is_subset(&wanted)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yenpress::parse_hits;

    const SITE: &str = "https://yenpress.com";

    fn page(name: &str) -> Page {
        let html =
            std::fs::read_to_string(format!("{}/testdata/{name}", env!("CARGO_MANIFEST_DIR")))
                .unwrap();
        parse_page(&html).expect("a title page")
    }

    fn hits(name: &str) -> Vec<Hit> {
        let body =
            std::fs::read(format!("{}/testdata/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        parse_hits(&body).unwrap()
    }

    #[test]
    fn splits_a_volume_off_the_query() {
        assert_eq!(
            split_volume("Spice and Wolf Vol. 3"),
            ("Spice and Wolf".into(), "3".into())
        );
        assert_eq!(
            split_volume("Spice and Wolf, v03"),
            ("Spice and Wolf".into(), "3".into())
        );
        assert_eq!(
            split_volume("Mob Psycho 100"),
            ("Mob Psycho 100".into(), String::new())
        );
    }

    #[test]
    fn takes_a_title_apart() {
        assert_eq!(
            parse_title("Spice and Wolf, Vol. 20 (light novel): Spring Log III"),
            TitleParts {
                main: "Spice and Wolf, Vol. 20 (light novel)".into(),
                series: "Spice and Wolf".into(),
                volume: "20".into(),
                format: "light novel".into(),
                subtitle: "Spring Log III".into(),
            }
        );
        let parts = parse_title("How NOT to Summon a Demon Lord: Volume 9 (Light Novel)");
        assert_eq!(
            (
                parts.series.as_str(),
                parts.volume.as_str(),
                parts.subtitle.as_str()
            ),
            ("How NOT to Summon a Demon Lord", "9", "")
        );
        let parts = parse_title("Overlord: The Undead King Oh!, Vol. 7");
        assert_eq!(
            (parts.series.as_str(), parts.volume.as_str()),
            ("Overlord: The Undead King Oh!", "7")
        );
        let parts = parse_title("Keito Koume Illustrations Spice & Wolf: The Tenth Year Calvados");
        assert_eq!(
            (
                parts.series.as_str(),
                parts.volume.as_str(),
                parts.subtitle.as_str()
            ),
            (
                "Keito Koume Illustrations Spice & Wolf: The Tenth Year Calvados",
                "",
                ""
            )
        );
    }

    #[test]
    fn tells_manga_from_novels_and_audio() {
        assert_eq!(
            media_of("books-manga", "Spice and Wolf, Vol. 3 (manga)", "1"),
            "comic"
        );
        assert_eq!(
            media_of("books-comics", "Solo Leveling, Vol. 1 (comic)", "5"),
            "comic"
        );
        assert_eq!(
            media_of("books-light-novels", "Spice and Wolf, Vol. 3", "2"),
            "book"
        );
        assert_eq!(
            media_of("books-audio", "Spice and Wolf, Vol. 1", "3"),
            "audiobook"
        );
        assert_eq!(
            media_of("books-digital", "Spice and Wolf, Vol. 3 (light novel)", "2"),
            "book"
        );
        assert_eq!(
            media_of(
                "digital-ebooks",
                "Spice and Wolf, Vol. 3 (manga)",
                "Yen Press"
            ),
            "comic"
        );
        assert_eq!(media_of("books-digital", "Some Novel, Vol. 1", "2"), "book");
    }

    #[test]
    fn ranks_the_asked_for_volume_print_first() {
        let hits = hits("search-spice-and-wolf-vol-3.json");
        let ranked: Vec<&str> = rank_hits(&hits, "Spice and Wolf Vol. 3", "")
            .iter()
            .map(|h| h.url.as_str())
            .collect();
        assert_eq!(
            ranked,
            [
                "/titles/9780316102346-spice-and-wolf-vol-3-manga",
                "/titles/9780759531079-spice-and-wolf-vol-3-light-novel",
                "/titles/9798855417630-spice-and-wolf-collector-s-edition-vol-3-manga"
            ]
        );
        let novels = rank_hits(&hits, "Spice and Wolf v03", "book");
        assert_eq!(novels.len(), 1);
        assert_eq!(novels[0].isbn, "9780759531079");
    }

    #[test]
    fn a_plain_title_gives_first_volumes() {
        let hits = hits("search-spice-and-wolf-vol-1.json");
        let ranked = rank_hits(&hits, "Spice and Wolf", "");
        let titles: Vec<&str> = ranked.iter().map(|h| h.title.as_str()).collect();
        assert_eq!(
            titles[..2],
            [
                "Spice and Wolf, Vol. 1 (manga)",
                "Spice and Wolf, Vol. 1 (light novel)"
            ]
        );
        assert!(ranked
            .iter()
            .all(|h| h.kind != "books-digital" && parse_title(&h.title).volume == "1"));
    }

    #[test]
    fn spanish_editions_come_after_english_ones() {
        let hits = hits("search-solo-leveling-vol-1.json");
        let ranked: Vec<&str> = rank_hits(&hits, "Solo Leveling Vol. 1", "")
            .iter()
            .map(|h| h.title.as_str())
            .collect();
        assert_eq!(
            ranked,
            [
                "Solo Leveling, Vol. 1 (novel)",
                "Solo Leveling, Vol. 1 (comic)",
                "Solo Leveling, Vol. 1 (Spanish Edition Comic)",
                // A spin-off, after the series itself.
                "Solo Leveling: Ragnarok, Vol. 1 (comic)"
            ]
        );
        assert_eq!(language_of(ranked[2]), "es");
        assert_eq!(language_of(ranked[1]), "en");
    }

    #[test]
    fn a_bare_number_after_a_series_name_is_its_volume() {
        let hits = hits("search-kiniro-mosaic-8-vol-1.json");
        let ranked = rank_hits(&hits, "Kiniro Mosaic 8", "");
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].url, "/titles/9781975302368-kiniro-mosaic-vol-8");
        // Without the number: volume 1, and the one-shot "Kiniro Mosaic: Best Wishes".
        let titles: Vec<&str> = rank_hits(&hits, "Kiniro Mosaic", "")
            .iter()
            .map(|h| h.title.as_str())
            .collect();
        assert_eq!(
            titles,
            ["Kiniro Mosaic, Vol. 1", "Kiniro Mosaic: Best Wishes"]
        );
    }

    #[test]
    fn unrelated_titles_are_left_out() {
        let hits = hits("search-spice-and-wolf-vol-1.json");
        assert!(rank_hits(&hits, "Qwxzv Vol. 1", "").is_empty());
    }

    #[test]
    fn reads_a_manga_page() {
        let page = page("title-9780316102346-spice-and-wolf-vol-3-manga.html");
        assert_eq!(page.category, "manga");
        assert_eq!(page.series, "Spice and Wolf (manga)");
        assert_eq!(page.isbn, "9780316102346");
        assert_eq!(page.release_date, "2010-11-30");
        assert!(page.pages.is_some_and(|n| n > 100));
        let book = map_page(&page, "9780316102346-spice-and-wolf-vol-3-manga", SITE);
        assert_eq!(book.media_type, "comic");
        assert_eq!(book.title, "Spice and Wolf, Vol. 3 (manga)");
        assert_eq!(book.authors, ["Isuna Hasekura", "Keito Koume"]);
        assert_eq!(book.publisher, "Yen Press");
        assert_eq!(book.published_year, "2010");
        assert_eq!(
            book.series,
            [SeriesEntry {
                series: "Spice and Wolf (manga)".into(),
                sequence: "3".into()
            }]
        );
        assert!(book
            .cover
            .starts_with("https://images.yenpress.com/imgs/9780316102346.jpg?w=408&h=612"));
        assert!(book
            .description
            .starts_with("Lawrence and Holo are on the run"));
        assert!(!book.description.contains('\n'), "{:?}", book.description);
        assert_eq!(
            book.url,
            "https://yenpress.com/titles/9780316102346-spice-and-wolf-vol-3-manga"
        );
        // Yen Press rates the manga 18+.
        assert_eq!(page.age_rating, "18+ M (Mature)");
        assert!(book.genres.contains(&ADULT_GENRE.to_string()));
    }

    #[test]
    fn reads_a_novel_page_with_a_subtitle() {
        let page = page("title-9781975302788-spice-and-wolf-vol-20-light-novel.html");
        let book = map_page(
            &page,
            "9781975302788-spice-and-wolf-vol-20-light-novel",
            SITE,
        );
        assert_eq!(book.media_type, "book");
        assert_eq!(
            (book.title.as_str(), book.subtitle.as_str()),
            ("Spice and Wolf, Vol. 20 (light novel)", "Spring Log III")
        );
        // The translator is not an author.
        assert_eq!(book.authors, ["Isuna Hasekura"]);
        assert_eq!(book.publisher, "Yen On");
        assert_eq!(book.isbn13, "9781975302788");
        assert_eq!(book.pages, Some(216));
        assert_eq!(book.published_date, "2018-10-30");
        assert_eq!(
            book.genres,
            ["Comedy", "Drama", "Fantasy", "Romance", "Anime Tie-in"]
        );
        assert_eq!(book.series[0].series, "Spice and Wolf");
    }

    #[test]
    fn an_ebook_page_answers_its_own_isbn() {
        let page = page("title-9780316318280-spice-and-wolf-vol-3-manga.html");
        assert_eq!(page.category, "digital-ebooks");
        let book = map_page(&page, "9780316318280-spice-and-wolf-vol-3-manga", SITE);
        assert_eq!(
            (book.media_type, book.isbn13.as_str()),
            ("comic", "9780316318280")
        );
    }

    #[test]
    fn reads_a_manhwa_page_without_letterers() {
        let page = page("title-9781975319434-solo-leveling-vol-1-comic.html");
        assert!(!is_adult(&page));
        let book = map_page(&page, "9781975319434-solo-leveling-vol-1-comic", SITE);
        assert_eq!(book.media_type, "comic");
        assert_eq!(book.authors, ["Chugong", "DUBU(REDICE STUDIO)"]);
        assert_eq!(book.publisher, "Ize Press");
        assert!(!book.genres.contains(&ADULT_GENRE.to_string()));
    }

    #[test]
    fn reads_an_audiobook_page() {
        let page = page("title-9781975337193-spice-and-wolf-vol-1.html");
        let book = map_page(&page, "9781975337193-spice-and-wolf-vol-1", SITE);
        assert_eq!(book.media_type, "audiobook");
        assert_eq!(book.authors, ["Isuna Hasekura"]);
        assert_eq!(book.narrators, ["J. Michael Tatum"]);
        assert_eq!(book.publisher, "Yen Audio");
        assert_eq!(book.published_date, "2022-03-15");
    }

    #[test]
    fn a_novel_illustrator_is_not_an_author() {
        let credits = |pairs: &[(&str, &str)]| Page {
            title: "Overlord, Vol. 5 (light novel): The Men of the Kingdom Part I".into(),
            category: "light-novels".into(),
            credits: pairs
                .iter()
                .map(|(l, n)| (l.to_string(), n.to_string()))
                .collect(),
            ..Page::default()
        };
        let novel = credits(&[("Author", "Kugane Maruyama"), ("Artist", "so-bin")]);
        assert_eq!(map_page(&novel, "x", SITE).authors, ["Kugane Maruyama"]);
        let artbook = credits(&[("Artist", "so-bin"), ("Character Design", "Someone")]);
        assert_eq!(map_page(&artbook, "x", SITE).authors, ["so-bin"]);
    }

    #[test]
    fn a_page_without_a_title_is_not_read() {
        assert_eq!(parse_page("<html><body>Maintenance</body></html>"), None);
    }

    #[test]
    fn isbns() {
        assert_eq!(
            isbn13("978-0-316-31828-0").as_deref(),
            Some("9780316318280")
        );
        assert_eq!(isbn13("0759531072").as_deref(), Some("9780759531079"));
        assert_eq!(isbn13("9780316318281"), None);
        assert_eq!(isbn13("075953107Z"), None);
        assert_eq!(isbn13("0759531073"), None);
        assert_eq!(isbn13("Spice and Wolf"), None);
    }

    #[test]
    fn ids() {
        assert!(valid_id("9780316102346-spice-and-wolf-vol-3-manga"));
        for id in [
            "9780316102346",
            "conformance-unknown-id",
            "9780316102346-Spice",
            "9780316102346-a/../b",
            "123-abc",
        ] {
            assert!(!valid_id(id), "{id}");
        }
        assert!(!valid_id(&format!("9780316102346-{}", "a".repeat(300))));
    }
}
