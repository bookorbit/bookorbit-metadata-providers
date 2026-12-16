use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use scraper::{ElementRef, Html, Node, Selector};
use serde::Serialize;

pub const PUBLISHER: &str = "Seven Seas Entertainment";

/// The spec's schema. Fields after the blank line are proposed extensions that a client which
/// does not know them ignores.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BookMetadata {
    pub media_type: &'static str,
    pub provider_id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    pub publisher: &'static str,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub published_year: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cover: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub isbn13: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub isbn10: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub series: Vec<SeriesEntry>,
    pub language_code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,

    #[serde(skip_serializing_if = "String::is_empty")]
    pub published_date: String,
    pub url: String,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct SeriesEntry {
    pub series: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sequence: String,
}

/// What a series page says about the series and each of its volumes.
#[derive(Debug, Default)]
pub struct SeriesPage {
    pub name: String,
    pub labels: Labels,
    pub creators: Vec<String>,
    pub genres: Vec<String>,
    pub description: String,
    pub volumes: Vec<Volume>,
}

/// One volume as its series page lists it: everything but the page count and its own blurb.
#[derive(Debug, Default)]
pub struct Volume {
    pub slug: String,
    pub title: String,
    pub cover: String,
    pub release_date: String,
    pub format: String,
    pub isbn13: String,
}

/// A book (volume) page.
#[derive(Debug, Default)]
pub struct BookPage {
    pub slug: String,
    pub title: String,
    pub cover: String,
    pub labels: Labels,
    pub series_name: String,
    pub series_slug: String,
    pub creators: Vec<String>,
    pub release_date: String,
    pub format: String,
    pub pages: Option<u32>,
    pub isbn13: String,
    pub description: String,
}

/// The coloured badges under a cover: the imprint (Ghost Ship, Steamship, Airship and others)
/// and the age rating.
#[derive(Debug, Default, Clone)]
pub struct Labels {
    pub imprints: Vec<String>,
    pub age_rating: String,
    /// Ghost Ship is Seven Seas' 18+ imprint.
    pub adult: bool,
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

fn selector(css: &str) -> Selector {
    Selector::parse(css).expect("valid selector")
}

// "Berserk Vol. 3", "Berserk v03", "Berserk volume 3", "One Piece #3". A bare trailing number is
// left alone, since it is as often part of a title ("Mob Psycho 100").
static VOLUME: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)(?:(?-u:\b)(?:vol(?:ume)?|v)\.?\s*|#\s*)0*([0-9]{1,4}(?:\.[0-9]+)?)(?-u:\b)")
});
// How Seven Seas numbers its own books: "… Vol. 3", "… (Book 1)".
static BOOK_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)(?-u:\b)(?:vol(?:ume)?\.?|book)\s*0*([0-9]{1,4}(?:\.[0-9]+)?)(?-u:\b)")
});
static EMPTY_BRACKETS: LazyLock<Regex> = LazyLock::new(|| regex(r"\(\s*\)|\[\s*\]"));
static TRAILING_JUNK: LazyLock<Regex> =
    LazyLock::new(|| regex(r"[\s,.:;_\-\x{2013}\x{2014}(\[]+$"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| regex(r"\s+"));
static FORMAT_SUFFIX: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)\s*\((?:manga|light novel|novel|comic|webtoon|graphic novel)\)\s*$")
});
static DATE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"([A-Za-z]{3})[A-Za-z]*\.?\s+([0-9]{1,2}),\s*([0-9]{4})"));
static PAGE_SLUG: LazyLock<Regex> =
    LazyLock::new(|| regex(r"/(books|series|tag)/([^/?#]+)/?(?:[?#].*)?$"));

/// Tags Seven Seas files under "Genre(s)" that say what a book is, not what it is about.
const NOT_GENRES: &[&str] = &[
    "light-novels",
    "novel",
    "manga",
    "audiobook",
    "airship",
    "digital-exclusive",
    "new-license",
    "news",
    "anime-adapted",
];

/// The site draws each age rating from its CSS; these are the words it shows.
const AGE_RATINGS: &[(&str, &str)] = &[
    ("allages", "All Ages"),
    ("tenplus", "Ages 10+"),
    ("teen", "Teen (13+)"),
    ("olderteen", "Older Teen"),
    ("olderteen15", "Older Teen (15+)"),
    ("olderteen16", "Older Teen (16+)"),
    ("orderteen16", "Older Teen (16+)"),
    ("olderteen17", "Older Teen (17+)"),
    ("forreaders17", "For Readers 17+"),
    ("mature", "Mature"),
];

/// Takes a volume number off a search query: the series is what the site's search knows, the
/// number is which book of it the file is.
pub fn split_volume(query: &str) -> (String, String) {
    let Some(captures) = VOLUME.captures(query) else {
        return (query.to_string(), String::new());
    };
    let whole = captures.get(0).expect("whole match");
    let rest = format!("{} {}", &query[..whole.start()], &query[whole.end()..]);
    let rest = EMPTY_BRACKETS.replace_all(&rest, " ");
    let rest = SPACES.replace_all(&rest, " ");
    let rest = TRAILING_JUNK.replace_all(rest.trim(), "").into_owned();
    if rest.is_empty() {
        return (query.to_string(), String::new());
    }
    (rest, normalize_number(&captures[1]))
}

/// "03" and "3.0" are volume 3.
fn normalize_number(number: &str) -> String {
    let number = number.trim_start_matches('0');
    let number = match number.split_once('.') {
        Some((whole, fraction)) if fraction.chars().all(|c| c == '0') => whole,
        _ => number,
    };
    if number.is_empty() || number.starts_with('.') {
        format!("0{number}")
    } else {
        number.to_string()
    }
}

/// The volume number in one of Seven Seas' own book titles, or empty for a one-shot.
pub fn volume_number(title: &str) -> String {
    BOOK_NUMBER
        .captures(title)
        .map(|captures| normalize_number(&captures[1]))
        .unwrap_or_default()
}

/// A digital-only edition, which the site lists beside the print one of the same volume.
pub fn is_ebook(title: &str) -> bool {
    title.to_lowercase().contains("[ebook]")
}

/// Light novels and prose are books; manga, manhwa, webtoons and graphic novels are comics.
pub fn media_type_of(format: &str) -> &'static str {
    let format = format.to_lowercase();
    if format.contains("novel") && !format.contains("graphic") {
        "book"
    } else {
        "comic"
    }
}

/// "Berserk of Gluttony (Light Novel)" is the light novel series of "Berserk of Gluttony".
pub fn without_format(name: &str) -> String {
    FORMAT_SUFFIX.replace(name, "").trim().to_string()
}

/// Lowercase words of a title, for comparing against what was asked for.
pub fn title_words(title: &str) -> Vec<String> {
    title
        .replace('×', " x ")
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// The series is named exactly as asked, with or without its "(Manga)" / "(Light Novel)" tail.
pub fn names_exactly(name: &str, query: &str) -> bool {
    let wanted = title_words(query);
    !wanted.is_empty()
        && (title_words(name) == wanted || title_words(&without_format(name)) == wanted)
}

/// The name shares a whole, significant word with the query, so a search hit that matched only
/// in its blurb is not taken for the series asked for.
pub fn shares_a_word(name: &str, query: &str) -> bool {
    let wanted = title_words(query);
    let significant: Vec<&String> = wanted.iter().filter(|w| w.chars().count() >= 3).collect();
    let wanted: Vec<&String> = if significant.is_empty() {
        wanted.iter().collect()
    } else {
        significant
    };
    let words = title_words(name);
    wanted.iter().any(|w| words.contains(w))
}

/// Every word of the asked-for author is in one creator's name, in any order: the site writes
/// some creators family name first ("Isshiki Ichika").
pub fn author_matches(creators: &[String], author: &str) -> bool {
    let wanted = name_words(author);
    if wanted.is_empty() {
        return true;
    }
    creators.iter().any(|name| {
        let words = name_words(name);
        if words.concat() == wanted.concat() {
            return true;
        }
        let have: HashSet<String> = words.into_iter().collect();
        wanted.iter().all(|word| have.contains(word))
    })
}

fn name_words(name: &str) -> Vec<String> {
    name.to_lowercase()
        .split(|c: char| !c.is_alphabetic() && !c.is_ascii_digit())
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

/// WordPress' REST API hands out titles with HTML entities: "Haganai: I Don&#8217;t …".
pub fn decode_html(text: &str) -> String {
    let fragment = Html::parse_fragment(text);
    collapse(&fragment.root_element().text().collect::<String>())
}

fn collapse(text: &str) -> String {
    SPACES.replace_all(text, " ").trim().to_string()
}

/// "May 25, 2021" and "Mar 02, 2021" read as "2021-05-25" and "2021-03-02".
pub fn parse_date(text: &str) -> String {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let Some(captures) = DATE.captures(text) else {
        return String::new();
    };
    let Some(month) = MONTHS.iter().position(|m| *m == captures[1].to_lowercase()) else {
        return String::new();
    };
    let day: u32 = captures[2].parse().unwrap_or(0);
    if !(1..=31).contains(&day) {
        return String::new();
    }
    format!("{}-{:02}-{day:02}", &captures[3], month + 1)
}

/// An ISBN-13 from whatever the page or the client wrote: hyphens, spaces, an ISBN-10. Empty
/// when it is not a valid ISBN.
pub fn isbn13(raw: &str) -> String {
    let compact: String = raw
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == 'X' || *c == 'x')
        .collect::<String>()
        .to_uppercase();
    match compact.len() {
        13 if compact.chars().all(|c| c.is_ascii_digit())
            && isbn13_check(&compact[..12]) == compact.as_bytes()[12] - b'0' =>
        {
            compact
        }
        10 if isbn10_check(&compact[..9]) == compact.chars().last() => {
            let body = format!("978{}", &compact[..9]);
            let check = isbn13_check(&body);
            format!("{body}{check}")
        }
        _ => String::new(),
    }
}

/// The ISBN-10 of a 978 ISBN-13; 979 numbers have none.
pub fn isbn10(isbn13: &str) -> String {
    match isbn13.strip_prefix("978") {
        Some(rest) if rest.len() == 10 => {
            let body = &rest[..9];
            isbn10_check(body)
                .map(|check| format!("{body}{check}"))
                .unwrap_or_default()
        }
        _ => String::new(),
    }
}

fn isbn13_check(first12: &str) -> u8 {
    let sum: u32 = first12
        .bytes()
        .enumerate()
        .map(|(i, b)| u32::from(b - b'0') * if i % 2 == 0 { 1 } else { 3 })
        .sum();
    ((10 - sum % 10) % 10) as u8
}

fn isbn10_check(first9: &str) -> Option<char> {
    if first9.len() != 9 || !first9.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let sum: u32 = first9
        .bytes()
        .enumerate()
        .map(|(i, b)| u32::from(b - b'0') * (10 - i as u32))
        .sum();
    match (11 - sum % 11) % 11 {
        10 => Some('X'),
        check => char::from_digit(check, 10),
    }
}

/// Registrant ranges of the English-language and US groups, from the International ISBN
/// Agency's RangeMessage of 2026-12-16: the last seven-digit value of each range and the
/// registrant's length (0: not in use). Seven Seas publishes under 978-1 and 979-8.
const RANGES: &[(&str, &[(u32, usize)])] = &[
    (
        "9780",
        &[
            (1999999, 2),
            (2279999, 3),
            (2289999, 4),
            (3689999, 3),
            (3699999, 4),
            (6389999, 3),
            (6397999, 4),
            (6399999, 7),
            (6449999, 3),
            (6459999, 7),
            (6479999, 3),
            (6489999, 7),
            (6549999, 3),
            (6559999, 4),
            (6999999, 3),
            (8499999, 4),
            (8999999, 5),
            (9003709, 6),
            (9003719, 7),
            (9499999, 6),
            (9999999, 7),
        ],
    ),
    (
        "9781",
        &[
            (99999, 3),
            (299999, 2),
            (349999, 3),
            (399999, 4),
            (459999, 3),
            (469999, 4),
            (479999, 3),
            (499999, 4),
            (599999, 2),
            (643249, 0),
            (699999, 7),
            (999999, 4),
            (3979999, 3),
            (5499999, 4),
            (6499999, 5),
            (6799999, 4),
            (6859999, 5),
            (7139999, 4),
            (7169999, 3),
            (7319999, 4),
            (7399999, 7),
            (7619999, 5),
            (7634999, 4),
            (7649999, 7),
            (7749999, 5),
            (7753999, 7),
            (7763999, 5),
            (7764999, 7),
            (7769999, 5),
            (7782999, 7),
            (7899999, 5),
            (7999999, 4),
            (8379999, 5),
            (8384999, 7),
            (8671999, 5),
            (8675999, 4),
            (8697999, 5),
            (9159999, 6),
            (9165059, 7),
            (9168699, 6),
            (9169079, 7),
            (9191639, 6),
            (9195649, 7),
            (9195999, 6),
            (9196549, 7),
            (9729999, 6),
            (9877999, 4),
            (9911499, 6),
            (9911999, 7),
            (9989899, 6),
            (9999999, 7),
        ],
    ),
    (
        "9798",
        &[
            (299999, 0),
            (349999, 3),
            (1199999, 0),
            (1999999, 4),
            (2399999, 3),
            (8849999, 4),
            (9099999, 5),
            (9399999, 0),
            (9499999, 5),
            (9699999, 6),
            (9789999, 0),
            (9999999, 7),
        ],
    ),
];

/// The ISBN as Seven Seas prints it, "978-1-64827-208-0": the site's search finds a book by its
/// ISBN only when it is written the same way.
pub fn hyphenate(isbn13: &str) -> Option<String> {
    if isbn13.len() != 13 || !isbn13.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (_, rules) = RANGES
        .iter()
        .find(|(prefix, _)| isbn13.starts_with(prefix))?;
    let value: u32 = isbn13[4..11].parse().ok()?;
    let (_, length) = rules.iter().find(|(last, _)| value <= *last)?;
    if *length == 0 {
        return None;
    }
    Some(format!(
        "{}-{}-{}-{}-{}",
        &isbn13[..3],
        &isbn13[3..4],
        &isbn13[4..4 + length],
        &isbn13[4 + length..12],
        &isbn13[12..]
    ))
}

/// The slug of a `/books/…/`, `/series/…/` or `/tag/…/` link, if it is one of those.
pub fn slug_of(href: &str, kind: &str) -> Option<String> {
    PAGE_SLUG
        .captures(href)
        .filter(|captures| &captures[1] == kind)
        .map(|captures| captures[2].to_string())
}

/// The name after "Series:" or "Book:" in the page's heading, if the page is one of those.
fn heading(doc: &Html, kind: &str) -> Option<String> {
    let topper = doc.select(&selector("h2.topper")).next()?;
    let text = collapse(&topper.text().collect::<String>());
    let (label, name) = text.split_once(':')?;
    (label.trim() == kind && !name.trim().is_empty()).then(|| name.trim().to_string())
}

/// The imprint and age badges inside `scope`.
fn labels(doc: &Html, scope: &str) -> Labels {
    let mut labels = Labels::default();
    for badge in doc.select(&selector(&format!("{scope} .age-rating"))) {
        let id = badge.value().attr("id").unwrap_or_default();
        if let Some(block) = id.strip_suffix("-block") {
            // Siren marks a series that also has audiobooks; it is not an imprint.
            if block == "siren" {
                continue;
            }
            let name = collapse(&badge.text().collect::<String>());
            if !name.is_empty() && !labels.imprints.contains(&name) {
                labels.imprints.push(name);
            }
            labels.adult |= block == "GS";
        } else if let Some((_, label)) = AGE_RATINGS.iter().find(|(key, _)| *key == id) {
            labels.age_rating = (*label).to_string();
        }
    }
    labels
}

/// Paragraphs as plain text, a blank line apart; a `<br>` is a line break.
fn paragraphs(scope: ElementRef) -> String {
    let p = selector("p");
    let blocks: Vec<ElementRef> = scope.select(&p).collect();
    let blocks = if blocks.is_empty() {
        vec![scope]
    } else {
        blocks
    };
    blocks
        .into_iter()
        .map(|block| {
            let mut text = String::new();
            for node in block.descendants() {
                match node.value() {
                    Node::Text(t) => text.push_str(t),
                    Node::Element(e) if e.name() == "br" => text.push('\n'),
                    _ => {}
                }
            }
            text.lines()
                .map(collapse)
                .filter(|line| !line.is_empty())
                .collect::<Vec<String>>()
                .join("\n")
        })
        .filter(|text| !text.is_empty())
        .collect::<Vec<String>>()
        .join("\n\n")
}

/// `<b>Label:</b> value` pairs among `scope`'s children, as the site writes its book facts.
fn labelled_values(scope: ElementRef) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut open = false;
    for child in scope.children() {
        match child.value() {
            Node::Element(e) if e.name() == "b" || e.name() == "strong" => {
                let label = ElementRef::wrap(child)
                    .map(|b| collapse(&b.text().collect::<String>()))
                    .unwrap_or_default();
                pairs.push((
                    label.trim_end_matches(':').trim().to_string(),
                    String::new(),
                ));
                open = true;
            }
            Node::Element(e) if e.name() == "br" => open = false,
            Node::Text(t) if open => {
                if let Some((_, value)) = pairs.last_mut() {
                    value.push_str(t);
                }
            }
            _ => {}
        }
    }
    pairs
        .into_iter()
        .map(|(label, value)| {
            let value = collapse(value.trim_start().trim_start_matches(':'));
            (label.to_lowercase(), value)
        })
        .collect()
}

fn value_of<'a>(pairs: &'a [(String, String)], label: &str) -> &'a str {
    pairs
        .iter()
        .find(|(l, v)| l == label && !v.is_empty())
        .map_or("", |(_, v)| v.as_str())
}

fn unique(list: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    list.into_iter()
        .filter(|value| !value.is_empty() && seen.insert(value.to_lowercase()))
        .collect()
}

pub fn parse_series_page(html: &str) -> Option<SeriesPage> {
    let doc = Html::parse_document(html);
    let name = heading(&doc, "Series")?;
    let creators = doc
        .select(&selector("#series-meta a[href*='/creator/']"))
        .map(|a| collapse(&a.text().collect::<String>()))
        .collect();
    let genres = doc
        .select(&selector("#series-meta a[rel~='tag']"))
        .filter(|a| {
            let tag = a
                .value()
                .attr("href")
                .and_then(|href| slug_of(href, "tag"))
                .unwrap_or_default();
            !NOT_GENRES.contains(&tag.as_str())
        })
        .map(|a| collapse(&a.text().collect::<String>()))
        .collect();
    let description = doc
        .select(&selector(".series-description .entry"))
        .next()
        .map(paragraphs)
        .unwrap_or_default();
    let volumes = doc
        .select(&selector("a.series-volume"))
        .filter_map(|a| {
            let slug = slug_of(a.value().attr("href")?, "books")?;
            let title = a
                .select(&selector("h3"))
                .next()
                .map(|h| collapse(&h.text().collect::<String>()))
                .unwrap_or_default();
            let facts = labelled_values(a);
            Some(Volume {
                slug,
                title,
                cover: a
                    .select(&selector("img"))
                    .next()
                    .and_then(|img| img.value().attr("src"))
                    .filter(|src| src.starts_with("http"))
                    .unwrap_or_default()
                    .to_string(),
                release_date: parse_date(value_of(&facts, "release date")),
                format: value_of(&facts, "format").to_string(),
                isbn13: isbn13(value_of(&facts, "isbn")),
            })
        })
        .filter(|v| !v.title.is_empty())
        .collect();
    Some(SeriesPage {
        name,
        labels: labels(&doc, "#series-meta"),
        creators: unique(creators),
        genres: unique(genres),
        description,
        volumes,
    })
}

pub fn parse_book_page(slug: &str, html: &str) -> Option<BookPage> {
    let doc = Html::parse_document(html);
    let title = heading(&doc, "Book")?;
    let series_link = doc
        .select(&selector("#volume-meta a[href*='/series/']"))
        .next();
    let facts: Vec<(String, String)> = doc
        .select(&selector("#volume-meta > p"))
        .flat_map(labelled_values)
        .collect();
    // Only the "Story & Art by" credits carry this class; translators, adapters and letterers
    // are listed apart, as plain text.
    let creators = doc
        .select(&selector("#volume-meta span.creator"))
        .map(|span| collapse(&span.text().collect::<String>()))
        .collect();
    Some(BookPage {
        slug: slug.to_string(),
        title,
        cover: doc
            .select(&selector("#volume-cover img"))
            .next()
            .and_then(|img| img.value().attr("src"))
            .filter(|src| src.starts_with("http"))
            .unwrap_or_default()
            .to_string(),
        labels: labels(&doc, "#volume-cover"),
        series_name: series_link
            .map(|a| collapse(&a.text().collect::<String>()))
            .unwrap_or_default(),
        series_slug: series_link
            .and_then(|a| a.value().attr("href"))
            .and_then(|href| slug_of(href, "series"))
            .unwrap_or_default(),
        creators: unique(creators),
        release_date: parse_date(value_of(&facts, "release date")),
        format: value_of(&facts, "format").to_string(),
        pages: value_of(&facts, "page count")
            .parse::<u32>()
            .ok()
            .filter(|pages| *pages > 0),
        isbn13: isbn13(value_of(&facts, "isbn")),
        description: doc
            .select(&selector(".description-content"))
            .next()
            .map(paragraphs)
            .unwrap_or_default(),
    })
}

/// The books on the site's search results page, in its order.
pub fn parse_search_page(html: &str) -> Vec<String> {
    let doc = Html::parse_document(html);
    let slugs = doc
        .select(&selector("#content a.thumb"))
        .filter_map(|a| slug_of(a.value().attr("href")?, "books"))
        .collect();
    unique(slugs)
}

/// Genres from the series, with `Adult` for Ghost Ship so a reader can tell.
fn genres(series: Option<&SeriesPage>, adult: bool) -> Vec<String> {
    let mut genres: Vec<String> = series.map(|s| s.genres.clone()).unwrap_or_default();
    if adult {
        genres.push("Adult".into());
    }
    unique(genres)
}

/// The imprint and the age rating, as words a reader can filter on.
fn tags(labels: &Labels) -> Vec<String> {
    let mut tags = labels.imprints.clone();
    tags.push(labels.age_rating.clone());
    unique(tags)
}

fn year_of(date: &str) -> String {
    date.get(..4).unwrap_or_default().to_string()
}

fn book_url(base: &str, slug: &str) -> String {
    format!("{}/books/{slug}/", base.trim_end_matches('/'))
}

/// A volume from its own page, with the series' genres when its page was read too.
pub fn book_record(book: &BookPage, series: Option<&SeriesPage>) -> BookMetadata {
    let mut labels = book.labels.clone();
    if let Some(series) = series {
        labels.adult |= series.labels.adult;
        if labels.age_rating.is_empty() {
            labels.age_rating = series.labels.age_rating.clone();
        }
        for imprint in &series.labels.imprints {
            if !labels.imprints.contains(imprint) {
                labels.imprints.push(imprint.clone());
            }
        }
    }
    let series_name = if book.series_name.is_empty() {
        series.map(|s| s.name.clone()).unwrap_or_default()
    } else {
        book.series_name.clone()
    };
    let authors = if book.creators.is_empty() {
        series.map(|s| s.creators.clone()).unwrap_or_default()
    } else {
        book.creators.clone()
    };
    let description = if book.description.is_empty() {
        series.map(|s| s.description.clone()).unwrap_or_default()
    } else {
        book.description.clone()
    };
    BookMetadata {
        media_type: media_type_of(&book.format),
        provider_id: book.slug.clone(),
        title: book.title.clone(),
        authors,
        publisher: PUBLISHER,
        published_year: year_of(&book.release_date),
        description,
        cover: book.cover.clone(),
        isbn10: isbn10(&book.isbn13),
        isbn13: book.isbn13.clone(),
        genres: genres(series, labels.adult),
        tags: tags(&labels),
        series: series_entry(&series_name, &book.title),
        language_code: "en",
        pages: book.pages,
        published_date: book.release_date.clone(),
        url: book_url(crate::sevenseas::SITE, &book.slug),
    }
}

/// A volume as its series page lists it: no page count, and the series' blurb for its own.
pub fn volume_record(volume: &Volume, series: &SeriesPage) -> BookMetadata {
    BookMetadata {
        media_type: media_type_of(&volume.format),
        provider_id: volume.slug.clone(),
        title: volume.title.clone(),
        authors: series.creators.clone(),
        publisher: PUBLISHER,
        published_year: year_of(&volume.release_date),
        description: series.description.clone(),
        cover: volume.cover.clone(),
        isbn10: isbn10(&volume.isbn13),
        isbn13: volume.isbn13.clone(),
        genres: genres(Some(series), series.labels.adult),
        tags: tags(&series.labels),
        series: series_entry(&series.name, &volume.title),
        language_code: "en",
        pages: None,
        published_date: volume.release_date.clone(),
        url: book_url(crate::sevenseas::SITE, &volume.slug),
    }
}

fn series_entry(name: &str, title: &str) -> Vec<SeriesEntry> {
    if name.is_empty() {
        return Vec::new();
    }
    vec![SeriesEntry {
        series: name.to_string(),
        sequence: volume_number(title),
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERIES_MANGA: &str = include_str!("../testdata/series-berserk-of-gluttony-manga.html");
    const SERIES_NOVEL: &str =
        include_str!("../testdata/series-berserk-of-gluttony-light-novel.html");
    const SERIES_ADULT: &str =
        include_str!("../testdata/series-manga-diary-of-a-male-porn-star.html");
    const BOOK_MANGA: &str = include_str!("../testdata/book-berserk-of-gluttony-manga-vol-2.html");
    const BOOK_NOVEL: &str =
        include_str!("../testdata/book-berserk-of-gluttony-light-novel-vol-2.html");
    const BOOK_ADULT: &str =
        include_str!("../testdata/book-manga-diary-of-a-male-porn-star-vol-1.html");
    const BOOK_SUBTITLED: &str =
        include_str!("../testdata/book-vampire-cheerleaders-must-die.html");

    #[test]
    fn splits_a_volume_off_the_query() {
        let cases = [
            ("Berserk of Gluttony Vol. 3", "Berserk of Gluttony", "3"),
            ("Berserk of Gluttony, Vol. 03", "Berserk of Gluttony", "3"),
            ("Berserk of Gluttony v12", "Berserk of Gluttony", "12"),
            (
                "Berserk of Gluttony (Manga) Vol 2",
                "Berserk of Gluttony (Manga)",
                "2",
            ),
            ("Chainsaw Man Vol. 10.5", "Chainsaw Man", "10.5"),
            ("Mob Psycho 100", "Mob Psycho 100", ""),
            ("Vol. 3", "Vol. 3", ""),
        ];
        for (query, title, volume) in cases {
            assert_eq!(
                split_volume(query),
                (title.to_string(), volume.to_string()),
                "{query}"
            );
        }
    }

    #[test]
    fn reads_volume_numbers_from_book_titles() {
        assert_eq!(volume_number("Berserk of Gluttony (Manga) Vol. 15"), "15");
        assert_eq!(
            volume_number("Vampire Cheerleaders Vol. 3 – Vampire Cheerleaders Must Die!"),
            "3"
        );
        assert_eq!(
            volume_number("A Chinese Fantasy: The Dragon King's Daughter (Book 1)"),
            "1"
        );
        assert_eq!(volume_number("Venus Versus Virus Omnibus 1 (1-3)"), "");
        assert!(is_ebook(
            "The Berserker NPC Unknowingly Destroys the World (Light Novel) Vol. 2 [Ebook]"
        ));
    }

    #[test]
    fn parses_a_series_page() {
        let s = parse_series_page(SERIES_MANGA).unwrap();
        assert_eq!(s.name, "Berserk of Gluttony (Manga)");
        assert_eq!(s.creators, ["Isshiki Ichika", "Daisuke Takino"]);
        assert_eq!(s.genres, ["Fantasy"]);
        assert_eq!(s.labels.age_rating, "Teen (13+)");
        assert!(s.labels.imprints.is_empty() && !s.labels.adult);
        assert!(s
            .description
            .starts_with("A strikingly illustrated dark fantasy"));
        assert!(s
            .description
            .contains("\n\nFate Graphite has never tasted true power."));
        assert_eq!(s.volumes.len(), 15);
        let v2 = &s.volumes[1];
        assert_eq!(
            (
                v2.slug.as_str(),
                v2.title.as_str(),
                v2.release_date.as_str(),
                v2.format.as_str(),
                v2.isbn13.as_str()
            ),
            (
                "berserk-of-gluttony-manga-vol-2",
                "Berserk of Gluttony (Manga) Vol. 2",
                "2021-05-25",
                "Manga",
                "9781648272080"
            )
        );
        assert_eq!(
            v2.cover,
            "https://sevenseasentertainment.com/wp-content/uploads/2021/04/Berserk-of-Gluttony-2-MANGA-coverFRONT.jpg"
        );
    }

    #[test]
    fn a_light_novel_series_is_airship_and_its_volumes_are_books() {
        let s = parse_series_page(SERIES_NOVEL).unwrap();
        // The Siren badge (audiobooks) is not an imprint; "Light Novels" is not a genre.
        assert_eq!(s.labels.imprints, ["Airship"]);
        assert_eq!(s.genres, ["Fantasy"]);
        let record = volume_record(&s.volumes[0], &s);
        assert_eq!(record.media_type, "book");
        assert_eq!(record.series[0].sequence, "1");
        assert_eq!(record.published_date, "2021-01-05");
        assert!(record.tags.contains(&"Airship".to_string()));
    }

    #[test]
    fn maps_a_book_page() {
        let book = parse_book_page("berserk-of-gluttony-manga-vol-2", BOOK_MANGA).unwrap();
        let series = parse_series_page(SERIES_MANGA).unwrap();
        assert_eq!(book.series_slug, "berserk-of-gluttony-manga");
        let r = book_record(&book, Some(&series));
        assert_eq!(
            (
                r.provider_id.as_str(),
                r.title.as_str(),
                r.media_type,
                r.publisher
            ),
            (
                "berserk-of-gluttony-manga-vol-2",
                "Berserk of Gluttony (Manga) Vol. 2",
                "comic",
                "Seven Seas Entertainment"
            )
        );
        // Translator, adapter and letterer are not authors.
        assert_eq!(r.authors, ["Isshiki Ichika", "Daisuke Takino"]);
        assert_eq!(
            (r.isbn13.as_str(), r.isbn10.as_str(), r.pages),
            ("9781648272080", "1648272088", Some(180))
        );
        assert_eq!(
            (r.published_date.as_str(), r.published_year.as_str()),
            ("2021-05-25", "2021")
        );
        assert_eq!(
            r.series,
            [SeriesEntry {
                series: "Berserk of Gluttony (Manga)".into(),
                sequence: "2".into()
            }]
        );
        assert!(r
            .description
            .starts_with("THE NEED TO FEED\n\nHaving discovered"));
        assert_eq!(r.genres, ["Fantasy"]);
        assert_eq!(r.tags, ["Teen (13+)"]);
        assert_eq!(r.language_code, "en");
        assert_eq!(
            r.url,
            "https://sevenseasentertainment.com/books/berserk-of-gluttony-manga-vol-2/"
        );
        assert!(r
            .cover
            .ends_with("Berserk-of-Gluttony-2-MANGA-coverFRONT.jpg"));
    }

    #[test]
    fn a_light_novel_book_is_a_book() {
        let book = parse_book_page("berserk-of-gluttony-light-novel-vol-2", BOOK_NOVEL).unwrap();
        let r = book_record(&book, None);
        assert_eq!((r.media_type, r.pages), ("book", Some(320)));
        assert_eq!(r.tags, ["Airship", "Teen (13+)"]);
        assert_eq!(r.authors, ["Isshiki Ichika", "fame"]);
    }

    #[test]
    fn marks_ghost_ship_as_adult() {
        let book = parse_book_page("manga-diary-of-a-male-porn-star-vol-1", BOOK_ADULT).unwrap();
        let series = parse_series_page(SERIES_ADULT).unwrap();
        assert!(book.labels.adult && series.labels.adult);
        let r = book_record(&book, Some(&series));
        assert_eq!(r.genres, ["Comedy", "Adult"]);
        assert_eq!(r.tags, ["Ghost Ship", "Mature"]);
        assert_eq!(r.isbn13, "9781648276071");
        let listed = volume_record(&series.volumes[0], &series);
        assert_eq!(listed.genres, ["Comedy", "Adult"]);
    }

    #[test]
    fn a_volume_with_its_own_subtitle_keeps_its_series() {
        let book = parse_book_page("vampire-cheerleaders-must-die", BOOK_SUBTITLED).unwrap();
        let r = book_record(&book, None);
        assert_eq!(
            r.title,
            "Vampire Cheerleaders Vol. 3 – Vampire Cheerleaders Must Die!"
        );
        assert_eq!(
            r.series,
            [SeriesEntry {
                series: "Vampire Cheerleaders & Paranormal Mystery Squad".into(),
                sequence: "3".into()
            }]
        );
        assert_eq!(
            book.series_slug,
            "vampire-cheerleaders-paranormal-mystery-squad"
        );
        assert_eq!(r.authors, ["Michael Shelfer", "Adam Arnold", "Shiei"]);
        assert!(r.tags.is_empty());
        assert_eq!(r.description.matches("\n\n").count(), 2);
        assert!(r.description.starts_with(
            "Vampire Cheerleaders meet Paranormal Mystery Squad meet Aoi House!\nFor months"
        ));
        assert_eq!((r.isbn13.as_str(), r.pages), ("9781937867195", Some(208)));
    }

    #[test]
    fn other_pages_are_not_books_or_series() {
        assert!(parse_book_page("x", SERIES_MANGA).is_none());
        assert!(parse_series_page(BOOK_MANGA).is_none());
        assert!(parse_book_page("x", "<html><body>Not found</body></html>").is_none());
    }

    #[test]
    fn parses_the_site_search() {
        assert_eq!(
            parse_search_page(include_str!(
                "../testdata/isbn-search-978-1-64827-208-0.html"
            )),
            ["berserk-of-gluttony-manga-vol-2"]
        );
        assert!(parse_search_page(include_str!("../testdata/isbn-search-none.html")).is_empty());
    }

    #[test]
    fn reads_dates() {
        assert_eq!(parse_date("May 25, 2021"), "2021-05-25");
        assert_eq!(parse_date("Mar 02, 2021"), "2021-03-02");
        assert_eq!(parse_date("September 28, 2021"), "2021-09-28");
        assert_eq!(parse_date("N/A"), "");
    }

    #[test]
    fn reads_and_hyphenates_isbns() {
        assert_eq!(isbn13("978-1-64827-208-0"), "9781648272080");
        assert_eq!(isbn13("1648272088"), "9781648272080");
        assert_eq!(isbn13("978-1-64827-208-1"), "");
        assert_eq!(isbn13(""), "");
        assert_eq!(isbn10("9798888437971"), "");
        for (isbn, printed) in [
            ("9781648272080", "978-1-64827-208-0"),
            ("9798888437971", "979-8-88843-797-1"),
            ("9781937867195", "978-1-937867-19-5"),
            ("9781685793296", "978-1-68579-329-6"),
            ("9798893732955", "979-8-89373-295-5"),
            ("9780316000000", "978-0-316-00000-0"),
        ] {
            assert_eq!(hyphenate(isbn).as_deref(), Some(printed), "{isbn}");
        }
        assert_eq!(hyphenate("9783161484100"), None);
    }

    #[test]
    fn compares_names() {
        assert!(names_exactly(
            "Berserk of Gluttony (Manga)",
            "Berserk of Gluttony"
        ));
        assert!(!names_exactly("Berserk of Gluttony (Manga)", "Berserk"));
        assert!(shares_a_word("Berserk of Gluttony (Manga)", "berserk"));
        assert!(!shares_a_word("Dungeon Builder", "Berserk"));
        assert_eq!(
            decode_html("Haganai: I Don&#8217;t Have Many Friends"),
            "Haganai: I Don\u{2019}t Have Many Friends"
        );
        let creators = ["Isshiki Ichika".to_string(), "Daisuke Takino".to_string()];
        assert!(author_matches(&creators, "Ichika Isshiki"));
        assert!(!author_matches(&creators, "Kentaro Miura"));
    }
}
