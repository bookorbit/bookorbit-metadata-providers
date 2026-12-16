use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

use crate::atsumoe::{Image, Page, SearchDoc, Volume};

/// Where record links point, whatever `ATSUMOE_SITE` says.
pub const SITE: &str = "https://atsu.moe";
/// Covers are served from here without cookies or a referer.
pub const CDN: &str = "https://cdn.atsu.moe/static/";

/// The spec's schema. Fields after the blank line are proposed extensions that a client which
/// does not know them ignores.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BookMetadata {
    pub media_type: &'static str,
    pub provider_id: String,
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub subtitle: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub published_year: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cover: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub isbn: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub series: Vec<SeriesEntry>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub rating: Option<f64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct SeriesEntry {
    pub series: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sequence: String,
}

/// A series, from either the search index or its page, in one shape.
#[derive(Debug, Default)]
pub struct Work {
    pub id: String,
    pub title: String,
    pub english_title: String,
    pub other_names: Vec<String>,
    /// Story credits first, then art.
    pub authors: Vec<String>,
    pub synopsis: String,
    pub genres: Vec<String>,
    pub tags: Vec<String>,
    pub year: Option<i64>,
    /// A path under the CDN's `/static/`.
    pub poster: String,
    /// `Comic` or `Novel`.
    pub medium: String,
    pub is_adult: bool,
    /// Out of 10.
    pub rating: Option<f64>,
}

impl Work {
    pub fn from_search(doc: SearchDoc, genre_names: &HashMap<String, String>) -> Self {
        Self {
            id: doc.id,
            title: doc.title.unwrap_or_default(),
            english_title: doc.english_title.unwrap_or_default(),
            other_names: doc.other_names.unwrap_or_default(),
            authors: doc.authors.unwrap_or_default(),
            synopsis: doc.synopsis.unwrap_or_default(),
            genres: doc
                .genre_ids
                .unwrap_or_default()
                .iter()
                .filter_map(|id| genre_names.get(id).cloned())
                .collect(),
            tags: Vec::new(),
            year: doc.year.or(doc.release_year).filter(|year| *year > 0),
            poster: doc.poster.unwrap_or_default(),
            medium: doc.medium.unwrap_or_default(),
            is_adult: doc.is_adult,
            rating: doc.mb_rating,
        }
    }

    pub fn from_page(page: Page) -> Self {
        let credits = page.authors.unwrap_or_default();
        let named = |role: &str| {
            credits
                .iter()
                .filter(|c| c.role.as_deref() == Some(role))
                .filter_map(|c| c.name.clone())
                .collect::<Vec<String>>()
        };
        let mut authors = named("Author");
        authors.extend(named("Artist"));
        authors.extend(
            credits
                .iter()
                .filter(|c| !matches!(c.role.as_deref(), Some("Author" | "Artist")))
                .filter_map(|c| c.name.clone()),
        );
        Self {
            id: page.id,
            title: page.title.unwrap_or_default(),
            english_title: page.english_title.unwrap_or_default(),
            other_names: page.other_names.unwrap_or_default(),
            authors,
            synopsis: page.synopsis.unwrap_or_default(),
            genres: page
                .genres
                .unwrap_or_default()
                .into_iter()
                .filter_map(|g| g.name)
                .collect(),
            // The site tags a series with hundreds of themes; the ones it weighs as what the
            // series is about, without spoilers, are the useful few.
            tags: page
                .tags
                .unwrap_or_default()
                .into_iter()
                .filter(|t| {
                    !t.is_spoiler && matches!(t.weight.as_deref(), Some("Defining" | "Core"))
                })
                .filter_map(|t| t.name)
                .collect(),
            year: page.released.and_then(year_of_millis),
            poster: page.poster.and_then(|p| p.image).unwrap_or_default(),
            medium: page.medium.unwrap_or_default(),
            is_adult: page.is_adult,
            rating: page.avg_rating,
        }
    }

    fn names(&self) -> impl Iterator<Item = &str> {
        [self.title.as_str(), self.english_title.as_str()]
            .into_iter()
            .chain(self.other_names.iter().map(String::as_str))
            .filter(|name| !name.trim().is_empty())
    }
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

// "Berserk Vol. 3", "Berserk v03", "Berserk volume 3", "One Piece #3". A bare trailing number is
// left alone, since it is as often part of a title ("Mob Psycho 100").
static VOLUME: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)(?:(?-u:\b)(?:vol(?:ume)?|v)\.?\s*|#\s*)0*([0-9]{1,4}(?:\.[0-9]+)?)(?-u:\b)")
});
static EMPTY_BRACKETS: LazyLock<Regex> = LazyLock::new(|| regex(r"\(\s*\)|\[\s*\]"));
static TRAILING_JUNK: LazyLock<Regex> =
    LazyLock::new(|| regex(r"[\s,.:;_\-\x{2013}\x{2014}(\[]+$"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| regex(r"\s+"));
// "Volume 1 - Dog & Chainsaw" names the volume "Dog & Chainsaw".
static VOLUME_LABEL: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)^\s*(?:vol(?:ume)?\.?\s*[0-9]+(?:\.[0-9]+)?)?\s*[:\-\x{2013}\x{2014}]?\s*")
});

// Synopses are Markdown; clients expect plain text.
static MARKDOWN_LINK: LazyLock<Regex> = LazyLock::new(|| regex(r"\[([^\]]+)\]\([^)]*\)"));
static MARKDOWN_STRONG: LazyLock<Regex> = LazyLock::new(|| regex(r"\*\*(.+?)\*\*|__(.+?)__"));
static MARKDOWN_EM: LazyLock<Regex> = LazyLock::new(|| regex(r"\*(.+?)\*"));
static HARD_BREAK: LazyLock<Regex> = LazyLock::new(|| regex(r" {2,}\n"));
static BLANK_LINES: LazyLock<Regex> = LazyLock::new(|| regex(r"\n{3,}"));

/// Takes a volume number off a search query: the title is what the site knows, the number is
/// which book of it the file is.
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
    (rest, captures[1].to_string())
}

/// The volume numbered `volume` in a series' volume list.
pub fn find_volume<'a>(volumes: &'a [Volume], volume: &str) -> Option<&'a Volume> {
    let wanted: f64 = volume.parse().ok()?;
    volumes
        .iter()
        .find(|v| v.number.is_some_and(|n| (n - wanted).abs() < 1e-6))
}

/// One record for a series, or for one volume of it when `volume` is given. `found` is that
/// volume's entry in the site's volume list, when it has one.
pub fn map_work(w: &Work, volume: &str, found: Option<&Volume>) -> BookMetadata {
    let series_title = tidy_title(if w.english_title.trim().is_empty() {
        &w.title
    } else {
        &w.english_title
    });
    // The series' first release says when volume 1 came out, not a later one.
    let volume_year = found.and_then(|v| {
        v.released_en_at
            .as_ref()
            .and_then(year_of)
            .or_else(|| v.released_at.as_ref().and_then(year_of))
    });
    let year = if volume.is_empty() || volume == "1" {
        volume_year.or(w.year)
    } else {
        volume_year
    };
    let mut genres = w.genres.clone();
    // The site flags 18+ works on their own, not always with an adult genre.
    if w.is_adult {
        genres.push("Adult".to_string());
    }
    let mut genres = unique(&genres);
    genres.sort_by_key(|g| g.to_lowercase());

    BookMetadata {
        // Comics unless the site files it as a novel, so a client can tell a light novel from
        // its manga of the same name.
        media_type: if w.medium == "Novel" { "book" } else { "comic" },
        // A volume's id carries its number, so looking it up again answers the same book.
        provider_id: if volume.is_empty() {
            w.id.clone()
        } else {
            format!("{}v{volume}", w.id)
        },
        title: if volume.is_empty() {
            series_title.clone()
        } else {
            format!("{series_title}, Vol. {volume}")
        },
        subtitle: found
            .and_then(|v| v.title.as_deref())
            .map(|t| VOLUME_LABEL.replace(t, "").trim().to_string())
            .unwrap_or_default(),
        series: vec![SeriesEntry {
            series: series_title,
            sequence: volume.to_string(),
        }],
        authors: unique(&w.authors)
            .iter()
            .map(|name| given_name_first(name))
            .collect(),
        published_year: year.map(|y| y.to_string()).unwrap_or_default(),
        description: plain_text(&w.synopsis),
        cover: found
            .and_then(|v| v.cover.as_ref())
            .and_then(volume_cover)
            .or_else(|| cdn_url(&w.poster))
            .unwrap_or_default(),
        isbn: found
            .and_then(|v| {
                [&v.isbn_en, &v.isbn]
                    .into_iter()
                    .flatten()
                    .find_map(|isbn| clean_isbn(isbn))
            })
            .unwrap_or_default(),
        genres,
        tags: unique(&w.tags),
        // The site rates out of 10; the spec rates out of 5.
        rating: w
            .rating
            .filter(|rating| *rating > 0.0)
            .map(|rating| (rating.min(10.0) / 2.0 * 100.0).round() / 100.0),
        url: format!(
            "{SITE}/{}/{}",
            if w.medium == "Novel" {
                "novel"
            } else {
                "manga"
            },
            w.id
        ),
    }
}

/// A volume's own JPEG is often missing from the CDN; its large rendition is there. That one is
/// sometimes AVIF, which not every client reads; the CDN keeps a WebP beside every AVIF, which is
/// what the site itself falls back to.
fn volume_cover(image: &Image) -> Option<String> {
    [&image.large_image, &image.medium_image, &image.image]
        .into_iter()
        .flatten()
        .find_map(|path| cdn_url(path))
        .map(|url| match url.strip_suffix(".avif") {
            Some(stem) => format!("{stem}.webp"),
            None => url,
        })
}

fn cdn_url(path: &str) -> Option<String> {
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    if path.starts_with("https://") || path.starts_with("http://") {
        return Some(path.to_string());
    }
    let path = path.trim_start_matches('/');
    let path = path.strip_prefix("static/").unwrap_or(path);
    Some(format!("{CDN}{path}"))
}

fn clean_isbn(raw: &str) -> Option<String> {
    let isbn: String = raw
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == 'X' || *c == 'x')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    matches!(isbn.len(), 10 | 13).then_some(isbn)
}

/// A year from milliseconds since 1970 or from a date such as "2021-03-04".
fn year_of(value: &serde_json::Value) -> Option<i64> {
    match value {
        serde_json::Value::Number(n) => n.as_i64().and_then(year_of_millis),
        serde_json::Value::String(s) => s
            .get(..4)
            .and_then(|y| y.parse::<i64>().ok())
            .filter(|y| *y > 0),
        _ => None,
    }
}

/// The UTC year of a time in milliseconds since 1970 (the civil calendar, from Howard Hinnant's
/// `civil_from_days`). The site stores a year as its first of January, so nothing finer is read.
pub fn year_of_millis(millis: i64) -> Option<i64> {
    if millis == 0 {
        return None;
    }
    let days = millis.div_euclid(86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year > 0).then_some(year)
}

const SMALL_WORDS: &[&str] = &[
    "a", "an", "and", "as", "at", "but", "by", "for", "in", "nor", "of", "on", "or", "the", "to",
    "vs", "x",
];

/// Catalogue capitals ("BERSERK", "SPY×FAMILY") read as the title a library shelves: "Berserk",
/// "Spy x Family". A title that already mixes case is left as the site wrote it.
pub fn tidy_title(title: &str) -> String {
    let title = SPACES
        .replace_all(&title.replace('×', " x "), " ")
        .trim()
        .to_string();
    // A one-letter word ("x") says nothing about whether the rest is shouted.
    let letters: Vec<char> = title
        .split(' ')
        .filter(|word| word.chars().filter(|c| c.is_alphabetic()).count() > 1)
        .flat_map(str::chars)
        .filter(|c| c.is_alphabetic())
        .collect();
    let shouted = letters.len() > 3
        && letters.iter().all(|c| !c.is_lowercase())
        && letters.iter().any(|c| c.is_uppercase());
    if !shouted {
        return title;
    }
    title
        .split(' ')
        .enumerate()
        .map(|(i, word)| {
            let lower = word.to_lowercase();
            if i > 0 && SMALL_WORDS.contains(&lower.as_str()) {
                return lower;
            }
            let mut chars = lower.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        })
        .collect::<Vec<String>>()
        .join(" ")
}

/// "MIURA Kentaro" is the family-name-first, family-name-in-capitals way the site writes some
/// creators; a library files the same person as "Kentaro Miura".
pub fn given_name_first(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    let is_upper = |w: &str| {
        w.chars().filter(|c| c.is_alphabetic()).count() > 1 && !w.chars().any(|c| c.is_lowercase())
    };
    if words.len() < 2 || !is_upper(words[0]) || words[1..].iter().any(|w| is_upper(w)) {
        return name.trim().to_string();
    }
    let mut family = words[0].to_lowercase();
    if let Some(first) = family.chars().next() {
        family = first.to_uppercase().chain(family.chars().skip(1)).collect();
    }
    format!("{} {family}", words[1..].join(" "))
}

/// Lowercase words of a title, with "×" read as "x", for comparing against what was asked for.
pub fn title_words(title: &str) -> Vec<String> {
    title
        .replace('×', " x ")
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// One of the series' names is exactly what was asked for.
pub fn names_exactly(w: &Work, query: &str) -> bool {
    let wanted = title_words(query);
    !wanted.is_empty() && w.names().any(|name| title_words(name) == wanted)
}

/// One of the series' names shares a whole word with the query. The site's search forgives up
/// to four typos, so a record no name of which has any asked-for word is not it.
pub fn shares_a_word(w: &Work, query: &str) -> bool {
    let wanted = title_words(query);
    let significant: Vec<&String> = wanted.iter().filter(|w| w.chars().count() >= 3).collect();
    let wanted: Vec<&String> = if significant.is_empty() {
        wanted.iter().collect()
    } else {
        significant
    };
    w.names().any(|name| {
        let words = title_words(name);
        wanted.iter().any(|w| words.contains(w))
    })
}

/// True when every word of the asked-for author is in one of the series' credits, in any order:
/// the site writes "MIURA Kentaro" where a file says "Kentaro Miura". A name that differs only in
/// its separators matches too: "Chugong" is "Chu-Gong".
pub fn author_matches(w: &Work, author: &str) -> bool {
    let wanted = name_words(author);
    if wanted.is_empty() {
        return true;
    }
    w.authors.iter().any(|name| {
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

pub fn plain_text(markdown: &str) -> String {
    let text = MARKDOWN_LINK.replace_all(markdown, "$1");
    let text = MARKDOWN_STRONG.replace_all(&text, "$1$2");
    let text = MARKDOWN_EM.replace_all(&text, "$1");
    let text = text.replace("\r\n", "\n");
    let text = HARD_BREAK.replace_all(&text, "\n");
    BLANK_LINES.replace_all(&text, "\n\n").trim().to_string()
}

fn unique(list: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    list.iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty() && seen.insert(value.to_lowercase()))
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::atsumoe::Credit;

    pub const SEARCH_BERSERK: &str = include_str!("../testdata/search-berserk.json");
    pub const PAGE_CM0WZ: &str = include_str!("../testdata/page-CM0wz.json");
    pub const VOLUMES_CM0WZ: &str = include_str!("../testdata/volumes-CM0wz.json");
    pub const GENRES: &str = include_str!("../testdata/filters-genres.json");

    pub fn genre_names() -> HashMap<String, String> {
        let body: serde_json::Value = serde_json::from_str(GENRES).unwrap();
        body["genres"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| {
                (
                    g["id"].as_str().unwrap().to_string(),
                    g["name"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    fn search_docs() -> Vec<SearchDoc> {
        let body: serde_json::Value = serde_json::from_str(SEARCH_BERSERK).unwrap();
        body["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| serde_json::from_value(hit["document"].clone()).unwrap())
            .collect()
    }

    fn page() -> Page {
        let body: serde_json::Value = serde_json::from_str(PAGE_CM0WZ).unwrap();
        serde_json::from_value(body["mangaPage"].clone()).unwrap()
    }

    fn volumes() -> Vec<Volume> {
        let body: serde_json::Value = serde_json::from_str(VOLUMES_CM0WZ).unwrap();
        serde_json::from_value(body["volumes"].clone()).unwrap()
    }

    #[test]
    fn splits_a_volume_off_the_query() {
        let cases = [
            ("Berserk Vol. 3", "Berserk", "3"),
            ("Berserk, Vol. 03", "Berserk", "3"),
            ("Berserk v12", "Berserk", "12"),
            ("Berserk volume 41", "Berserk", "41"),
            ("One Piece #5", "One Piece", "5"),
            ("Berserk (Vol 2)", "Berserk", "2"),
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
    fn maps_a_search_hit() {
        let docs = search_docs();
        let book = map_work(
            &Work::from_search(search_docs().remove(0), &genre_names()),
            "",
            None,
        );
        assert_eq!(docs[0].id, "CM0wz");
        assert_eq!(
            (
                book.provider_id.as_str(),
                book.title.as_str(),
                book.media_type
            ),
            ("CM0wz", "Berserk", "comic")
        );
        assert_eq!(book.authors, ["Kentaro Miura", "Kouji Mori", "Studio Gaga"]);
        assert_eq!(book.published_year, "1989");
        assert_eq!(
            book.genres,
            [
                "Action",
                "Adventure",
                "Drama",
                "Fantasy",
                "Horror",
                "Psychological",
                "Supernatural",
                "Tragedy"
            ]
        );
        assert_eq!(
            book.cover,
            "https://cdn.atsu.moe/static/posters/CjNJG6RuRRmsbQJ6.jpg"
        );
        assert_eq!(book.rating, Some(4.57));
        assert_eq!(book.url, "https://atsu.moe/manga/CM0wz");
        assert!(book.description.starts_with("His name is Guts"));
        // The Markdown emphasis around the source line is gone.
        assert!(book.description.ends_with("Source: Dark Horse Comics"));
    }

    #[test]
    fn maps_a_page_with_roles_and_tags() {
        let book = map_work(&Work::from_page(page()), "", None);
        assert_eq!(book.title, "Berserk");
        // Story credits come before art credits.
        assert_eq!(book.authors, ["Kentaro Miura", "Kouji Mori", "Studio Gaga"]);
        assert_eq!(book.published_year, "1989");
        assert_eq!(book.genres.len(), 8);
        assert!(book.tags.contains(&"Coming of Age".to_string()));
        assert!(!book.tags.is_empty() && book.tags.len() < 80);
        assert_eq!(book.rating, Some(4.57));
        assert_eq!(
            book.cover,
            "https://cdn.atsu.moe/static/posters/CjNJG6RuRRmsbQJ6.jpg"
        );
        assert!(book.isbn.is_empty() && book.subtitle.is_empty());
    }

    #[test]
    fn maps_one_volume_with_its_own_cover() {
        let work = Work::from_page(page());
        let volumes = volumes();
        let found = find_volume(&volumes, "3");
        assert!(found.is_some());
        let book = map_work(&work, "3", found);
        assert_eq!(
            (
                book.provider_id.as_str(),
                book.title.as_str(),
                book.series[0].sequence.as_str()
            ),
            ("CM0wzv3", "Berserk, Vol. 3", "3")
        );
        assert!(book
            .cover
            .starts_with("https://cdn.atsu.moe/static/posters/"));
        assert!(book.cover.ends_with("-large.webp"), "{}", book.cover);
        assert_ne!(book.cover, map_work(&work, "", None).cover);
        // A later volume keeps no date: the series' start is volume 1's.
        assert_eq!(book.published_year, "");
        assert_eq!(
            map_work(&work, "1", find_volume(&volumes, "1")).published_year,
            "1989"
        );
        // A volume the site has no entry for still answers, with the series' cover.
        let book = map_work(&work, "99", find_volume(&volumes, "99"));
        assert_eq!(book.title, "Berserk, Vol. 99");
        assert!(book.cover.ends_with("CjNJG6RuRRmsbQJ6.jpg"));
    }

    #[test]
    fn reads_a_volume_title_isbn_and_date() {
        let volume = Volume {
            number: Some(1.0),
            title: Some("Volume 1 - Dog & Chainsaw".into()),
            released_at: Some(serde_json::json!(1_547_078_400_000_i64)),
            isbn_en: Some("978-1-9747-0993-9".into()),
            // Chainsaw Man volume 2 as the site lists it: its JPEG is not on the CDN.
            cover: Some(Image {
                image: Some("posters/pWpwP1U0VPom5AJO.jpg".into()),
                large_image: Some("posters/pWpwP1U0VPom5AJO-large.avif".into()),
                medium_image: Some("posters/pWpwP1U0VPom5AJO-medium.avif".into()),
            }),
            ..Volume::default()
        };
        let book = map_work(&Work::default(), "2", Some(&volume));
        assert_eq!(
            (
                book.subtitle.as_str(),
                book.isbn.as_str(),
                book.published_year.as_str()
            ),
            ("Dog & Chainsaw", "9781974709939", "2019")
        );
        assert_eq!(
            book.cover,
            "https://cdn.atsu.moe/static/posters/pWpwP1U0VPom5AJO-large.webp"
        );
    }

    #[test]
    fn marks_adult_works_and_novels() {
        let work = Work {
            id: "x".into(),
            title: "Some Title".into(),
            genres: vec!["Romance".into()],
            is_adult: true,
            medium: "Novel".into(),
            ..Work::default()
        };
        let book = map_work(&work, "", None);
        assert_eq!(book.genres, ["Adult", "Romance"]);
        assert_eq!(book.media_type, "book");
        assert_eq!(book.url, "https://atsu.moe/novel/x");
        // An adult genre the site already gave is not doubled.
        let work = Work {
            genres: vec!["Adult".into()],
            is_adult: true,
            ..Work::default()
        };
        assert_eq!(map_work(&work, "", None).genres, ["Adult"]);
    }

    #[test]
    fn years_from_milliseconds() {
        assert_eq!(year_of_millis(599_616_000_000), Some(1989));
        assert_eq!(year_of_millis(1_609_459_200_000), Some(2021));
        assert_eq!(year_of_millis(1_609_459_199_999), Some(2020));
        assert_eq!(year_of_millis(0), None);
    }

    #[test]
    fn tidies_catalogue_capitals() {
        for (raw, tidy) in [
            ("BERSERK", "Berserk"),
            ("SPY×FAMILY", "Spy x Family"),
            (
                "Frieren: Beyond Journey's End",
                "Frieren: Beyond Journey's End",
            ),
            ("GTO", "GTO"),
        ] {
            assert_eq!(tidy_title(raw), tidy, "{raw}");
        }
    }

    #[test]
    fn matches_names_and_authors() {
        let berserk = Work::from_search(search_docs().remove(0), &HashMap::new());
        assert!(names_exactly(&berserk, "berserk"));
        // Other names count: the romaji and the Japanese title.
        assert!(names_exactly(&berserk, "Beruseruku"));
        assert!(names_exactly(&berserk, "ベルセルク"));
        assert!(shares_a_word(&berserk, "Berserk Max"));
        assert!(!shares_a_word(&berserk, "Dune"));
        assert!(author_matches(&berserk, "Kentaro Miura"));
        assert!(author_matches(&berserk, "miura"));
        assert!(!author_matches(&berserk, "Eiichiro Oda"));
        let chugong = Work {
            authors: vec!["Chu-Gong".into()],
            ..Work::default()
        };
        assert!(author_matches(&chugong, "Chugong"));
    }

    #[test]
    fn credits_without_a_role_come_last() {
        let page = Page {
            id: "x".into(),
            authors: Some(vec![
                Credit {
                    name: Some("Someone".into()),
                    role: Some("Unknown".into()),
                },
                Credit {
                    name: Some("Drawer".into()),
                    role: Some("Artist".into()),
                },
                Credit {
                    name: Some("Writer".into()),
                    role: Some("Author".into()),
                },
            ]),
            ..Page::default()
        };
        assert_eq!(
            Work::from_page(page).authors,
            ["Writer", "Drawer", "Someone"]
        );
    }
}
