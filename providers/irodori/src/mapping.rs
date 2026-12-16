use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::irodori::Product;
use crate::PUBLIC_SITE;

/// Longest description BookOrbit keeps.
const MAX_DESCRIPTION_CHARS: usize = 50_000;

pub const PUBLISHER: &str = "Irodori Comics";
pub const ADULT_GENRE: &str = "Adult";
const PHYSICAL_TAG: &str = "Physical Book";

/// The spec's schema. Fields after the blank line are proposed extensions that a client which
/// does not know them ignores.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookMetadata {
    pub media_type: String,
    pub provider_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub publisher: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cover: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub series: Vec<Series>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language_code: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pages: i64,

    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub original_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating_count: Option<i64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Series {
    pub series: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sequence: String,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

// Translations end in the language: "Ma femme est une oni (FRENCH)".
static LANGUAGE_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)\s*\((english|french|spanish|chinese|thai)\)\s*$"));
// Thai editions also start with "[TH]".
static LANGUAGE_PREFIX: LazyLock<Regex> = LazyLock::new(|| regex(r"^\[[A-Z]{2}\]\s*"));
static PHYSICAL_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)\s*\(physical (?:book|edition)\)\s*$"));
// "My Wife Is an Oni 07", "A Spritz of Subservience Part 4", "Lewd Club Vol. 2": a number at the
// end of the shop's own title is the work's place in a series.
static TRAILING_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)^(.*?\pL.*?)[\s,:\-\x{2013}\x{2014}]+(?:(?:vol(?:ume)?\.?|part|#)\s*)?0*([0-9]{1,2})$",
    )
});
// In a query the number must be marked, as MangaBaka reads it: "Berserk Vol. 3", "Berserk v03",
// "One Piece #5". A bare trailing number stays in the query, where it matches the shop's title.
static QUERY_VOLUME: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)(?:(?-u:\b)(?:vol(?:ume)?|v|part)\.?\s*|#\s*)0*([0-9]{1,3})(?-u:\b)")
});
static TRAILING_JUNK: LazyLock<Regex> =
    LazyLock::new(|| regex(r"[\s,.:;_\-\x{2013}\x{2014}(\[]+$"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| regex(r"\s+"));
static DIGITS: LazyLock<Regex> = LazyLock::new(|| regex(r"\d+"));

/// The shop's title without the markers it adds to the name: the language of a translation, "[TH]",
/// "(Physical Book)". Returns the title, its language and whether it is the printed edition.
pub fn clean_title(name: &str) -> (String, &'static str, bool) {
    let mut title = name.trim().to_string();
    let mut physical = false;
    let mut language = "";
    // Either marker may come last: "My Wife Is an Oni 01 (Physical Book)".
    for _ in 0..2 {
        if let Some(c) = LANGUAGE_SUFFIX.captures(&title) {
            language = language_code(&c[1]);
            title = title[..c.get(0).expect("whole match").start()].to_string();
        }
        if PHYSICAL_SUFFIX.is_match(&title) {
            physical = true;
            title = PHYSICAL_SUFFIX.replace(&title, "").into_owned();
        }
    }
    let title = LANGUAGE_PREFIX.replace(title.trim(), "").trim().to_string();
    (title, language, physical)
}

fn language_code(name: &str) -> &'static str {
    match name.to_ascii_lowercase().as_str() {
        "french" => "fr",
        "spanish" => "es",
        "chinese" => "zh",
        "thai" => "th",
        _ => "en",
    }
}

/// The shop's imprints by language, as they appear on a product's badges.
fn label_language(labels: &[String]) -> &'static str {
    for label in labels {
        match label.to_lowercase().as_str() {
            "irodori citron" => return "fr",
            "irodori feng-li" => return "zh",
            _ => {}
        }
    }
    ""
}

/// The series and its number, when the title ends in one: ("My Wife Is an Oni", "7").
pub fn split_series(title: &str) -> Option<(String, String)> {
    let c = TRAILING_NUMBER.captures(title.trim())?;
    let series = TRAILING_JUNK.replace(c[1].trim(), "").trim().to_string();
    let number = c[2].parse::<u32>().ok().filter(|n| *n > 0)?;
    (!series.is_empty()).then(|| (series, number.to_string()))
}

/// Takes a marked volume number off a search query: ("Berserk", "3") for "Berserk Vol. 3".
pub fn split_query_volume(query: &str) -> (String, String) {
    let Some(captures) = QUERY_VOLUME.captures(query) else {
        return (query.to_string(), String::new());
    };
    let whole = captures.get(0).expect("whole match");
    let rest = format!("{} {}", &query[..whole.start()], &query[whole.end()..]);
    let rest = SPACES.replace_all(&rest, " ");
    let rest = TRAILING_JUNK.replace_all(rest.trim(), "").into_owned();
    let number = captures[1].parse::<u32>().unwrap_or(0);
    if rest.is_empty() || number == 0 {
        return (query.to_string(), String::new());
    }
    (rest, number.to_string())
}

/// An all-ages work carries the shop's "Irodori Aqua" badge, and its page title ends in that
/// imprint. Everything else the shop sells is 18+.
pub fn is_adult(p: &Product) -> bool {
    let aqua = p
        .labels
        .iter()
        .any(|label| label.eq_ignore_ascii_case("irodori aqua"))
        || p.page_title.to_lowercase().ends_with("irodori aqua");
    !aqua
}

pub fn map_product(p: &Product) -> BookMetadata {
    let (title, suffix_language, physical) = clean_title(&p.name);
    let language = match (suffix_language, label_language(&p.labels)) {
        ("", "") => "en",
        ("", from_label) => from_label,
        (from_name, _) => from_name,
    };
    let adult = is_adult(p);
    let description: String = p
        .description
        .join("\n\n")
        .chars()
        .take(MAX_DESCRIPTION_CHARS)
        .collect();
    // "FR" and "TW" among the tags only repeat the language.
    let language_tags = ["EN", "FR", "ES", "TW", "CN", "ZH", "TH"];
    let tags = unique(
        p.tags
            .iter()
            .filter(|tag| !language_tags.contains(&tag.trim()))
            .cloned()
            .chain(physical.then(|| PHYSICAL_TAG.to_string())),
    );
    let series = split_series(&title)
        .map(|(series, sequence)| vec![Series { series, sequence }])
        .unwrap_or_default();
    let rating = p
        .rating
        .parse::<f64>()
        .ok()
        .filter(|r| *r > 0.0 && *r <= 5.0);
    let rating_count = p.review_count.parse::<i64>().ok().filter(|n| *n > 0);
    let has_rating = rating.is_some() && rating_count.is_some();

    BookMetadata {
        media_type: "comic".into(),
        provider_id: p.id.clone(),
        url: if p.url.starts_with("https://") || p.url.starts_with("http://") {
            p.url.clone()
        } else {
            format!(
                "{PUBLIC_SITE}/index.php?route=product/product&product_id={}",
                p.id
            )
        },
        authors: unique(Some(p.artist.clone()).into_iter()),
        publisher: PUBLISHER.into(),
        description,
        cover: cover(&p.image),
        genres: if adult {
            vec![ADULT_GENRE.to_string()]
        } else {
            Vec::new()
        },
        tags,
        series,
        language_code: language.to_string(),
        pages: DIGITS
            .find(&p.pages)
            .and_then(|m| m.as_str().parse::<i64>().ok())
            .filter(|pages| (1..100_000).contains(pages))
            .unwrap_or(0),
        original_title: Some(p.original_title.trim().to_string())
            .filter(|original| has_japanese(original) && *original != title)
            .unwrap_or_default(),
        rating: rating.filter(|_| has_rating),
        rating_count: rating_count.filter(|_| has_rating),
        title,
    }
}

/// The cover from the page's schema.org data. Guests see a placeholder in the page itself, which
/// is never used.
fn cover(image: &str) -> String {
    let image = image.trim();
    if image.starts_with("https://") && !image.contains("Birds_Background") {
        image.to_string()
    } else {
        String::new()
    }
}

/// The shop fills `mpn` with the Japanese title, but not always; a code or an English name is
/// not one.
fn has_japanese(text: &str) -> bool {
    text.chars().any(|c| {
        ('\u{3040}'..='\u{30ff}').contains(&c)
            || ('\u{3400}'..='\u{4dbf}').contains(&c)
            || ('\u{4e00}'..='\u{9fff}').contains(&c)
    })
}

/// Words of a title for comparing: lower case, numbers without leading zeros, so "Oni 07" is "oni 7".
pub fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| {
            if word.bytes().all(|b| b.is_ascii_digit()) {
                let trimmed = word.trim_start_matches('0');
                if trimmed.is_empty() { "0" } else { trimmed }.to_string()
            } else {
                word.to_string()
            }
        })
        .collect()
}

/// How well a suggestion's name answers the query, lower first: the same title, then the asked-for
/// number of the asked-for series, then every word of the query, then the rest.
pub fn rank(name: &str, query: &str, series: &str, volume: &str) -> u8 {
    let (title, _, _) = clean_title(name);
    let have = words(&title);
    if have == words(query) {
        return 0;
    }
    if !volume.is_empty() {
        if let Some((name_series, number)) = split_series(&title) {
            if number == volume && words(&name_series) == words(series) {
                return 1;
            }
        }
    }
    let have: HashSet<&String> = have.iter().collect();
    if words(query).iter().all(|word| have.contains(word)) {
        2
    } else {
        3
    }
}

/// True when the record is by the asked-for author: the same name, ignoring case, separators and
/// word order ("Gatari Kurosu" is "Kurosu Gatari").
pub fn author_matches(book: &BookMetadata, author: &str) -> bool {
    let mut wanted = words(author);
    if wanted.is_empty() {
        return true;
    }
    wanted.sort();
    book.authors.iter().any(|name| {
        let mut have = words(name);
        have.sort();
        have == wanted || compact(name).contains(&compact(author))
    })
}

fn compact(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn unique(list: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    list.map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty() && seen.insert(compact(value)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::irodori::parse_product;

    fn book(id: &str) -> BookMetadata {
        let html = match id {
            "6711" => include_str!("../testdata/product-6711.html"),
            "6918" => include_str!("../testdata/product-6918.html"),
            "7158" => include_str!("../testdata/product-7158.html"),
            _ => unreachable!("no fixture for {id}"),
        };
        map_product(&parse_product(id, html).expect("fixture is a product page"))
    }

    #[test]
    fn maps_an_adult_work() {
        let b = book("6711");
        assert_eq!(
            (
                b.media_type.as_str(),
                b.provider_id.as_str(),
                b.title.as_str()
            ),
            ("comic", "6711", "Single MILF Balances the Books")
        );
        assert_eq!(b.authors, ["Fuzinoe 13B"]);
        assert_eq!(b.publisher, "Irodori Comics");
        assert_eq!(b.original_title, "シングルマザー青木さんの家計術");
        assert_eq!((b.language_code.as_str(), b.pages), ("en", 44));
        assert_eq!(b.genres, ["Adult"]);
        assert!(b.tags.contains(&"MILF".to_string()));
        assert!(b.series.is_empty(), "{:?}", b.series);
        assert!(b.description.starts_with("Rikako is finding it harder"));
        assert!(b.cover.ends_with("_WS_001v2-850x1200.jpg"), "{}", b.cover);
        assert_eq!((b.rating, b.rating_count), (Some(5.0), Some(1)));
        assert_eq!(
            b.url,
            "https://irodoricomics.com/Single-MILF-Balances-the-Books"
        );
    }

    #[test]
    fn maps_an_all_ages_volume() {
        let b = book("6918");
        assert_eq!(b.title, "My Wife is an Oni 13");
        assert!(b.genres.is_empty(), "{:?}", b.genres);
        assert_eq!(
            b.series,
            [Series {
                series: "My Wife is an Oni".into(),
                sequence: "13".into()
            }]
        );
        assert_eq!(b.original_title, "鬼嫁と結婚してしまった結果13");
        assert_eq!((b.authors[0].as_str(), b.pages), ("Yamato Nadeshiko", 26));
        assert!(b.rating.is_none() && b.rating_count.is_none());
        // The shop lists "Comedy" twice.
        assert_eq!(
            b.tags,
            [
                "Comedy",
                "Vanilla",
                "Romance",
                "Demon Girl",
                "Short male lead",
                "Tsundere female lead"
            ]
        );
    }

    #[test]
    fn maps_a_translation() {
        let b = book("7158");
        assert_eq!(b.title, "C'est qui le patron, maintenant ?!");
        assert_eq!(b.language_code, "fr");
        assert_eq!(b.genres, ["Adult"]);
        assert!(!b.tags.contains(&"FR".to_string()), "{:?}", b.tags);
        assert!(b.tags.contains(&"Office Lady".to_string()));
        assert!(b.series.is_empty());
    }

    #[test]
    fn cleans_the_shop_markers_off_a_title() {
        assert_eq!(
            clean_title("My Wife Is an Oni 01 (Physical Book)"),
            ("My Wife Is an Oni 01".to_string(), "", true)
        );
        assert_eq!(
            clean_title("[TH] ที่รักฉันจะรุก อย่าบุกนะคะ 02 (THAI)"),
            ("ที่รักฉันจะรุก อย่าบุกนะคะ 02".to_string(), "th", false)
        );
        assert_eq!(
            clean_title("Aventuras de un harén de otro mundo 2 (SPANISH)"),
            (
                "Aventuras de un harén de otro mundo 2".to_string(),
                "es",
                false
            )
        );
        assert_eq!(
            clean_title("Bienvenidos a Mizuryukei Land (El 1.er día) (SPANISH)").0,
            "Bienvenidos a Mizuryukei Land (El 1.er día)"
        );
    }

    #[test]
    fn reads_the_number_at_the_end_of_a_title() {
        let split = |t: &str| split_series(t);
        assert_eq!(
            split("My Wife Is an Oni 07"),
            Some(("My Wife Is an Oni".into(), "7".into()))
        );
        assert_eq!(
            split("A Spritz of Subservience Part 4"),
            Some(("A Spritz of Subservience".into(), "4".into()))
        );
        assert_eq!(
            split("3 vs 1 Volleyball Match 10"),
            Some(("3 vs 1 Volleyball Match".into(), "10".into()))
        );
        assert_eq!(split("Drunk Pollination"), None);
        assert_eq!(split("Bewitched Reckoning 6 - FINAL"), None);
        assert_eq!(split("Room 101"), None);
        assert_eq!(split("2024"), None);
    }

    #[test]
    fn takes_a_marked_volume_off_a_query() {
        assert_eq!(
            split_query_volume("My Wife is an Oni Vol. 7"),
            ("My Wife is an Oni".into(), "7".into())
        );
        assert_eq!(
            split_query_volume("My Wife is an Oni #07"),
            ("My Wife is an Oni".into(), "7".into())
        );
        assert_eq!(
            split_query_volume("My Wife is an Oni 13"),
            ("My Wife is an Oni 13".into(), String::new())
        );
    }

    #[test]
    fn ranks_the_same_title_first() {
        let q = "My Wife is an Oni 7";
        assert_eq!(rank("My Wife Is an Oni 07", q, "", ""), 0);
        assert_eq!(rank("My Wife Is an Oni 07 (Physical Book)", q, "", ""), 0);
        assert_eq!(
            rank(
                "My Wife Is an Oni 07",
                "My Wife is an Oni",
                "My Wife is an Oni",
                "7"
            ),
            1
        );
        assert_eq!(rank("My Wife Is an Oni 17", q, "", ""), 3);
        assert_eq!(
            rank(
                "My Wife Is an Oni - Kyoto Date Chapter",
                "my wife oni",
                "",
                ""
            ),
            2
        );
    }

    #[test]
    fn matches_authors_in_any_order() {
        let b = book("7158");
        assert!(author_matches(&b, "Gatari Kurosu"));
        assert!(author_matches(&b, "kurosu-gatari"));
        assert!(author_matches(&b, ""));
        assert!(!author_matches(&b, "Fuzinoe 13B"));
    }
}
