use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The spec's schema. Fields after the blank line are proposed extensions that a client which
/// does not know them ignores.
#[derive(Debug, Clone, Serialize)]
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
    pub isbn: String,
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

/// The site's series search answer: `/wp-json/kodansha/v1/search-series`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct SearchBody {
    pub success: bool,
    pub data: Vec<SeriesHit>,
}

/// The part of a series in a search answer the provider reads; serde skips the rest.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct SeriesHit {
    pub slug: String,
    /// `comic` or `novel`.
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub age_rating: Option<AgeRating>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct AgeRating {
    pub rating: u32,
}

impl SeriesHit {
    pub fn is_adult(&self) -> bool {
        self.age_rating
            .as_ref()
            .is_some_and(|r| r.rating >= ADULT_AGE)
    }
}

/// Kodansha's "Mature" rating, 18+, the highest it gives.
const ADULT_AGE: u32 = 18;

/// The genre given to what Kodansha rates 18+, as the other BookOrbit providers mark adult works.
const ADULT_GENRE: &str = "Adult";

/// One edition of a volume: the print book or the ebook.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Edition {
    pub isbn: String,
    /// ISO date.
    pub date: String,
}

/// What a volume page on kodansha.us says about the volume.
#[derive(Debug, Default, Clone)]
pub struct VolumePage {
    pub title: String,
    pub series_name: String,
    /// `ComicSeries` or `BookSeries`, the series' schema.org type.
    pub series_kind: String,
    pub authors: Vec<String>,
    pub description: String,
    pub cover: String,
    pub pages: Option<u32>,
    pub age_rating: Option<u32>,
    pub genres: Vec<String>,
    pub print: Option<Edition>,
    pub digital: Option<Edition>,
    pub url: String,
}

impl VolumePage {
    pub fn is_adult(&self) -> bool {
        self.age_rating.is_some_and(|age| age >= ADULT_AGE)
    }
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

static LD_JSON: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?s)<script[^>]*type="application/ld\+json"[^>]*>(.*?)</script>"#));
static HERO_TITLE: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?s)class="volume__hero__title"[^>]*>(.*?)</h1>"#));
static HERO_CREATOR: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?s)class="volume__hero__creator"[^>]*>(.*?)</p>"#));
static HERO_DESCRIPTION: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?s)class="volume__hero__description"[^>]*>(.*?)</div>"#));
static INFO_ITEM: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r#"(?s)class="volume-info__label[^"]*">([^<]*)</span>\s*<span class="volume-info__value[^"]*">([^<]*)</span>"#,
    )
});
static GENRE_TAG: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"<a [^>]*data-genre-slug="[^"]*"[^>]*>([^<]*)</a>"#));
static VOLUME_CARD: LazyLock<Regex> = LazyLock::new(|| {
    regex(r#"(?s)<h3 class="volume-card__title">\s*<a href="[^"]*/volume-([0-9]{1,4})/""#)
});
static TAG: LazyLock<Regex> = LazyLock::new(|| regex(r"<[^>]*>"));
static BREAK: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)<br\s*/?>|</p>"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| regex(r"[ \t\x{a0}]+"));
static BLANK_LINES: LazyLock<Regex> = LazyLock::new(|| regex(r"\n\s*\n\s*(?:\n\s*)*"));
static US_DATE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^([0-9]{1,2})/([0-9]{1,2})/([0-9]{4})$"));
static AZUKI_IMAGE: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"^(https://production\.image\.azuki\.co/[0-9a-fA-F-]{36})/[0-9A-Za-z_-]+\.(?:webp|jpg|avif)$",
    )
});

// "Berserk Vol. 3", "Berserk v03", "Berserk volume 3", "One Piece #3". A bare trailing number is
// left alone here, since it is as often part of a title ("Mob Psycho 100").
static VOLUME: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)(?:(?-u:\b)(?:vol(?:ume)?|v)\.?\s*|#\s*)0*([0-9]{1,4})(?-u:\b)"));
static EMPTY_BRACKETS: LazyLock<Regex> = LazyLock::new(|| regex(r"\(\s*\)|\[\s*\]"));
static TRAILING_JUNK: LazyLock<Regex> =
    LazyLock::new(|| regex(r"[\s,.:;_\-\x{2013}\x{2014}(\[]+$"));

/// The cover width asked of Kodansha's image service: larger than the 800 pixels its pages link,
/// as a JPEG every reader can show.
const COVER_SIZE: &str = "1200.jpg";

/// Takes a volume number off a search query: the series is what kodansha.us searches, the number
/// is which book of it the file is.
pub fn split_volume(query: &str) -> (String, Option<u32>) {
    let Some(captures) = VOLUME.captures(query) else {
        return (query.trim().to_string(), None);
    };
    let whole = captures.get(0).expect("whole match");
    let rest = format!("{} {}", &query[..whole.start()], &query[whole.end()..]);
    let rest = EMPTY_BRACKETS.replace_all(&rest, " ");
    let rest = SPACES.replace_all(&rest, " ");
    let rest = TRAILING_JUNK.replace_all(rest.trim(), "").into_owned();
    if rest.is_empty() {
        return (query.trim().to_string(), None);
    }
    (rest, captures[1].parse().ok())
}

/// "Akira 3": a bare number after the title, read as the volume when the whole title finds
/// nothing.
pub fn split_bare_number(title: &str) -> Option<(String, u32)> {
    let (rest, last) = title.trim().rsplit_once(' ')?;
    let number = last.parse::<u32>().ok().filter(|n| *n < 10_000)?;
    let rest = TRAILING_JUNK.replace_all(rest.trim(), "").into_owned();
    (!rest.is_empty()).then_some((rest, number))
}

/// A title as comparable words: lowercase, no punctuation, "World’s" as "worlds".
pub fn words(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for c in text.to_lowercase().chars() {
        if c.is_alphanumeric() {
            current.push(c);
        } else if c == '\'' || c == '\u{2019}' {
            continue;
        } else {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            if c == '&' {
                tokens.push("and".to_string());
            }
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Series from a search answer, best first: a name equal to the query, then names that start
/// with it (shorter first, so "Akira" before "Akira 35th Anniversary Box Set"), then names the
/// query starts with, then the rest in the site's order. The asked-for medium breaks ties.
pub fn rank_series<'a>(hits: &'a [SeriesHit], title: &str, media_type: &str) -> Vec<&'a SeriesHit> {
    let wanted = words(title);
    let mut ranked: Vec<(u32, bool, usize, usize, &SeriesHit)> = hits
        .iter()
        .enumerate()
        .filter(|(_, hit)| is_slug(&hit.slug))
        .map(|(index, hit)| {
            let name = words(&hit.name);
            let medium = match media_type {
                "book" => hit.kind == "novel",
                "comic" => hit.kind != "novel",
                _ => true,
            };
            (series_score(&name, &wanted), medium, name.len(), index, hit)
        })
        .collect();
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(b.1.cmp(&a.1))
            .then(a.2.cmp(&b.2))
            .then(a.3.cmp(&b.3))
    });
    ranked.into_iter().map(|(.., hit)| hit).collect()
}

fn series_score(name: &[String], wanted: &[String]) -> u32 {
    // "The Ghost in the Shell" is what a file named "Ghost in the Shell" means.
    let (name, wanted) = (without_article(name), without_article(wanted));
    if name.is_empty() || wanted.is_empty() {
        return 0;
    }
    if name == wanted {
        return 100;
    }
    if name.starts_with(wanted) {
        return 60;
    }
    // The query carries more than the series name: a subtitle, an edition.
    if wanted.starts_with(name) {
        return 50;
    }
    if wanted.iter().all(|word| name.contains(word)) {
        return 30;
    }
    // The site matched it on a part of a word ("titan" in "titans").
    1
}

fn without_article(words: &[String]) -> &[String] {
    match words.split_first() {
        Some((first, rest)) if !rest.is_empty() && matches!(first.as_str(), "the" | "a" | "an") => {
            rest
        }
        _ => words,
    }
}

/// Whether every word of the asked-for author is in one of the record's authors, in any order.
pub fn author_matches(authors: &[String], author: &str) -> bool {
    let wanted = words(author);
    !wanted.is_empty()
        && authors.iter().any(|name| {
            let name = words(name);
            wanted.iter().all(|word| name.contains(word))
        })
}

/// A series slug as the site writes them; only these go into a request path.
pub fn is_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 120
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !slug.starts_with('-')
}

/// A record id: the series slug and the volume number, `attack-on-titan.5`.
pub fn volume_id(slug: &str, number: u32) -> String {
    format!("{slug}.{number}")
}

pub fn parse_volume_id(id: &str) -> Option<(&str, u32)> {
    let (slug, number) = id.rsplit_once('.')?;
    let ok = is_slug(slug)
        && !number.is_empty()
        && number.len() <= 4
        && number.bytes().all(|b| b.is_ascii_digit())
        && (number == "0" || !number.starts_with('0'));
    ok.then(|| Some((slug, number.parse().ok()?)))?
}

/// The volume numbers a series page lists, in the site's order.
pub fn series_volume_numbers(html: &str) -> Vec<u32> {
    VOLUME_CARD
        .captures_iter(html)
        .filter_map(|c| c[1].parse().ok())
        .collect()
}

/// Reads a volume page: the schema.org `Book` the site embeds for search engines (ISBNs, dates,
/// pages, cover, series), and the page itself for what that leaves out (description, rating,
/// tags). `None` when the page has neither a `Book` nor a volume title: not a volume page.
pub fn parse_volume_page(html: &str) -> Option<VolumePage> {
    let book = LD_JSON
        .captures_iter(html)
        .filter_map(|c| serde_json::from_str::<Value>(c[1].trim()).ok())
        .find(|v| v["@type"] == "Book");
    let hero_title = HERO_TITLE
        .captures(html)
        .map(|c| inline_text(&c[1]))
        .unwrap_or_default();
    if book.is_none() && hero_title.is_empty() {
        return None;
    }
    let book = book.unwrap_or(Value::Null);
    let text = |v: &Value| v.as_str().map(inline_text).unwrap_or_default();

    let mut page = VolumePage {
        title: if hero_title.is_empty() {
            text(&book["name"])
        } else {
            hero_title
        },
        series_name: text(&book["isPartOf"]["name"]),
        series_kind: text(&book["isPartOf"]["@type"]),
        authors: HERO_CREATOR
            .captures(html)
            .map(|c| creators(&inline_text(&c[1])))
            .unwrap_or_default(),
        description: HERO_DESCRIPTION
            .captures(html)
            .map(|c| plain_text(&c[1]))
            .unwrap_or_default(),
        cover: cover(&text(&book["image"])),
        pages: book["numberOfPages"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0),
        url: Some(text(&book["url"]))
            .filter(|url| url.starts_with("https://"))
            .unwrap_or_default(),
        ..VolumePage::default()
    };
    if page.authors.is_empty() {
        page.authors = ld_authors(&book["author"]);
    }

    for example in book["workExample"].as_array().into_iter().flatten() {
        let edition = Edition {
            isbn: valid_isbn13(&text(&example["isbn"])),
            date: Some(text(&example["datePublished"]))
                .filter(|d| is_iso_date(d))
                .unwrap_or_default(),
        };
        let slot = match text(&example["bookFormat"]).rsplit('/').next() {
            Some("EBook") => &mut page.digital,
            Some("Paperback" | "Hardcover") => &mut page.print,
            _ => continue,
        };
        if slot.is_none() {
            *slot = Some(edition);
        }
    }

    // The page's own "Volume Info" rows: the rating, and the editions again, for a page whose
    // schema.org block lacks them.
    // Each "... Release" row is followed by that edition's "ISBN" row.
    let mut release: Option<(String, String)> = None;
    for item in INFO_ITEM.captures_iter(html) {
        let label = inline_text(&item[1]);
        let value = inline_text(&item[2]);
        match label.as_str() {
            "Rating" => page.age_rating = value.trim_end_matches('+').trim().parse().ok(),
            "Pages" if page.pages.is_none() => {
                page.pages = value.parse().ok().filter(|n| *n > 0);
            }
            "Print Release" | "Digital Release" | "Audiobook Release" => {
                release = Some((label, us_date(&value).unwrap_or_default()));
            }
            "ISBN" => {
                let Some((kind, date)) = release.take() else {
                    continue;
                };
                let slot = match kind.as_str() {
                    "Print Release" => &mut page.print,
                    "Digital Release" => &mut page.digital,
                    _ => continue,
                };
                match slot {
                    Some(edition) if edition.date.is_empty() => edition.date = date,
                    Some(_) => {}
                    None => {
                        let isbn = valid_isbn13(&value);
                        if !isbn.is_empty() || !date.is_empty() {
                            *slot = Some(Edition { isbn, date });
                        }
                    }
                }
            }
            _ => release = None,
        }
    }

    let mut genres = Vec::new();
    for tag in GENRE_TAG.captures_iter(html) {
        let name = inline_text(&tag[1]);
        if !name.is_empty() && !genres.contains(&name) {
            genres.push(name);
        }
    }
    page.genres = genres;
    Some(page)
}

/// A record from a volume page. `slug` and `number` are the ones asked for, so the record keeps the
/// id it was found by.
pub fn map_volume(page: &VolumePage, slug: &str, number: u32) -> BookMetadata {
    // The print edition first: it is the book on a shelf, and the one an ebook-only record lacks.
    let either = |field: fn(&Edition) -> &String| -> String {
        [&page.print, &page.digital]
            .into_iter()
            .flatten()
            .map(field)
            .find(|value| !value.is_empty())
            .cloned()
            .unwrap_or_default()
    };
    let isbn = either(|e| &e.isbn);
    let date = either(|e| &e.date);
    let mut genres = page.genres.clone();
    if page.is_adult() && !genres.iter().any(|g| g == ADULT_GENRE) {
        genres.push(ADULT_GENRE.to_string());
    }
    let series_name = page.series_name.clone();
    BookMetadata {
        media_type: if page.series_kind == "BookSeries" {
            "book"
        } else {
            "comic"
        },
        provider_id: volume_id(slug, number),
        title: if page.title.is_empty() {
            format!("{series_name}, Volume {number}")
        } else {
            page.title.clone()
        },
        authors: page.authors.clone(),
        publisher: "Kodansha",
        published_year: date.get(..4).unwrap_or_default().to_string(),
        description: page.description.clone(),
        cover: page.cover.clone(),
        isbn13: isbn.clone(),
        isbn,
        genres,
        series: Some(series_name)
            .filter(|name| !name.is_empty())
            .map(|series| SeriesEntry {
                series,
                // A box set or a one-shot is "volume 0" on the site, not the 0th of anything.
                sequence: if number > 0 {
                    number.to_string()
                } else {
                    String::new()
                },
            })
            .into_iter()
            .collect(),
        language_code: "en",
        pages: page.pages,
        published_date: date,
        url: if page.url.is_empty() {
            format!("https://kodansha.us/series/{slug}/volume-{number}/")
        } else {
            page.url.clone()
        },
    }
}

/// "By Fuse, Mitz Vah and Taiki Kawakami".
fn creators(line: &str) -> Vec<String> {
    let line = line.strip_prefix("By ").unwrap_or(line);
    let mut names = Vec::new();
    for name in line.split(", ").flat_map(|part| part.split(" and ")) {
        let name = name.trim().trim_start_matches("and ").trim();
        if !name.is_empty() && !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    names
}

fn ld_authors(author: &Value) -> Vec<String> {
    let list = match author {
        Value::Array(list) => list.iter().collect(),
        Value::Object(_) => vec![author],
        _ => Vec::new(),
    };
    let mut names: Vec<String> = Vec::new();
    for person in list {
        let name = person["name"].as_str().map(inline_text).unwrap_or_default();
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// Kodansha's image service resizes on request; its pages link 800-pixel WebP.
fn cover(url: &str) -> String {
    match AZUKI_IMAGE.captures(url) {
        Some(c) => format!("{}/{COVER_SIZE}", &c[1]),
        None if url.starts_with("https://") => url.to_string(),
        None => String::new(),
    }
}

/// HTML on one line: tags dropped, entities decoded, spaces evened out.
fn inline_text(html: &str) -> String {
    let text = TAG.replace_all(html, " ");
    let text = html_escape::decode_html_entities(&text);
    SPACES
        .replace_all(&text.replace(['\n', '\r'], " "), " ")
        .trim()
        .to_string()
}

/// HTML as paragraphs of plain text.
fn plain_text(html: &str) -> String {
    let text = BREAK.replace_all(html, "\n");
    let text = TAG.replace_all(&text, "");
    let text = html_escape::decode_html_entities(&text).replace("\r\n", "\n");
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| SPACES.replace_all(line, " ").trim().to_string())
        .collect();
    BLANK_LINES
        .replace_all(&lines.join("\n"), "\n\n")
        .trim()
        .to_string()
}

fn valid_isbn13(isbn: &str) -> String {
    let digits: String = isbn.chars().filter(|c| *c != '-' && *c != ' ').collect();
    let ok = digits.len() == 13
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (digits.starts_with("978") || digits.starts_with("979"))
        && digits
            .bytes()
            .enumerate()
            .map(|(i, b)| u32::from(b - b'0') * if i % 2 == 0 { 1 } else { 3 })
            .sum::<u32>()
            % 10
            == 0;
    if ok {
        digits
    } else {
        String::new()
    }
}

/// "6/4/2013" as "2013-06-04".
fn us_date(text: &str) -> Option<String> {
    let c = US_DATE.captures(text.trim())?;
    let (month, day): (u32, u32) = (c[1].parse().ok()?, c[2].parse().ok()?);
    ((1..=12).contains(&month) && (1..=31).contains(&day))
        .then(|| format!("{}-{month:02}-{day:02}", &c[3]))
}

fn is_iso_date(date: &str) -> bool {
    date.len() == 10
        && date.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        })
}

/// An ISBN as digits, for comparing what a client sent with a record's.
pub fn normalize_isbn(isbn: &str) -> String {
    isbn.chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(fixture: &str) -> VolumePage {
        parse_volume_page(fixture).expect("a volume page")
    }

    #[test]
    fn reads_a_manga_volume() {
        let p = page(include_str!("../testdata/volume-attack-on-titan-5.html"));
        assert_eq!(p.title, "Attack on Titan, Volume 5");
        assert_eq!(
            (p.series_name.as_str(), p.series_kind.as_str()),
            ("Attack on Titan", "ComicSeries")
        );
        assert_eq!(p.authors, ["Hajime Isayama"]);
        assert_eq!((p.pages, p.age_rating), (Some(192), Some(16)));
        assert_eq!(
            p.print,
            Some(Edition {
                isbn: "9781612622545".into(),
                date: "2013-06-04".into()
            })
        );
        assert_eq!(
            p.digital,
            Some(Edition {
                isbn: "9781612626192".into(),
                date: "2013-07-16".into()
            })
        );
        assert_eq!(p.genres, ["Made into Anime", "Horror", "Science-Fiction"]);
        assert!(p
            .description
            .starts_with("Thanks to Eren, humanity has taken"));
        assert!(p.description.ends_with("doesn’t fully understand…"));
        assert_eq!(
            p.cover,
            "https://production.image.azuki.co/2b80ff79-e5ec-4d75-89d7-addbd5e5121b/1200.jpg"
        );

        let book = map_volume(&p, "attack-on-titan", 5);
        assert_eq!(book.provider_id, "attack-on-titan.5");
        assert_eq!((book.media_type, book.publisher), ("comic", "Kodansha"));
        assert_eq!(
            (book.isbn.as_str(), book.isbn13.as_str()),
            ("9781612622545", "9781612622545")
        );
        assert_eq!(book.published_year, "2013");
        assert_eq!(
            book.series,
            [SeriesEntry {
                series: "Attack on Titan".into(),
                sequence: "5".into()
            }]
        );
    }

    #[test]
    fn keeps_paragraphs_in_a_description() {
        let p = page(include_str!("../testdata/volume-attack-on-titan-1.html"));
        assert!(p
            .description
            .contains("is about to change everything.\nWinner of the 2011 Kodansha Manga Award"));
    }

    #[test]
    fn reads_a_novel_and_prefers_its_print_edition() {
        let p = page(include_str!("../testdata/volume-monogatari-1.html"));
        assert_eq!(p.series_kind, "BookSeries");
        let book = map_volume(&p, "monogatari", 1);
        assert_eq!(book.media_type, "book");
        assert_eq!(book.title, "BAKEMONOGATARI, Part 1");
        assert_eq!(book.authors, ["NISIOISIN"]);
        // The paperback (2016), not the ebook (2019) nor the audiobook.
        assert_eq!(
            (book.isbn.as_str(), book.published_date.as_str()),
            ("9781942993889", "2016-12-20")
        );
        assert_eq!(book.series[0].series, "MONOGATARI");
        assert_eq!(
            book.genres,
            ["Arts & Entertainment", "Fiction & Literature"]
        );
    }

    #[test]
    fn falls_back_to_the_ebook_when_there_is_no_print_edition() {
        let p = page(include_str!(
            "../testdata/volume-drops-of-god-mariage-16.html"
        ));
        assert_eq!(p.print, None);
        let book = map_volume(&p, "drops-of-god-mariage", 16);
        assert_eq!(
            (book.isbn.as_str(), book.published_date.as_str()),
            ("9781684917990", "2026-12-01")
        );
        assert_eq!(book.title, "Drops of God: Mariage, Volume 16");
    }

    #[test]
    fn marks_an_adult_volume() {
        let p = page(include_str!("../testdata/volume-akira-1.html"));
        assert_eq!(p.age_rating, Some(18));
        // "N/A" for the ebook it never had.
        assert_eq!(p.digital, None);
        let book = map_volume(&p, "akira", 1);
        assert_eq!(book.title, "AKIRA, Volume 1");
        assert_eq!(book.isbn, "9781935429005");
        assert!(p.is_adult());
        assert_eq!(book.genres.last().map(String::as_str), Some("Adult"));
        assert_eq!(book.pages, Some(352));
    }

    #[test]
    fn reads_a_box_set_without_a_creator() {
        let p = page(include_str!(
            "../testdata/volume-akira-35th-anniversary-box-set-0.html"
        ));
        let book = map_volume(&p, "akira-35th-anniversary-box-set", 0);
        assert!(book.authors.is_empty());
        assert_eq!(book.title, "Akira 35th Anniversary Box Set");
        assert_eq!(book.series[0].sequence, "");
        assert_eq!(book.pages, Some(2532));
    }

    #[test]
    fn reads_the_volumes_a_series_page_lists() {
        let html = include_str!("../testdata/series-akira-35th-anniversary-box-set.html");
        assert_eq!(series_volume_numbers(html), [0]);
        // A series page is not a volume page.
        assert!(parse_volume_page("<html><body>Not here</body></html>").is_none());
    }

    #[test]
    fn reads_the_search_answer() {
        let body: SearchBody =
            serde_json::from_str(include_str!("../testdata/search-akira.json")).unwrap();
        assert!(body.success);
        let names: Vec<(&str, &str, bool)> = body
            .data
            .iter()
            .map(|s| (s.slug.as_str(), s.kind.as_str(), s.is_adult()))
            .collect();
        assert_eq!(
            names[..3],
            [
                ("akira", "comic", true),
                ("akira-hardcover-collection", "comic", false),
                ("akira-35th-anniversary-box-set", "comic", true),
            ]
        );
        let empty: SearchBody =
            serde_json::from_str(include_str!("../testdata/search-empty.json")).unwrap();
        assert!(empty.success && empty.data.is_empty());
    }

    #[test]
    fn ranks_the_series_named_as_asked_first() {
        let body: SearchBody =
            serde_json::from_str(include_str!("../testdata/search-attack-on-titan.json")).unwrap();
        let slugs = |media: &str| -> Vec<String> {
            rank_series(&body.data, "Attack on Titan", media)
                .iter()
                .take(3)
                .map(|s| s.slug.clone())
                .collect()
        };
        assert_eq!(
            slugs(""),
            [
                "attack-on-titan",
                "attack-on-titan-adventure",
                "attack-on-titan-anthology"
            ]
        );
        // The asked-for medium breaks ties, but never beats the exact name.
        assert_eq!(
            slugs("book"),
            [
                "attack-on-titan",
                "attack-on-titan-adventure",
                "attack-on-titan-companions"
            ]
        );
        let ranked = rank_series(&body.data, "Attack on Titan Before the Fall", "");
        assert_eq!(ranked[0].slug, "attack-on-titan-before-the-fall");
        // A leading article is not part of the match.
        let ranked = rank_series(&body.data, "The Attack on Titan", "");
        assert_eq!(ranked[0].slug, "attack-on-titan");
    }

    #[test]
    fn takes_the_volume_off_a_query() {
        for (query, title, volume) in [
            ("Attack on Titan Vol. 5", "Attack on Titan", Some(5)),
            ("Attack on Titan, Volume 05", "Attack on Titan", Some(5)),
            ("Akira v03", "Akira", Some(3)),
            ("Vinland Saga #12", "Vinland Saga", Some(12)),
            ("Mob Psycho 100", "Mob Psycho 100", None),
            ("Vol. 3", "Vol. 3", None),
        ] {
            assert_eq!(split_volume(query), (title.to_string(), volume), "{query}");
        }
        assert_eq!(split_bare_number("Akira 3"), Some(("Akira".to_string(), 3)));
        assert_eq!(split_bare_number("Akira"), None);
    }

    #[test]
    fn ids_round_trip_and_refuse_anything_else() {
        assert_eq!(volume_id("attack-on-titan", 5), "attack-on-titan.5");
        assert_eq!(
            parse_volume_id("attack-on-titan.5"),
            Some(("attack-on-titan", 5))
        );
        assert_eq!(
            parse_volume_id("akira-35th-anniversary-box-set.0"),
            Some(("akira-35th-anniversary-box-set", 0))
        );
        for bad in [
            "attack-on-titan",
            "a.05",
            "A.1",
            "a/b.1",
            "a..1",
            ".1",
            "-a.1",
            "a.1x",
        ] {
            assert_eq!(parse_volume_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn small_parsers() {
        assert_eq!(us_date("6/4/2013").as_deref(), Some("2013-06-04"));
        assert_eq!(us_date("N/A"), None);
        assert_eq!(valid_isbn13("978-1-61262-254-5"), "9781612622545");
        assert_eq!(valid_isbn13("9781612622546"), "");
        assert_eq!(
            creators("By Fuse, Mitz Vah and Taiki Kawakami"),
            ["Fuse", "Mitz Vah", "Taiki Kawakami"]
        );
        assert!(author_matches(&["Hajime Isayama".into()], "isayama hajime"));
        assert!(!author_matches(&["Hajime Isayama".into()], ""));
        assert_eq!(
            cover("https://example.com/x.png"),
            "https://example.com/x.png"
        );
        assert_eq!(cover("/x.png"), "");
        assert_eq!(
            plain_text("One<br>Two</p><p>Three &amp; four"),
            "One\nTwo\nThree & four"
        );
    }
}
