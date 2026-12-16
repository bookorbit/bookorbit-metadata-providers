use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::ndl;
use crate::openbd;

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
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub isbn13: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub isbn10: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub series: Vec<Series>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language_code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,

    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub published_date: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Series {
    pub series: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sequence: String,
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

// "Berserk Vol. 3", "Berserk v03", "Berserk volume 3", "One Piece #3", as MangaBaka reads them.
static VOLUME: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)(?:(?-u:\b)(?:vol(?:ume)?|v)\.?\s*|#\s*)0*([0-9]{1,4}(?:\.[0-9]+)?)(?-u:\b)")
});
// "チェンソーマン 第3巻", "チェンソーマン 3巻".
static KAN: LazyLock<Regex> = LazyLock::new(|| regex(r"第?\s*0*([0-9]{1,4})\s*巻"));
// "チェンソーマン (3)", "チェンソーマン（3）" at the end.
static BRACKETED: LazyLock<Regex> =
    LazyLock::new(|| regex(r"[(\[（［]\s*0*([0-9]{1,4})\s*[)\]）］]\s*$"));
// "チェンソーマン 3": a number on its own at the end, read as a volume only after Japanese text.
static TRAILING: LazyLock<Regex> = LazyLock::new(|| regex(r"\s0*([0-9]{1,4})\s*$"));
static EMPTY_BRACKETS: LazyLock<Regex> = LazyLock::new(|| regex(r"\(\s*\)|\[\s*\]"));
static TRAILING_JUNK: LazyLock<Regex> =
    LazyLock::new(|| regex(r"[\s,.:;_\-\x{2013}\x{2014}(\[]+$"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| regex(r"\s+"));
// The NDL writes a volume into the title when the record has no volume field:
// "明け凪のメーテル : 瑞原明奈物語. 2".
static TITLE_VOLUME: LazyLock<Regex> = LazyLock::new(|| regex(r"^(.*\S)\.\s*([0-9]{1,4})$"));
// ISBD's parallel title: "チェンソーマン = Chain saw man".
static PARALLEL_TITLE: LazyLock<Regex> = LazyLock::new(|| regex(r"\s+=\s+[^:]*"));
static PAGES: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)([0-9]+)\s*(?:p\b|pages?\b|ページ|頁)"));
static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)^(?:vol(?:ume)?\.?|no\.?|#|第|巻)?\s*([0-9]+(?:\.[0-9]+)?)\s*巻?$")
});
static LIFE_DATES: LazyLock<Regex> = LazyLock::new(|| regex(r"^[0-9?]{1,4}\s*-\s*[0-9?]{0,4}$"));

/// Full-width ASCII ("３", "Ｖｏｌ") as ASCII, and the ideographic space as a space.
pub fn fold_width(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            '\u{3000}' => ' ',
            _ => c,
        })
        .collect()
}

/// Japanese script: kana or kanji.
fn has_japanese(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{FF66}'..='\u{FF9F}')
    })
}

/// Takes a volume number off a search query: the NDL files the title and the number apart.
pub fn split_volume(query: &str) -> (String, String) {
    let query = SPACES
        .replace_all(&fold_width(query), " ")
        .trim()
        .to_string();
    for pattern in [&*VOLUME, &*KAN, &*BRACKETED, &*TRAILING] {
        let Some(captures) = pattern.captures(&query) else {
            continue;
        };
        let whole = captures.get(0).expect("whole match");
        let rest = format!("{} {}", &query[..whole.start()], &query[whole.end()..]);
        let rest = EMPTY_BRACKETS.replace_all(&rest, " ");
        let rest = SPACES.replace_all(&rest, " ");
        let rest = TRAILING_JUNK.replace_all(rest.trim(), "").into_owned();
        if rest.is_empty() || (std::ptr::eq(pattern, &*TRAILING) && !has_japanese(&rest)) {
            continue;
        }
        return (rest, captures[1].to_string());
    }
    (query, String::new())
}

/// The number in a volume as the NDL writes it ("3", "第3巻", "３", "VOL.3"), or nothing for "上"
/// or "2025-2026".
pub fn volume_number(volume: &str) -> String {
    let folded = fold_width(volume);
    let Some(captures) = NUMBER.captures(folded.trim()) else {
        return String::new();
    };
    let bare = captures.get(1).map(|m| m.as_str()).unwrap_or_default();
    if bare.len() > 8 {
        return String::new();
    }
    let (whole, fraction) = match bare.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (bare, None),
    };
    let whole = match whole.trim_start_matches('0') {
        "" => "0",
        digits => digits,
    };
    match fraction {
        Some(fraction) => format!("{whole}.{fraction}"),
        None => whole.to_string(),
    }
}

/// A title for comparing against what was asked for: width folded, lowercase, no spaces or
/// punctuation.
pub fn comparable(title: &str) -> String {
    fold_width(title)
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// The title the series is known by, and the volume, from an NDL record.
pub fn series_and_volume(record: &ndl::Record) -> (String, String) {
    let title = PARALLEL_TITLE.replace(&record.title, "").trim().to_string();
    if !record.volume.is_empty() {
        return (title, fold_width(&record.volume).trim().to_string());
    }
    match TITLE_VOLUME.captures(&title) {
        Some(c) => (c[1].trim().to_string(), c[2].to_string()),
        None => (title, String::new()),
    }
}

/// "藤本, タツキ" is 藤本タツキ, "尾田, 栄一郎, 1975-" is 尾田栄一郎 and "Fujimoto, Tatsuki" is
/// Tatsuki Fujimoto: the order a Japanese book and an English one print the name in.
pub fn person_name(raw: &str) -> String {
    let folded = fold_width(raw);
    let parts: Vec<&str> = folded
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty() && !LIFE_DATES.is_match(part))
        .collect();
    let japanese = has_japanese(&folded);
    let joined = match parts.as_slice() {
        [] => String::new(),
        [one] => one.to_string(),
        [family, given, ..] if japanese => format!("{family}{given}"),
        [family, given, ..] => format!("{given} {family}"),
    };
    if japanese {
        // Japanese names are written without a space between family and given name.
        joined.split_whitespace().collect()
    } else {
        joined
    }
}

/// Manga by the NDL's classification (NDC 726.1, but not 726.101 and the like, which are books
/// about manga), its genre, or the C-code (format 9 is comics, subject 79 is comics).
pub fn is_comic(record: Option<&ndl::Record>, ccode: &str) -> bool {
    let by_ndl = record.is_some_and(|r| {
        r.ndc == "726.1"
            || r.genres.iter().any(|g| {
                let g = g.to_lowercase();
                g == "漫画" || g == "マンガ" || g.contains("comic") || g.contains("manga")
            })
    });
    let by_ccode = ccode.len() == 4 && (&ccode[1..2] == "9" || &ccode[2..] == "79");
    by_ndl || by_ccode
}

/// The subject part of a C-code (its last two digits), as the Japanese book trade names it.
pub fn ccode_genre(ccode: &str) -> &'static str {
    if ccode.len() != 4 {
        return "";
    }
    match &ccode[2..] {
        "00" => "総記",
        "01" => "百科事典",
        "02" => "年鑑・雑誌",
        "04" => "情報科学",
        "10" => "哲学",
        "11" => "心理学",
        "12" => "倫理学",
        "14" => "宗教",
        "15" => "仏教",
        "16" => "キリスト教",
        "20" => "歴史総記",
        "21" => "日本歴史",
        "22" => "外国歴史",
        "23" => "伝記",
        "25" => "地理",
        "26" => "旅行",
        "30" => "社会科学総記",
        "31" => "政治",
        "32" => "法律",
        "33" => "経済・財政・統計",
        "34" => "経営",
        "36" => "社会",
        "37" => "教育",
        "39" => "民族・風習",
        "40" => "自然科学総記",
        "41" => "数学",
        "42" => "物理学",
        "43" => "化学",
        "44" => "天文・地学",
        "45" => "生物学",
        "47" => "医学・歯学・薬学",
        "50" => "工学総記",
        "51" => "土木",
        "52" => "建築",
        "53" => "機械",
        "54" => "電気",
        "55" => "電子通信",
        "56" => "海事",
        "57" => "採鉱・冶金",
        "58" => "その他の工業",
        "60" => "産業総記",
        "61" => "農林業",
        "62" => "水産業",
        "63" => "商業",
        "65" => "交通・通信",
        "70" => "芸術総記",
        "71" => "絵画・彫刻",
        "72" => "写真・工芸",
        "73" => "音楽・舞踊",
        "74" => "演劇・映画",
        "75" => "体育・スポーツ",
        "76" => "諸芸・娯楽",
        "77" => "家事",
        "78" => "日記・手帳",
        "79" => "コミックス・劇画",
        "80" => "語学総記",
        "81" => "日本語",
        "82" => "英米語",
        "84" => "ドイツ語",
        "85" => "フランス語",
        "87" => "各国語",
        "90" => "文学総記",
        "91" => "日本文学総記",
        "92" => "日本文学詩歌",
        "93" => "日本文学小説・物語",
        "95" => "日本文学評論・随筆",
        "97" => "外国文学小説",
        "98" => "外国文学その他",
        _ => "",
    }
}

/// One book from whatever the two sources know of it. The NDL's catalogue record leads, since it
/// has the volume and series for nearly every book; openBD adds what publishers supply.
pub fn map_book(
    isbn13: &str,
    record: Option<&ndl::Record>,
    supplied: Option<&openbd::Record>,
) -> BookMetadata {
    let mut book = BookMetadata {
        provider_id: isbn13.to_string(),
        isbn13: isbn13.to_string(),
        isbn10: to_isbn10(isbn13),
        ..Default::default()
    };
    let ccode = supplied.map(|s| s.ccode.as_str()).unwrap_or_default();

    let (series, volume) = match (record, supplied) {
        (Some(record), _) => series_and_volume(record),
        (None, Some(supplied)) => (supplied.title.clone(), supplied.volume.clone()),
        (None, None) => (String::new(), String::new()),
    };
    // A volume reads as its number where it has one: "葬送のフリーレン 3", not "VOL.3".
    let number = volume_number(&volume);
    book.title = match (record, number.as_str(), volume.as_str()) {
        (None, _, _) | (_, _, "") => series.clone(),
        (_, "", raw) => format!("{series} {raw}"),
        (_, number, _) => format!("{series} {number}"),
    };
    if !volume.is_empty() && !series.is_empty() {
        book.series = vec![Series {
            series: series.clone(),
            sequence: number,
        }];
    }
    // The catalogue's title already carries the subtitle after " : "; only a volume's own title
    // is added. Without a catalogue record, the publisher's subtitle is.
    book.subtitle = match (record, supplied) {
        (Some(r), _) => r.volume_title.clone(),
        (None, Some(s)) => s.subtitle.clone(),
        (None, None) => String::new(),
    };

    book.authors = match record {
        Some(r) if !r.creators.is_empty() => r.creators.iter().map(|c| person_name(c)).collect(),
        _ => supplied
            .map(|s| {
                s.contributors
                    .iter()
                    .map(|c| person_name(&c.name))
                    .collect()
            })
            .unwrap_or_default(),
    };
    book.authors.retain(|name| !name.is_empty());
    book.authors.dedup();

    book.publisher = record
        .and_then(|r| r.publishers.first())
        .map(|p| p.trim_start_matches('[').trim_end_matches(']').to_string())
        .filter(|p| !p.is_empty())
        .or_else(|| supplied.map(|s| s.publisher.clone()))
        .unwrap_or_default();

    let supplied_date = supplied.map(|s| date(&s.pub_date)).unwrap_or_default();
    book.published_date = if supplied_date.is_empty() {
        record.map(|r| issued_date(&r.issued)).unwrap_or_default()
    } else {
        supplied_date
    };
    book.published_year = record
        .map(|r| r.year.clone())
        .filter(|y| y.len() == 4 && y.bytes().all(|b| b.is_ascii_digit()))
        .or_else(|| book.published_date.get(..4).map(str::to_string))
        .unwrap_or_default();

    book.pages = record
        .and_then(|r| PAGES.captures(&r.extent))
        .and_then(|c| c[1].parse().ok())
        .filter(|pages| *pages > 0)
        .or_else(|| supplied.and_then(|s| s.pages));

    if let Some(supplied) = supplied {
        book.description = supplied.description.clone();
        book.cover = supplied.cover.clone();
    }

    let mut genres = record.map(|r| r.genres.clone()).unwrap_or_default();
    let trade = ccode_genre(ccode);
    if !trade.is_empty() && !genres.iter().any(|g| g == trade) {
        genres.push(trade.to_string());
    }
    book.genres = genres;
    book.tags = record.map(|r| r.subjects.clone()).unwrap_or_default();

    book.media_type = if is_comic(record, ccode) {
        "comic"
    } else {
        "book"
    }
    .to_string();
    let japanese = supplied.is_some_and(|s| s.language == "jpn")
        || record.is_some_and(|r| r.publication_place == "JP")
        || isbn13.starts_with("9784");
    if japanese {
        book.language_code = "ja".into();
    }
    book.url = match (record, supplied) {
        (Some(r), _) if r.link.starts_with("https://") => r.link.clone(),
        (_, Some(_)) => format!("https://www.hanmoto.com/bd/isbn/{isbn13}"),
        _ => String::new(),
    };
    book
}

/// openBD's "20150901" or "201903" as "2015-09-01" or "2019-03".
fn date(raw: &str) -> String {
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return String::new();
    }
    match raw.len() {
        8 => format!("{}-{}-{}", &raw[..4], &raw[4..6], &raw[6..]),
        6 => format!("{}-{}", &raw[..4], &raw[4..]),
        4 => raw.to_string(),
        _ => String::new(),
    }
}

/// The NDL's "2019.3" as "2019-03". A bracketed, guessed year ("[2025]") is no date.
fn issued_date(raw: &str) -> String {
    let mut parts = raw.trim().split('.');
    let (Some(year), month) = (parts.next(), parts.next()) else {
        return String::new();
    };
    if year.len() != 4 || !year.bytes().all(|b| b.is_ascii_digit()) {
        return String::new();
    }
    match month.and_then(|m| m.parse::<u32>().ok()) {
        Some(month) if (1..=12).contains(&month) => format!("{year}-{month:02}"),
        _ => year.to_string(),
    }
}

/// An ISBN-10 or ISBN-13 with its check digit right, without separators; empty otherwise.
pub fn normalize_isbn(s: &str) -> String {
    let isbn: String = fold_width(s)
        .to_uppercase()
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == 'X')
        .collect();
    match isbn.len() {
        10 if valid_isbn10(&isbn) => isbn,
        13 if valid_isbn13(&isbn) => isbn,
        _ => String::new(),
    }
}

fn valid_isbn10(s: &str) -> bool {
    let mut sum = 0;
    for (i, c) in s.chars().enumerate() {
        let digit = match c {
            'X' if i == 9 => 10,
            '0'..='9' => c as u32 - '0' as u32,
            _ => return false,
        };
        sum += digit * (10 - i as u32);
    }
    sum % 11 == 0
}

fn valid_isbn13(s: &str) -> bool {
    (s.starts_with("978") || s.starts_with("979"))
        && s.bytes().all(|b| b.is_ascii_digit())
        && s.bytes()
            .enumerate()
            .map(|(i, b)| (b - b'0') as u32 * if i % 2 == 0 { 1 } else { 3 })
            .sum::<u32>()
            % 10
            == 0
}

/// A valid ISBN-10 or ISBN-13 as ISBN-13.
pub fn to_isbn13(isbn: &str) -> String {
    if isbn.len() != 10 {
        return isbn.to_string();
    }
    let body = format!("978{}", &isbn[..9]);
    let sum: u32 = body
        .bytes()
        .enumerate()
        .map(|(i, b)| (b - b'0') as u32 * if i % 2 == 0 { 1 } else { 3 })
        .sum();
    format!("{body}{}", (10 - sum % 10) % 10)
}

/// The ISBN-10 of a 978 ISBN-13; 979 numbers have none.
pub fn to_isbn10(isbn13: &str) -> String {
    if isbn13.len() != 13 || !isbn13.starts_with("978") {
        return String::new();
    }
    let body = &isbn13[3..12];
    let sum: u32 = body
        .bytes()
        .enumerate()
        .map(|(i, b)| (b - b'0') as u32 * (10 - i as u32))
        .sum();
    let check = (11 - sum % 11) % 11;
    let check = if check == 10 {
        "X".to_string()
    } else {
        check.to_string()
    };
    format!("{body}{check}")
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn ndl_records(xml: &str) -> Vec<ndl::Record> {
        ndl::parse_feed(xml).unwrap()
    }

    fn openbd_record(json: &str) -> openbd::Record {
        let answer: Value = serde_json::from_str(json).unwrap();
        openbd::parse_record(&answer[0]).unwrap()
    }

    #[test]
    fn volumes_come_off_the_query() {
        for (query, title, volume) in [
            ("チェンソーマン 3", "チェンソーマン", "3"),
            ("チェンソーマン 第03巻", "チェンソーマン", "3"),
            ("チェンソーマン 3巻", "チェンソーマン", "3"),
            ("チェンソーマン（３）", "チェンソーマン", "3"),
            ("チェンソーマン (3)", "チェンソーマン", "3"),
            ("Berserk Vol. 3", "Berserk", "3"),
            ("One Piece #12", "One Piece", "12"),
            // A bare number after Latin text is as often part of the title.
            ("Mob Psycho 100", "Mob Psycho 100", ""),
            ("ゴルゴ13", "ゴルゴ13", ""),
            ("チェンソーマン", "チェンソーマン", ""),
        ] {
            assert_eq!(
                split_volume(query),
                (title.to_string(), volume.to_string()),
                "{query}"
            );
        }
    }

    #[test]
    fn volume_numbers() {
        for (raw, number) in [
            ("3", "3"),
            ("03", "3"),
            ("第3巻", "3"),
            ("VOL.3", "3"),
            ("巻1", "1"),
            ("Vol. 11", "11"),
            ("１２", "12"),
            ("10.5", "10.5"),
            ("上", ""),
            ("2025-2026", ""),
            ("", ""),
        ] {
            assert_eq!(volume_number(raw), number, "{raw}");
        }
    }

    #[test]
    fn names_read_as_printed() {
        assert_eq!(person_name("藤本, タツキ"), "藤本タツキ");
        assert_eq!(person_name("尾田, 栄一郎, 1975-"), "尾田栄一郎");
        assert_eq!(person_name("山田　玲子"), "山田玲子");
        assert_eq!(person_name("Fujimoto, Tatsuki"), "Tatsuki Fujimoto");
        assert_eq!(person_name("CLAMP"), "CLAMP");
    }

    #[test]
    fn isbns() {
        assert_eq!(normalize_isbn("978-4-08-882016-3"), "9784088820163");
        assert_eq!(normalize_isbn("978-4-08-882016-4"), "");
        assert_eq!(to_isbn13("4088820169"), "9784088820163");
        assert_eq!(to_isbn10("9784088820163"), "4088820169");
        assert_eq!(to_isbn10("9784434208423"), "443420842X");
        assert_eq!(to_isbn13("443420842X"), "9784434208423");
    }

    #[test]
    fn a_manga_volume_from_the_catalogue_alone() {
        let records = ndl_records(include_str!("../testdata/ndl-title-chainsaw-man-3.xml"));
        let thin = openbd_record(include_str!("../testdata/openbd-9784088820163.json"));
        let book = map_book("9784088820163", Some(&records[0]), Some(&thin));
        assert_eq!(book.title, "チェンソーマン 3");
        assert_eq!(
            book.series,
            [Series {
                series: "チェンソーマン".into(),
                sequence: "3".into()
            }]
        );
        assert_eq!(book.media_type, "comic");
        assert_eq!(book.authors, ["藤本タツキ"]);
        assert_eq!(book.publisher, "集英社");
        assert_eq!(book.published_year, "2019");
        assert_eq!(book.published_date, "2019-08");
        assert_eq!(book.pages, Some(191));
        assert_eq!(book.language_code, "ja");
        assert_eq!(book.isbn10, "4088820169");
        assert_eq!(book.genres, ["漫画"]);
        assert_eq!(book.cover, "");
        assert!(book.url.starts_with("https://ndlsearch.ndl.go.jp/books/"));
    }

    #[test]
    fn the_english_edition_keeps_its_volume_title_and_no_language_guess() {
        let records = ndl_records(include_str!("../testdata/ndl-title-chainsaw-man-3.xml"));
        let book = map_book(&records[1].isbn13(), Some(&records[1]), None);
        assert_eq!(
            (book.title.as_str(), book.subtitle.as_str()),
            ("Chainsaw man. 3", "Kill Denji")
        );
        assert_eq!(book.media_type, "comic");
        assert_eq!(book.authors, ["藤本タツキ"]);
        assert_eq!(book.language_code, "");
        assert!(book.url.starts_with("https://ndlsearch.ndl.go.jp/books/"));
    }

    #[test]
    fn a_publisher_supplied_record_adds_cover_description_and_ccode() {
        let records = ndl_records(include_str!("../testdata/ndl-isbn-9784434208423.xml"));
        let rich = openbd_record(include_str!("../testdata/openbd-9784434208423.json"));
        let book = map_book("9784434208423", Some(&records[0]), Some(&rich));
        assert_eq!(book.title, "異世界でカフェを開店しました。 1");
        assert_eq!(book.series[0].sequence, "1");
        assert_eq!(book.cover, "https://cover.openbd.jp/9784434208423.jpg");
        assert!(book.description.contains("異世界クッキングファンタジー"));
        assert_eq!(book.published_date, "2015-09-01");
        assert_eq!(book.publisher, "アルファポリス");
        assert_eq!(book.authors, ["甘沢林檎", "野口芽衣"]);
        // "1冊" in the catalogue is no page count; the publisher's is.
        assert_eq!(book.pages, Some(192));
        assert_eq!(book.genres, ["漫画", "コミックス・劇画"]);
        assert_eq!(book.media_type, "comic");
    }

    #[test]
    fn openbd_alone_is_used_as_given() {
        let rich = openbd_record(include_str!("../testdata/openbd-9784434208423.json"));
        let book = map_book("9784434208423", None, Some(&rich));
        assert_eq!(book.title, "異世界でカフェを開店しました。1");
        assert!(book.series.is_empty());
        assert_eq!(book.authors, ["野口芽衣", "甘沢林檎"]);
        assert_eq!(book.published_year, "2015");
        assert_eq!(book.media_type, "comic");
        assert_eq!(book.url, "https://www.hanmoto.com/bd/isbn/9784434208423");
    }

    #[test]
    fn books_about_manga_are_books() {
        let records = ndl_records(include_str!("../testdata/ndl-title-chainsaw-man.xml"));
        let essay = records
            .iter()
            .find(|r| r.ndc == "726.101")
            .expect("a book about manga in the fixture");
        assert!(!is_comic(Some(essay), ""));
        let novel = records
            .iter()
            .find(|r| r.ndc == "913.6")
            .expect("a novel in the fixture");
        assert!(!is_comic(Some(novel), ""));
    }

    #[test]
    fn a_volume_written_into_the_title() {
        let record = ndl::Record {
            title: "明け凪のメーテル : 瑞原明奈物語. 2".into(),
            ..Default::default()
        };
        assert_eq!(
            series_and_volume(&record),
            ("明け凪のメーテル : 瑞原明奈物語".into(), "2".into())
        );
        let record = ndl::Record {
            title: "チェンソーマン = Chain saw man".into(),
            volume: "１".into(),
            ..Default::default()
        };
        assert_eq!(
            series_and_volume(&record),
            ("チェンソーマン".into(), "1".into())
        );
    }

    #[test]
    fn ccodes() {
        assert_eq!(ccode_genre("0979"), "コミックス・劇画");
        assert_eq!(ccode_genre("0193"), "日本文学小説・物語");
        assert!(is_comic(None, "0979"));
        assert!(!is_comic(None, "0193"));
    }
}
