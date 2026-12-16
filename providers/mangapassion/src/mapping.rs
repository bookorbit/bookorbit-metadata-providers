use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

use crate::mangapassion::{Credit, Edition, Source, Tag, Volume, ADULT_TAG_IDS};

/// Where every link in an answer points.
pub const SITE: &str = "https://www.manga-passion.de";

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
    pub publisher: String,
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
    pub series: Vec<SeriesEntry>,
    pub language_code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,

    #[serde(skip_serializing_if = "String::is_empty")]
    pub published_date: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub original_title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub original_language_code: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct SeriesEntry {
    pub series: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sequence: String,
}

/// The genre a user filters adult works by, added to every work Manga-Passion tags as erotic.
pub const ADULT_GENRE: &str = "Adult";

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

// "Berserk Vol. 3", "Berserk v03", "Berserk Band 3", "Berserk Bd. 3", "One Piece #3".
static VOLUME: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)(?:(?-u:\b)(?:vol(?:ume)?|band|bd|v)\.?\s*|#\s*)0*([0-9]{1,4}(?:\.[0-9]+)?)(?-u:\b)",
    )
});
// "Berserk 3", "Berserk - 03", "Berserk_03": a bare number at the end, which may be the volume
// or part of the title ("Mob Psycho 100"); the search decides.
static TRAILING_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"^(.*?[^\s_\-\x{2013}\x{2014},.:#])[\s_\-\x{2013}\x{2014},.:#]+0*([0-9]{1,4})$")
});
static EMPTY_BRACKETS: LazyLock<Regex> = LazyLock::new(|| regex(r"\(\s*\)|\[\s*\]"));
static TRAILING_JUNK: LazyLock<Regex> =
    LazyLock::new(|| regex(r"[\s,.:;_\-\x{2013}\x{2014}(\[]+$"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| regex(r"\s+"));
static BLANK_LINES: LazyLock<Regex> = LazyLock::new(|| regex(r"\n{3,}"));

/// Takes a marked volume number off a search query: "Berserk Band 3" is volume 3 of "Berserk".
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

/// A bare number at the end of a query and the title before it: "Berserk 03" is ("Berserk", "3").
pub fn trailing_number(query: &str) -> Option<(String, String)> {
    let captures = TRAILING_NUMBER.captures(query.trim())?;
    let number = captures[2].trim_start_matches('0');
    if number.is_empty() {
        return None;
    }
    Some((captures[1].trim().to_string(), number.to_string()))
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

fn sources(e: &Edition) -> &[Source] {
    e.sources.as_deref().unwrap_or_default()
}

/// The edition's German title and its work's romaji and native titles.
fn all_titles(e: &Edition) -> Vec<&str> {
    let mut titles: Vec<&str> = e.title.as_deref().into_iter().collect();
    for s in sources(e) {
        titles.extend(s.romaji.as_deref());
        titles.extend(s.title.as_deref());
    }
    titles
}

/// One of the edition's names is exactly what was asked for.
pub fn names_exactly(e: &Edition, query: &str) -> bool {
    let wanted = title_words(query);
    !wanted.is_empty()
        && all_titles(e)
            .iter()
            .any(|title| title_words(title) == wanted)
}

/// The share of the query's words in the best of the edition's names, in thousandths, and how
/// many words that name has beyond them.
fn coverage(e: &Edition, query: &str) -> (u32, usize) {
    let wanted = title_words(query);
    if wanted.is_empty() {
        return (0, 0);
    }
    all_titles(e)
        .iter()
        .map(|title| {
            let words = title_words(title);
            let have: HashSet<&String> = words.iter().collect();
            let found = wanted.iter().filter(|w| have.contains(w)).count();
            let wanted_set: HashSet<&String> = wanted.iter().collect();
            let extra = words.iter().filter(|w| !wanted_set.contains(w)).count();
            ((found * 1000 / wanted.len()) as u32, extra)
        })
        .max_by_key(|(share, extra)| (*share, Reverse(*extra)))
        .unwrap_or((0, 0))
}

/// An eBook or simulpub edition, which a library of print scans is not.
fn is_digital(e: &Edition) -> bool {
    matches!(e.format, Some(5 | 6)) || (e.digital == Some(true) && e.print != Some(true))
}

/// True when every word of the asked-for author is in one of the work's credits, in any order.
pub fn author_matches(e: &Edition, author: &str) -> bool {
    let wanted = name_words(author);
    if wanted.is_empty() {
        return true;
    }
    sources(e)
        .iter()
        .flat_map(|s| s.contributors.as_deref().unwrap_or_default())
        .filter_map(|c| c.contributor.as_ref()?.name.as_deref())
        .any(|name| {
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

/// The editions worth offering for `title`, best first. Manga-Passion's search matches any one
/// word, so an edition with fewer than half the asked-for words in its names is left out. Then:
/// the asked-for author's, one named exactly as asked, one that reaches the asked-for volume,
/// more of the words, print before eBook, fewest extra words ("Berserk" before "Berserk Max"),
/// and Manga-Passion's order.
pub fn rank_editions<'a>(
    editions: &'a [Edition],
    title: &str,
    author: &str,
    volume: Option<f64>,
) -> Vec<&'a Edition> {
    let mut ranked: Vec<(usize, &Edition, u32, usize)> = editions
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            let (share, extra) = coverage(e, title);
            (share >= 500).then_some((i, e, share, extra))
        })
        .collect();
    ranked.sort_by_key(|(i, e, share, extra)| {
        let short = volume.is_some_and(|wanted| {
            e.num_volumes
                .is_some_and(|n| n > 0 && (n as f64) < wanted.floor())
        });
        (
            !author_matches(e, author),
            !names_exactly(e, title),
            short,
            Reverse(*share),
            is_digital(e),
            *extra,
            *i,
        )
    });
    ranked.into_iter().map(|(_, e, _, _)| e).collect()
}

/// The page of an edition's volume list, sorted by number, that should hold `number`.
pub fn volume_page(number: f64) -> usize {
    (number.floor().max(1.0) as usize - 1) / crate::mangapassion::VOLUMES_PER_PAGE + 1
}

/// The volume numbered `number`: the plain book before a variant cover or special edition, a
/// single volume before a box holding it. Slipcases, which hold no book, never count.
pub fn pick_volume(volumes: &[Volume], number: f64) -> Option<&Volume> {
    volumes
        .iter()
        .filter(|v| v.number == Some(number) && v.special_type != Some(1))
        .min_by_key(|v| {
            (
                v.special_type.is_some(),
                v.last_number.is_some_and(|last| last != number),
                v.kind == Some(3),
            )
        })
}

fn number_text(number: f64) -> String {
    if number.fract() == 0.0 {
        format!("{}", number as i64)
    } else {
        format!("{number}")
    }
}

fn clean(text: Option<&str>) -> String {
    let text = text.unwrap_or_default().replace("\r\n", "\n");
    BLANK_LINES.replace_all(text.trim(), "\n\n").into_owned()
}

/// The work's creators: story first, then art, each once. Hidden credits are left out.
fn creators(sources: &[Source], volume_credits: &[Credit]) -> Vec<String> {
    let mut names = Vec::new();
    for role in [0, 1] {
        for s in sources {
            for c in s.contributors.as_deref().unwrap_or_default() {
                if c.role == Some(role) {
                    names.extend(visible_name(c));
                }
            }
        }
    }
    // A volume's own author or artist, as light novels credit their illustrator; never its
    // translator or editor.
    for role in [4, 3] {
        for c in volume_credits {
            if c.role == Some(role) {
                names.extend(visible_name(c));
            }
        }
    }
    unique(&names)
}

fn visible_name(c: &Credit) -> Option<String> {
    let person = c.contributor.as_ref()?;
    if person.visible == Some(false) {
        return None;
    }
    person
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
}

fn tags(sources: &[Source]) -> impl Iterator<Item = &Tag> {
    sources
        .iter()
        .flat_map(|s| s.tags.as_deref().unwrap_or_default())
}

/// Demographic and genre tags, with `Adult` added to an erotic work.
fn genres(sources: &[Source], adult: bool) -> Vec<String> {
    let mut names: Vec<String> = tags(sources)
        .filter(|t| matches!(t.kind, Some(0 | 1)))
        .filter_map(|t| t.name.clone())
        .collect();
    if adult {
        names.push(ADULT_GENRE.to_string());
    }
    unique(&names)
}

/// Manga-Passion tags the work `Adult`, `Smut` or `Hentai`, or rates it 18 or older.
pub fn is_adult(edition: &Edition) -> bool {
    tags(sources(edition)).any(|t| t.id.is_some_and(|id| ADULT_TAG_IDS.contains(&id)))
        || rated_adult(edition.age_rating.as_ref())
}

fn rated_adult(rating: Option<&serde_json::Value>) -> bool {
    let age = match rating {
        Some(serde_json::Value::Number(n)) => n.as_f64(),
        Some(serde_json::Value::String(s)) => s
            .chars()
            .filter(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .ok(),
        _ => None,
    };
    age.is_some_and(|age| age >= 18.0)
}

/// `comic` unless every work the edition holds is a light novel.
fn media_type(sources: &[Source]) -> &'static str {
    if !sources.is_empty() && sources.iter().all(|s| s.kind == Some(1)) {
        "book"
    } else {
        "comic"
    }
}

fn language(edition: &Edition) -> &'static str {
    match edition.language {
        Some(1) => "en",
        Some(2) => "ja",
        // Manga-Passion lists German editions; volume answers leave the language out.
        _ => "de",
    }
}

fn original_language(sources: &[Source]) -> String {
    let country = sources
        .first()
        .and_then(|s| s.country.as_deref())
        .unwrap_or_default();
    match country {
        "JP" => "ja",
        "KR" => "ko",
        "CN" | "TW" | "HK" => "zh",
        "DE" | "AT" | "CH" => "de",
        "FR" => "fr",
        "US" | "GB" => "en",
        "ES" => "es",
        _ => "",
    }
    .to_string()
}

/// The work's title in its own script, else its romaji.
fn original_title(sources: &[Source]) -> String {
    sources
        .first()
        .and_then(|s| {
            s.title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .or_else(|| s.romaji.clone())
        })
        .map(|t| t.trim().to_string())
        .unwrap_or_default()
}

fn publisher(edition: &Edition) -> String {
    edition
        .publishers
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find_map(|p| p.name.as_deref().map(str::trim).filter(|n| !n.is_empty()))
        .unwrap_or_default()
        .to_string()
}

fn edition_title(edition: &Edition) -> String {
    SPACES
        .replace_all(edition.title.as_deref().unwrap_or_default(), " ")
        .trim()
        .to_string()
}

fn https(url: Option<&str>) -> String {
    url.map(str::trim)
        .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
        .unwrap_or_default()
        .to_string()
}

/// An edition as one record: what a search for a title without a volume answers.
pub fn map_edition(e: &Edition, adult: bool) -> BookMetadata {
    let title = edition_title(e);
    let sources = sources(e);
    BookMetadata {
        media_type: media_type(sources),
        provider_id: format!("e{}", e.id),
        title: title.clone(),
        subtitle: String::new(),
        authors: creators(sources, &[]),
        publisher: publisher(e),
        published_year: String::new(),
        description: clean(e.description.as_deref()),
        cover: https(e.cover.as_deref()),
        isbn13: String::new(),
        isbn10: String::new(),
        genres: genres(sources, adult || is_adult(e)),
        series: vec![SeriesEntry {
            series: title,
            sequence: String::new(),
        }],
        language_code: language(e),
        pages: None,
        published_date: String::new(),
        original_title: original_title(sources),
        original_language_code: original_language(sources),
        url: format!("{SITE}/editions/{}", e.id),
    }
}

/// One volume, from `/volumes/{id}`.
pub fn map_volume(v: &Volume) -> BookMetadata {
    let empty = Edition::default();
    let e = v.edition.as_ref().unwrap_or(&empty);
    let sources = sources(e);
    let series = edition_title(e);
    let number = v
        .number_display
        .clone()
        .filter(|n| !n.trim().is_empty())
        .or_else(|| v.number.map(number_text))
        .unwrap_or_default();
    let own_title = v
        .title
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let (title, subtitle) = match (number.is_empty(), own_title.is_empty()) {
        (false, _) => (format!("{series} {number}"), own_title),
        (true, false) if series.is_empty() => (own_title, String::new()),
        (true, false) => (format!("{series} – {own_title}"), String::new()),
        (true, true) => (series.clone(), String::new()),
    };
    let (isbn13, isbn10) = isbns(v);
    let (published_year, published_date) = published(v);
    BookMetadata {
        media_type: media_type(sources),
        provider_id: v.id.to_string(),
        title,
        subtitle,
        authors: creators(sources, v.contributors.as_deref().unwrap_or_default()),
        publisher: publisher(e),
        published_year,
        description: clean(v.description.as_deref().or(e.description.as_deref())),
        cover: https(v.cover.as_deref()),
        isbn13,
        isbn10,
        genres: genres(sources, is_adult(e) || rated_adult(v.age_rating.as_ref())),
        series: vec![SeriesEntry {
            series,
            sequence: v.number.map(number_text).unwrap_or_default(),
        }],
        language_code: language(e),
        pages: v
            .pages
            .filter(|p| *p > 0)
            .and_then(|p| u32::try_from(p).ok()),
        published_date,
        original_title: original_title(sources),
        original_language_code: original_language(sources),
        url: if e.id > 0 {
            format!("{SITE}/editions/{}/{}", e.id, v.id)
        } else {
            format!("{SITE}/volumes/{}", v.id)
        },
    }
}

/// Manga-Passion writes ISBNs with or without hyphens; a record carries the digits.
fn isbns(v: &Volume) -> (String, String) {
    let digits = |raw: Option<&str>| -> String {
        raw.unwrap_or_default()
            .chars()
            .filter(|c| c.is_ascii_digit() || *c == 'X' || *c == 'x')
            .map(|c| c.to_ascii_uppercase())
            .collect()
    };
    let mut isbn13 = digits(v.isbn13.as_deref());
    let mut isbn10 = digits(v.isbn10.as_deref());
    if isbn13.len() == 10 && isbn10.is_empty() {
        std::mem::swap(&mut isbn13, &mut isbn10);
    }
    if isbn13.len() != 13 || !isbn13.bytes().all(|b| b.is_ascii_digit()) {
        isbn13.clear();
    }
    if isbn10.len() != 10 {
        isbn10.clear();
    }
    (isbn13, isbn10)
}

/// The release year, and the whole date when Manga-Passion knows the day. A volume announced
/// without a date carries the placeholder 2999-12-31, which is not a date.
fn published(v: &Volume) -> (String, String) {
    let Some(year) = v.year.filter(|y| (1900..2900).contains(y)) else {
        return (String::new(), String::new());
    };
    let date = match (v.month, v.day) {
        (Some(month @ 1..=12), Some(day @ 1..=31)) => format!("{year:04}-{month:02}-{day:02}"),
        _ => String::new(),
    };
    (year.to_string(), date)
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
mod tests {
    use super::*;

    fn editions(json: &str) -> Vec<Edition> {
        serde_json::from_str(json).expect("fixture parses")
    }

    fn volume(json: &str) -> Volume {
        serde_json::from_str(json).expect("fixture parses")
    }

    const SEARCH_BERSERK: &str = include_str!("../testdata/search-berserk.json");
    const VOLUMES_776: &str = include_str!("../testdata/edition-776-volumes.json");

    #[test]
    fn splits_a_marked_volume_off_the_query() {
        let cases = [
            ("Berserk Vol. 3", "Berserk", "3"),
            ("Berserk, Band 03", "Berserk", "3"),
            ("Berserk Bd. 12", "Berserk", "12"),
            ("One Piece #5", "One Piece", "5"),
            ("Berserk (Vol 2)", "Berserk", "2"),
            ("Mob Psycho 100", "Mob Psycho 100", ""),
            ("Band 3", "Band 3", ""),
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
    fn reads_a_bare_trailing_number() {
        let pair = |a: &str, b: &str| Some((a.to_string(), b.to_string()));
        assert_eq!(trailing_number("Berserk 3"), pair("Berserk", "3"));
        assert_eq!(trailing_number("Berserk - 03"), pair("Berserk", "3"));
        assert_eq!(trailing_number("Berserk_041"), pair("Berserk", "41"));
        assert_eq!(trailing_number("Kaiju No.8"), pair("Kaiju No", "8"));
        assert_eq!(trailing_number("Berserk"), None);
        assert_eq!(trailing_number("100"), None);
        assert_eq!(trailing_number("Berserk 0"), None);
    }

    #[test]
    fn ranks_the_main_edition_first() {
        let found = editions(SEARCH_BERSERK);
        let ids = |volume| -> Vec<u64> {
            rank_editions(&found, "Berserk", "", volume)
                .iter()
                .map(|e| e.id)
                .collect()
        };
        // Manga-Passion puts the artbook first; the series named exactly as asked comes first.
        assert_eq!(found[0].id, 5901);
        assert_eq!(ids(None)[..2], [776, 779]);
        // The 8-volume Master Edition has no volume 15, so it goes after the editions that do.
        assert_eq!(ids(Some(15.0))[..3], [776, 779, 268]);
        assert_eq!(ids(None)[2], 5211);
    }

    #[test]
    fn drops_editions_that_share_too_few_words() {
        let found = editions(SEARCH_BERSERK);
        assert!(rank_editions(&found, "Berserk Max", "", None)
            .iter()
            .all(|e| e.title.as_deref().unwrap().contains("Berserk")));
        assert_eq!(rank_editions(&found, "Berserk Max", "", None)[0].id, 779);
        assert!(rank_editions(&found, "Vinland Saga", "", None).is_empty());
    }

    #[test]
    fn ranks_the_asked_for_author_first() {
        let found = editions(SEARCH_BERSERK);
        let first = rank_editions(&found, "Berserk", "Kentaro Miura", None)[0].id;
        assert_eq!(first, 776);
        assert!(author_matches(&found[1], "miura kentaro"));
        assert!(!author_matches(&found[1], "Eiichiro Oda"));
    }

    #[test]
    fn picks_the_plain_volume_before_its_variants() {
        let volumes: Vec<Volume> = serde_json::from_str(VOLUMES_776).unwrap();
        assert_eq!(pick_volume(&volumes, 3.0).map(|v| v.id), Some(4719));
        // Volume 41 also has variant covers A and B, which are special editions.
        assert_eq!(pick_volume(&volumes, 41.0).map(|v| v.id), Some(4768));
        assert_eq!(pick_volume(&volumes, 43.0).map(|v| v.id), Some(29086));
        assert!(pick_volume(&volumes, 99.0).is_none());
        assert_eq!(
            (volume_page(3.0), volume_page(100.0), volume_page(101.0)),
            (1, 1, 2)
        );
    }

    #[test]
    fn maps_a_manga_volume() {
        let book = map_volume(&volume(include_str!("../testdata/volume-4719.json")));
        assert_eq!(
            (
                book.provider_id.as_str(),
                book.title.as_str(),
                book.media_type
            ),
            ("4719", "Berserk 3", "comic")
        );
        assert_eq!(book.isbn13, "9783899213249");
        assert_eq!(book.authors, ["Kentaro Miura", "Studio Gaga"]);
        assert_eq!(book.publisher, "Panini Manga");
        assert_eq!(
            book.series,
            [SeriesEntry {
                series: "Berserk".into(),
                sequence: "3".into()
            }]
        );
        // August 2001, day unknown: a year but no whole date.
        assert_eq!(
            (book.published_year.as_str(), book.published_date.as_str()),
            ("2001", "")
        );
        assert_eq!(
            (book.language_code, book.original_language_code.as_str()),
            ("de", "ja")
        );
        // As Manga-Passion writes it, with a combining voiced mark.
        assert_eq!(book.original_title, "\u{30d8}\u{3099}ルセルク");
        assert!(book.genres.contains(&"Seinen".to_string()));
        assert!(!book.genres.contains(&ADULT_GENRE.to_string()));
        assert!(book.description.starts_with("In der Serie Berserk"));
        assert!(book.cover.starts_with("https://media.manga-passion.de/"));
        assert_eq!(book.url, "https://www.manga-passion.de/editions/776/4719");
    }

    #[test]
    fn maps_a_light_novel_volume() {
        let book = map_volume(&volume(include_str!("../testdata/volume-22446.json")));
        assert_eq!(book.media_type, "book");
        assert_eq!(book.title, "Die Tagebücher der Apothekerin – Light Novel 2");
        // Written with hyphens upstream.
        assert_eq!(book.isbn13, "9783757305482");
        assert_eq!(book.pages, Some(350));
        assert_eq!(
            (book.published_year.as_str(), book.published_date.as_str()),
            ("2026", "2026-09-25")
        );
        // The translator is not an author.
        assert_eq!(book.authors, ["Natsu Hyuuga", "Touco Shino"]);
        assert_eq!(book.publisher, "Manga Cult");
    }

    #[test]
    fn maps_an_edition() {
        let edition: Edition =
            serde_json::from_str(include_str!("../testdata/edition-776.json")).unwrap();
        let book = map_edition(&edition, false);
        assert_eq!(
            (book.provider_id.as_str(), book.title.as_str()),
            ("e776", "Berserk")
        );
        assert_eq!(book.url, "https://www.manga-passion.de/editions/776");
        assert!(book.description.contains("Guts"));
        assert!(book.genres.contains(&"Fantasy".to_string()));
        assert!(book.isbn13.is_empty() && book.series[0].sequence.is_empty());
    }

    #[test]
    fn marks_adult_works() {
        let found = editions(include_str!(
            "../testdata/search-killing-stalking-adult.json"
        ));
        // Search answers carry no tags; an edition the adult search found is marked anyway.
        let book = map_edition(&found[0], true);
        assert_eq!(book.genres, [ADULT_GENRE]);
        let tagged = Edition {
            sources: Some(vec![Source {
                tags: Some(vec![Tag {
                    id: Some(327),
                    name: Some("Hentai".into()),
                    kind: Some(1),
                }]),
                ..Source::default()
            }]),
            ..Edition::default()
        };
        assert!(is_adult(&tagged));
        assert_eq!(map_edition(&tagged, false).genres, ["Hentai", ADULT_GENRE]);
        let rated = Edition {
            age_rating: Some(serde_json::json!(18)),
            ..Edition::default()
        };
        assert!(is_adult(&rated));
        assert!(!is_adult(&Edition::default()));
    }

    #[test]
    fn leaves_out_placeholder_dates() {
        let announced = Volume {
            year: Some(2999),
            month: Some(12),
            day: Some(31),
            ..Volume::default()
        };
        assert_eq!(published(&announced), (String::new(), String::new()));
    }
}
