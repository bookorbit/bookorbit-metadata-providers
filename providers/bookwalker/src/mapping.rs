use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::bookwalker::{Card, Credit, Product};
use crate::PUBLIC_SITE;

/// Longest description BookOrbit keeps.
const MAX_DESCRIPTION_CHARS: usize = 50_000;

/// The spec's schema. Fields after the blank line are proposed extensions that a client which
/// does not know them ignores.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookMetadata {
    pub media_type: String,
    pub provider_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subtitle: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub publisher: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub published_year: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cover: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub series: Vec<SeriesEntry>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language_code: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pages: u32,

    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub published_date: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating_count: Option<u64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct SeriesEntry {
    pub series: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sequence: String,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

// Queries are folded to ASCII digits and spaces first (see `fold`), so "３巻" reads as "3巻".
// "Berserk Vol. 3", "Berserk v03", "Berserk volume 3", "One Piece #3".
static LATIN_VOLUME: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)(?:(?-u:\b)(?:vol(?:ume)?|v)\.?\s*|#\s*)0*([0-9]{1,4}(?:\.[0-9]+)?)(?-u:\b)")
});
// "第3巻" (volume 3), "3巻", and a number in brackets at the end: "葬送のフリーレン（3）".
static JAPANESE_VOLUME: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"第\s*0*([0-9]{1,4})\s*巻|0*([0-9]{1,4})\s*巻|[(\[]\s*0*([0-9]{1,4})\s*[)\]]\s*$")
});
// A bare number at the end, after something else: "葬送のフリーレン 3", "ONE PIECE 50".
static TRAILING_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^(.*?[^0-9.\s])\s*0*([0-9]{1,4})$"));
static EMPTY_BRACKETS: LazyLock<Regex> = LazyLock::new(|| regex(r"\(\s*\)|\[\s*\]"));
static TRAILING_JUNK: LazyLock<Regex> =
    LazyLock::new(|| regex(r"[\s,.:;_\-\x{2013}\x{2014}(\[]+$"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| regex(r"\s+"));
// "【特装版】", "[新装版]": an edition note in front of a title.
static EDITION_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^\s*(?:【[^】]*】|\[[^\]]*\])\s*"));
// The volume right after a series name: "（3）", " 3", "24", "第3巻", "Vol.3", then the rest.
static VOLUME_AFTER_SERIES: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)^\s*[(\[]?\s*(?:第\s*)?(?:vol\.?\s*)?0*([0-9]{1,4}(?:\.[0-9]+)?)\s*巻?\s*[)\]]?(?:[^0-9.]|$)",
    )
});
// A volume at the very end of a title: "ONE PIECE モノクロ版 50", "〇〇（3）", "「〇〇2」".
static VOLUME_AT_END: LazyLock<Regex> =
    LazyLock::new(|| regex(r"[^0-9.]\s*[(\[]?\s*(?:第\s*)?0*([0-9]{1,4})\s*巻?\s*[)\]」』]?\s*$"));
static DATE: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"([0-9]{4})(?:\s*[-/.年]\s*([0-9]{1,2})(?:\s*[-/.月]\s*([0-9]{1,2}))?)?")
});
static BLANK_LINES: LazyLock<Regex> =
    LazyLock::new(|| regex(r"\n[ \t\u{3000}]*\n(?:[ \t\u{3000}]*\n)+"));

/// Credits that wrote or drew the book. Illustrators of a novel (イラスト), character designers,
/// script writers of a novelisation and translators are left out, as a library shelves a book
/// under its author.
const AUTHOR_ROLES: &[&str] = &[
    "著者",
    "著",
    "作",
    "原作",
    "作画",
    "漫画",
    "マンガ",
    "まんが",
    "画",
    "絵",
    "文",
    "作・絵",
    "原著",
    "文・絵",
    "作画・原作",
    "ストーリー",
    "シナリオ",
];

/// Folds full-width ASCII ("１２", "ＶＯＬ") and the ideographic space to their plain forms, one
/// character for one, so a position in the folded text is the same position in the original.
pub fn fold(text: &str) -> String {
    text.chars().map(fold_char).collect()
}

fn fold_char(c: char) -> char {
    match c {
        '\u{3000}' => ' ',
        '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
        _ => c,
    }
}

/// A search query, split into the title BookWalker knows and the volume a file is of.
#[derive(Debug, PartialEq)]
pub struct Wanted {
    pub title: String,
    pub volume: String,
}

/// Takes a volume number off a search query: "Berserk Vol. 3", "葬送のフリーレン 第3巻",
/// "葬送のフリーレン（３）" and "葬送のフリーレン 3" all ask for volume 3. BookWalker titles each
/// volume with its number, so the search sends the number back with the title, and the number only
/// decides which of the found volumes comes first. A query that is only a number ("86") is a title.
pub fn split_volume(query: &str) -> Wanted {
    let folded = fold(query.trim());
    let found = LATIN_VOLUME
        .captures(&folded)
        .map(|c| (c.get(0).expect("whole match").range(), c[1].to_string()))
        .or_else(|| {
            JAPANESE_VOLUME.captures(&folded).map(|c| {
                let number = c
                    .get(1)
                    .or_else(|| c.get(2))
                    .or_else(|| c.get(3))
                    .expect("one group matches");
                (
                    c.get(0).expect("whole match").range(),
                    number.as_str().to_string(),
                )
            })
        });
    if let Some((range, volume)) = found {
        let rest = format!("{} {}", &folded[..range.start], &folded[range.end..]);
        let rest = EMPTY_BRACKETS.replace_all(&rest, " ");
        let rest = SPACES.replace_all(&rest, " ");
        let rest = TRAILING_JUNK.replace_all(rest.trim(), "").into_owned();
        if !rest.is_empty() {
            return Wanted {
                title: rest,
                volume,
            };
        }
    }
    if let Some(c) = TRAILING_NUMBER.captures(&folded) {
        return Wanted {
            title: c[1].trim().to_string(),
            volume: c[2].to_string(),
        };
    }
    Wanted {
        title: SPACES.replace_all(&folded, " ").trim().to_string(),
        volume: String::new(),
    }
}

/// The words BookWalker is asked for: the title, and the volume number when there is one.
pub fn search_words(wanted: &Wanted) -> String {
    if wanted.volume.is_empty() {
        wanted.title.clone()
    } else {
        format!("{} {}", wanted.title, wanted.volume)
    }
}

/// Orders the found entries: the asked-for author's first, then the asked-for medium, then the
/// asked-for volume, then regular editions before special ones, then a series named exactly as
/// asked. BookWalker's own order decides the rest.
pub fn rank_cards(cards: Vec<Card>, wanted: &Wanted, author: &str, media_type: &str) -> Vec<Card> {
    let mut seen = HashSet::new();
    let mut cards: Vec<Card> = cards
        .into_iter()
        .filter(|card| seen.insert(card.uuid.clone()))
        .collect();
    let title = compact(&wanted.title);
    cards.sort_by_key(|card| {
        let is_comic = card.kind == "manga";
        (
            !card_author_matches(card, author),
            match media_type {
                "comic" => !is_comic,
                "book" => is_comic,
                _ => false,
            },
            volume_rank(card, wanted),
            is_special_edition(&card.title),
            compact(&without_label(&fold(&card.title), &fold(&card.label))) != title,
        )
    });
    cards
}

/// True when the list entry's author ("著：山田鐘人 他") is the asked-for one, with spaces and
/// punctuation ignored. The list shows only the first author.
fn card_author_matches(card: &Card, author: &str) -> bool {
    let wanted = compact(author);
    if wanted.is_empty() {
        return true;
    }
    let shown = card.author.trim_start_matches(['著', '：', ':']);
    let shown = shown.trim_end_matches(" 他").trim_end_matches('他');
    let have = compact(shown);
    !have.is_empty()
        && (have.contains(&wanted) || (have.chars().count() >= 2 && wanted.contains(&have)))
}

/// 0 for the asked-for volume of the asked-for title ("ソードアート・オンライン5" for
/// "ソードアート・オンライン 5"), 1 for a title that carries the number elsewhere
/// ("ソードアート・オンライン プログレッシブ5"), 2 for the rest. Always 0 without a volume.
fn volume_rank(card: &Card, wanted: &Wanted) -> u8 {
    let right_after = || {
        volume_after_series(&card.title, &wanted.title, &clean_label(&card.label))
            .is_some_and(|(volume, _)| volume == normalize_number(&wanted.volume))
    };
    if wanted.volume.is_empty() || right_after() {
        0
    } else if has_number(&card.title, &wanted.volume) {
        1
    } else {
        2
    }
}

/// True when the title carries this number on its own, not as part of a longer one: "（１３）" is 13,
/// not 3.
fn has_number(title: &str, number: &str) -> bool {
    let wanted = number.trim_start_matches('0');
    let folded = fold(title);
    folded
        .split(|c: char| !c.is_ascii_digit())
        .any(|digits| !digits.is_empty() && digits.trim_start_matches('0') == wanted)
}

fn is_special_edition(title: &str) -> bool {
    // Special and limited editions, and free samples ("【期間限定　無料お試し版】").
    [
        "特装版",
        "限定版",
        "特別版",
        "同梱版",
        "お試し版",
        "試し読み",
    ]
    .iter()
    .any(|marker| title.contains(marker))
}

/// A series or list title without its imprint: "葬送のフリーレン（少年サンデーコミックス）" is
/// "葬送のフリーレン". BookWalker appends the label in brackets, now and then with a stray tail
/// ("（少年サンデーコミックススペシャル小説版）版）"), so everything from the bracketed label on goes.
fn without_label(name: &str, label: &str) -> String {
    let name = name.trim();
    let label = label.trim();
    if !label.is_empty() {
        for (open, close) in [("（", "）"), ("(", ")")] {
            if let Some(at) = name.find(&format!("{open}{label}{close}")) {
                if at > 0 {
                    return name[..at].trim().to_string();
                }
            }
        }
    }
    name.to_string()
}

pub fn map_product(p: &Product) -> BookMetadata {
    let label = clean_label(&p.label);
    let series = without_label(&p.series, &label);
    let (volume, subtitle) = if series.is_empty() {
        (String::new(), String::new())
    } else {
        volume_in_title(&p.title, &series, &label)
    };
    let (published_year, published_date) = parse_date(if p.printed.is_empty() {
        &p.released
    } else {
        &p.printed
    });
    let description = BLANK_LINES
        .replace_all(p.description.trim(), "\n\n")
        .chars()
        .take(MAX_DESCRIPTION_CHARS)
        .collect();
    let mut genres = unique(p.genres.iter().cloned());
    if p.audience.eq_ignore_ascii_case("adult") {
        genres.push("Adult".into());
    }

    BookMetadata {
        media_type: media_type(&p.category).into(),
        provider_id: p.uuid.clone(),
        url: format!("{PUBLIC_SITE}/de{}/", p.uuid),
        title: p.title.trim().to_string(),
        subtitle,
        authors: authors(&p.credits),
        publisher: p.publisher.trim().to_string(),
        published_year,
        published_date,
        description,
        cover: p.cover.clone(),
        genres,
        // The label is the imprint a Japanese shop shelves the book under ("電撃文庫").
        tags: unique(Some(label).into_iter()),
        series: if series.is_empty() {
            Vec::new()
        } else {
            vec![SeriesEntry {
                series,
                sequence: volume,
            }]
        },
        language_code: "ja".into(),
        pages: p
            .pages
            .parse::<u32>()
            .ok()
            .filter(|pages| (1..100_000).contains(pages))
            .unwrap_or(0),
        rating: p
            .rating
            .filter(|rating| *rating > 0.0 && *rating <= 5.0 && p.rating_count.unwrap_or(0) > 0),
        rating_count: p
            .rating_count
            .filter(|count| *count > 0 && p.rating.is_some()),
    }
}

/// "マンガ" and "マンガ雑誌" are comics; light novels, fiction and everything else are books.
pub fn media_type(category: &str) -> &'static str {
    if category.contains("マンガ") || category.contains("コミック") {
        "comic"
    } else {
        "book"
    }
}

/// "――" stands for "no label" in the lists.
fn clean_label(label: &str) -> String {
    let label = label.trim();
    if label
        .chars()
        .all(|c| matches!(c, '―' | '-' | 'ー' | '—' | ' '))
    {
        String::new()
    } else {
        label.to_string()
    }
}

/// The volume number in a product title and what follows it, read against the series name:
/// "葬送のフリーレン（３）" in "葬送のフリーレン" is volume 3, "ソードアート・オンライン24
/// ユナイタル・リングIII" is volume 24 with the subtitle "ユナイタル・リングIII". A title that does not
/// start with the series name ("小学館ジュニア文庫 小説 アニメ 葬送のフリーレン ３") is read without its
/// label and edition note; one that has no number right after the series name is read by the
/// number at its end.
pub fn volume_in_title(title: &str, series: &str, label: &str) -> (String, String) {
    volume_after_series(title, series, label).unwrap_or_else(|| {
        match VOLUME_AT_END.captures(&fold(title.trim())) {
            Some(c) => (normalize_number(&c[1]), String::new()),
            None => (String::new(), String::new()),
        }
    })
}

/// The volume number right after the series name, and the subtitle after it, or `None` when the
/// title does not go on with a number after the series name.
fn volume_after_series(title: &str, series: &str, label: &str) -> Option<(String, String)> {
    let original: Vec<char> = title.trim().chars().collect();
    let folded: String = original.iter().map(|c| fold_char(*c)).collect();
    let series = fold(series);
    let series = EDITION_PREFIX.replace(&series, "");
    let label = fold(label);

    // Byte offset in `folded` where the rest of the title starts, after any edition note, label
    // and the series name.
    let mut start = EDITION_PREFIX
        .find(&folded)
        .map_or(0, |prefix| prefix.end());
    if !label.is_empty() && folded[start..].starts_with(&label) {
        start += label.len();
        start += folded[start..].len() - folded[start..].trim_start().len();
    }
    let rest = &folded[start..];
    if let Some(after) = strip_prefix_loosely(rest, &series) {
        let rest_start = start + after;
        let rest = &folded[rest_start..];
        if let Some(c) = VOLUME_AFTER_SERIES.captures(rest) {
            let number = c.get(1).expect("number");
            let mut end = rest_start + number.end();
            // Past the closing bracket and "巻", but not past the first character of the subtitle.
            let tail = &folded[end..];
            let skipped = tail
                .char_indices()
                .find(|(_, c)| !matches!(c, ' ' | ')' | ']' | '巻' | ':' | '-' | '/'))
                .map_or(tail.len(), |(i, _)| i);
            end += skipped;
            let subtitle = original_slice(&original, &folded, end).trim().to_string();
            return Some((normalize_number(number.as_str()), subtitle));
        }
    }
    None
}

/// The byte length of `prefix` at the start of `text`, comparing spaces loosely, or `None`.
fn strip_prefix_loosely(text: &str, prefix: &str) -> Option<usize> {
    let mut want = prefix.chars().filter(|c| !c.is_whitespace()).peekable();
    want.peek()?;
    for (i, c) in text.char_indices() {
        if c.is_whitespace() {
            continue;
        }
        match want.next() {
            Some(w) if w == c => {
                if want.peek().is_none() {
                    return Some(i + c.len_utf8());
                }
            }
            _ => return None,
        }
    }
    None
}

/// The original characters from the folded text's byte offset on. Folding maps one character to
/// one character, so counting characters lines both up.
fn original_slice(original: &[char], folded: &str, byte_offset: usize) -> String {
    let skip = folded[..byte_offset].chars().count();
    original[skip.min(original.len())..].iter().collect()
}

fn normalize_number(number: &str) -> String {
    let trimmed = number.trim_start_matches('0');
    if trimmed.is_empty() || trimmed.starts_with('.') {
        format!("0{trimmed}")
    } else {
        trimmed.to_string()
    }
}

fn authors(credits: &[Credit]) -> Vec<String> {
    let writes = |credit: &&Credit| {
        credit.role.is_empty()
            || credit
                .role
                .split(['・', '/', '／', '、'])
                .any(|part| AUTHOR_ROLES.contains(&part.trim()))
            || AUTHOR_ROLES.contains(&credit.role.as_str())
    };
    let chosen = unique(credits.iter().filter(writes).map(|c| c.name.clone()));
    if chosen.is_empty() {
        unique(credits.iter().map(|c| c.name.clone()))
    } else {
        chosen
    }
}

/// "2020/8/23" is a whole date; "2014/6", which older printed editions give, only a year.
pub fn parse_date(text: &str) -> (String, String) {
    let Some(c) = DATE.captures(text) else {
        return (String::new(), String::new());
    };
    let year = c[1].to_string();
    let part = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<u32>().ok());
    match (part(2), part(3)) {
        (Some(month @ 1..=12), Some(day @ 1..=31)) => {
            let date = format!("{year}-{month:02}-{day:02}");
            (year, date)
        }
        _ => (year, String::new()),
    }
}

/// Letters and digits only, lower-cased and folded: "ソードアート・オンライン" matches
/// "ソードアート オンライン".
fn compact(text: &str) -> String {
    fold(text)
        .chars()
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
    use crate::bookwalker::{parse_product, parse_search};

    fn product(uuid: &str) -> Product {
        let html = match uuid {
            "898cbc54-927d-428a-bfd3-20a0eaaaa6b1" => {
                include_str!("../testdata/product-898cbc54-927d-428a-bfd3-20a0eaaaa6b1.html")
            }
            "12ef1c6a-42ae-41a1-833e-e9b979849b57" => {
                include_str!("../testdata/product-12ef1c6a-42ae-41a1-833e-e9b979849b57.html")
            }
            "1e681cd1-a4ff-4b2a-b450-f78ef9e3b547" => {
                include_str!("../testdata/product-1e681cd1-a4ff-4b2a-b450-f78ef9e3b547.html")
            }
            "6cb748eb-9eeb-42b5-a04f-83ba829554ac" => {
                include_str!("../testdata/product-6cb748eb-9eeb-42b5-a04f-83ba829554ac.html")
            }
            "92a1f835-4f30-4e80-81cf-5cbebc5f92cc" => {
                include_str!("../testdata/product-92a1f835-4f30-4e80-81cf-5cbebc5f92cc.html")
            }
            "c7dfe554-c940-4930-8bb7-d096f2ab3d2a" => {
                include_str!("../testdata/product-c7dfe554-c940-4930-8bb7-d096f2ab3d2a.html")
            }
            "e3fcbcd2-ee0a-4c27-b944-8b0aa397ea02" => {
                include_str!("../testdata/product-e3fcbcd2-ee0a-4c27-b944-8b0aa397ea02.html")
            }
            _ => unreachable!("no fixture for {uuid}"),
        };
        parse_product(uuid, html).expect("fixture is a product page")
    }

    #[test]
    fn maps_a_manga_volume() {
        let b = map_product(&product("898cbc54-927d-428a-bfd3-20a0eaaaa6b1"));
        assert_eq!(
            (
                b.media_type.as_str(),
                b.provider_id.as_str(),
                b.title.as_str(),
                b.subtitle.as_str()
            ),
            (
                "comic",
                "898cbc54-927d-428a-bfd3-20a0eaaaa6b1",
                "葬送のフリーレン（１）",
                ""
            )
        );
        assert_eq!(
            b.series,
            [SeriesEntry {
                series: "葬送のフリーレン".into(),
                sequence: "1".into()
            }]
        );
        assert_eq!(b.authors, ["山田鐘人", "アベツカサ"]);
        assert_eq!(
            (
                b.publisher.as_str(),
                b.published_year.as_str(),
                b.published_date.as_str(),
                b.pages
            ),
            ("小学館", "2020", "2020-08-23", 200)
        );
        assert_eq!(b.tags, ["少年サンデーコミックス"]);
        assert_eq!(
            b.genres,
            ["少年マンガ", "男性向け", "ファンタジー", "週刊少年サンデー"]
        );
        assert_eq!((b.rating, b.rating_count), (Some(4.9), Some(2655)));
        assert_eq!(
            b.cover,
            "https://c.bookwalker.jp/81034a5f918ca2b2cb4aa40e304c81b/t_700x780.jpg"
        );
        assert_eq!(
            b.url,
            "https://bookwalker.jp/de898cbc54-927d-428a-bfd3-20a0eaaaa6b1/"
        );
        assert_eq!(b.language_code, "ja");
        assert!(b
            .description
            .starts_with("魔王を倒した勇者一行の後日譚ファンタジー\n\n魔王を倒した"));
        assert!(!b.description.contains("\n\n\n"));
    }

    #[test]
    fn maps_a_light_novel_with_its_subtitle_and_without_the_illustrator() {
        let b = map_product(&product("12ef1c6a-42ae-41a1-833e-e9b979849b57"));
        assert_eq!(b.media_type, "book");
        assert_eq!(b.title, "ソードアート・オンライン24　ユナイタル・リングIII");
        assert_eq!(b.subtitle, "ユナイタル・リングIII");
        assert_eq!(
            b.series,
            [SeriesEntry {
                series: "ソードアート・オンライン".into(),
                sequence: "24".into()
            }]
        );
        assert_eq!(b.authors, ["川原礫"]);
        assert_eq!((b.publisher.as_str(), b.pages), ("KADOKAWA", 319));
        // No reviews yet, so no rating.
        assert_eq!((b.rating, b.rating_count), (None, None));
    }

    #[test]
    fn the_printed_edition_dates_the_book() {
        // On sale as an ebook in 2016, printed in 2009.
        let b = map_product(&product("e3fcbcd2-ee0a-4c27-b944-8b0aa397ea02"));
        assert_eq!(
            (b.published_year.as_str(), b.published_date.as_str()),
            ("2009", "2009-04-10")
        );
        assert_eq!(b.series[0].sequence, "1");
        assert_eq!(b.subtitle, "アインクラッド");
    }

    #[test]
    fn reads_the_volume_of_a_title_that_starts_with_its_label() {
        let b = map_product(&product("6cb748eb-9eeb-42b5-a04f-83ba829554ac"));
        assert_eq!(
            b.series,
            [SeriesEntry {
                series: "小説\u{3000}アニメ\u{3000}葬送のフリーレン".into(),
                sequence: "3".into()
            }]
        );
        // The novelisation's writer and the manga's creators; not the anime's script writer.
        assert_eq!(b.authors, ["時海結以", "山田鐘人", "アベツカサ"]);
        assert_eq!(b.media_type, "book");
    }

    #[test]
    fn a_stray_tail_after_the_label_goes_with_it() {
        let b = map_product(&product("92a1f835-4f30-4e80-81cf-5cbebc5f92cc"));
        assert_eq!(b.series[0].series, "小説\u{3000}葬送のフリーレン");
        // "～前奏～" (prelude) is no volume.
        assert_eq!(b.series[0].sequence, "");
        // "原作・イラスト" counts for the original creator.
        assert_eq!(b.authors, ["八目迷", "山田鐘人", "アベツカサ"]);
    }

    #[test]
    fn a_numbered_sub_series_keeps_its_number() {
        let b = map_product(&product("1e681cd1-a4ff-4b2a-b450-f78ef9e3b547"));
        assert_eq!(
            b.series,
            [SeriesEntry {
                series: "ソードアート・オンライン\u{3000}マテリアル".into(),
                sequence: "1".into()
            }]
        );
        assert_eq!(b.subtitle, "シュガーリィ・デイズ");
    }

    #[test]
    fn manga_credits_keep_story_and_art() {
        let b = map_product(&product("c7dfe554-c940-4930-8bb7-d096f2ab3d2a"));
        // 構成 (composition) and キャラクターデザイン (character design) are left out.
        assert_eq!(b.authors, ["樹深", "川原礫"]);
        assert_eq!(b.series[0].series, "ソードアート・オンライン Re:Aincrad");
        assert_eq!(b.series[0].sequence, "1");
        assert_eq!(b.media_type, "comic");
    }

    #[test]
    fn reads_volumes_off_queries() {
        let cases = [
            ("Berserk Vol. 3", "Berserk", "3"),
            ("葬送のフリーレン 3", "葬送のフリーレン", "3"),
            ("葬送のフリーレン（３）", "葬送のフリーレン", "3"),
            ("葬送のフリーレン 第3巻", "葬送のフリーレン", "3"),
            ("葬送のフリーレン　１２巻", "葬送のフリーレン", "12"),
            ("ONE PIECE 050", "ONE PIECE", "50"),
            ("ソードアート・オンライン", "ソードアート・オンライン", ""),
            ("86", "86", ""),
            ("Mob Psycho 100", "Mob Psycho", "100"),
        ];
        for (query, title, volume) in cases {
            assert_eq!(
                split_volume(query),
                Wanted {
                    title: title.into(),
                    volume: volume.into()
                },
                "{query}"
            );
        }
        assert_eq!(
            search_words(&split_volume("葬送のフリーレン Vol.3")),
            "葬送のフリーレン 3"
        );
    }

    #[test]
    fn ranks_the_asked_for_volume_and_medium_first() {
        let cards = parse_search(include_str!("../testdata/search-frieren-3.html")).unwrap();
        let uuids = |cards: &[Card]| -> Vec<String> {
            cards.iter().map(|c| c.uuid[..8].to_string()).collect()
        };
        assert_eq!(uuids(&cards), ["7a2109c1", "a1689bf0", "6cb748eb"]);
        let wanted = split_volume("葬送のフリーレン 3");
        assert_eq!(
            uuids(&rank_cards(cards.clone(), &wanted, "", "comic")),
            ["a1689bf0", "7a2109c1", "6cb748eb"]
        );
        assert_eq!(
            uuids(&rank_cards(cards.clone(), &wanted, "", "book")),
            ["6cb748eb", "a1689bf0", "7a2109c1"]
        );
        assert_eq!(
            uuids(&rank_cards(cards, &wanted, "時海 結以", "")),
            ["6cb748eb", "a1689bf0", "7a2109c1"]
        );
    }

    #[test]
    fn ranks_the_series_named_as_asked_first() {
        let cards = parse_search(include_str!("../testdata/search-sao.html")).unwrap();
        assert_eq!(cards.len(), 6);
        assert_eq!(cards[0].kind, "manga");
        let ranked = rank_cards(cards, &split_volume("ソードアート・オンライン"), "", "book");
        assert_eq!(ranked[0].title, "ソードアート・オンライン（電撃文庫）");
        assert_eq!(ranked[0].uuid, "e3fcbcd2-ee0a-4c27-b944-8b0aa397ea02");
    }

    #[test]
    fn an_empty_list_is_no_results_and_a_wrong_page_is_none() {
        assert_eq!(
            parse_search(include_str!("../testdata/search-empty.html"))
                .unwrap()
                .len(),
            0
        );
        assert!(parse_search("<html><body>maintenance</body></html>").is_none());
        assert!(parse_product("x", include_str!("../testdata/not-found.html")).is_none());
        assert!(crate::bookwalker::looks_not_found(include_str!(
            "../testdata/not-found.html"
        )));
    }

    #[test]
    fn reads_dates_as_precisely_as_they_are_given() {
        assert_eq!(
            parse_date("2020/8/23"),
            ("2020".to_string(), "2020-08-23".to_string())
        );
        // An older printed edition, given to the month: the year alone.
        assert_eq!(parse_date("2014/6"), ("2014".to_string(), String::new()));
        assert_eq!(parse_date(""), (String::new(), String::new()));
    }

    #[test]
    fn reads_volumes_off_titles() {
        // Titles and series names as BookWalker writes them.
        let cases = [
            ("ONE PIECE モノクロ版 50", "ONE PIECE モノクロ版", "ジャンプコミックスDIGITAL", "50", ""),
            (
                "【特装版】葬送のフリーレン（１２） 特別短編小説付き特装版",
                "葬送のフリーレン",
                "少年サンデーコミックス",
                "12",
                "特別短編小説付き特装版",
            ),
            (
                "【TOジュニア文庫】本好きの下剋上　第三部　領主の養女２",
                "【TOジュニア文庫】本好きの下剋上",
                "TOジュニア文庫",
                "2",
                "",
            ),
            (
                "本好きの下剋上～司書になるためには手段を選んでいられません～第三部 「領地に本を広げよう！2」",
                "本好きの下剋上 第三部",
                "",
                "2",
                "",
            ),
            ("葬送のフリーレン 公式ファンブック", "葬送のフリーレン", "", "", ""),
        ];
        for (title, series, label, volume, subtitle) in cases {
            assert_eq!(
                volume_in_title(title, series, label),
                (volume.to_string(), subtitle.to_string()),
                "{title}"
            );
        }
    }

    #[test]
    fn the_volume_right_after_the_title_beats_a_number_elsewhere() {
        let card = |uuid: &str, title: &str| Card {
            uuid: uuid.into(),
            title: title.into(),
            kind: "light_novels".into(),
            label: "電撃文庫".into(),
            ..Card::default()
        };
        let cards = vec![
            card("prog", "ソードアート・オンライン プログレッシブ5"),
            card("main", "ソードアート・オンライン5　ファントム・バレット"),
            card(
                "none",
                "ソードアート・オンライン　マテリアル１　シュガーリィ・デイズ",
            ),
        ];
        let ranked = rank_cards(
            cards,
            &split_volume("ソードアート・オンライン 5"),
            "",
            "book",
        );
        let order: Vec<&str> = ranked.iter().map(|c| c.uuid.as_str()).collect();
        assert_eq!(order, ["main", "prog", "none"]);
    }

    #[test]
    fn folds_full_width_text_character_for_character() {
        assert_eq!(fold("ＯＮＥ　ＰＩＥＣＥ（１２）"), "ONE PIECE(12)");
        assert_eq!(fold("葬送").chars().count(), 2);
    }

    #[test]
    fn adult_pages_are_marked() {
        let mut p = product("898cbc54-927d-428a-bfd3-20a0eaaaa6b1");
        assert_eq!(p.audience, "general");
        p.audience = "adult".into();
        assert!(map_product(&p).genres.contains(&"Adult".to_string()));
    }
}
