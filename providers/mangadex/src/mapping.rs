use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

use crate::mangadex::{parse_volume, Cover, Localized, Manga};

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
    #[serde(skip_serializing_if = "String::is_empty")]
    pub published_year: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cover: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub series: Vec<SeriesEntry>,

    #[serde(skip_serializing_if = "String::is_empty")]
    pub original_language_code: String,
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

/// What a record needs besides the manga itself.
pub struct Context<'a> {
    /// The asked-for volume, or empty for the series.
    pub volume: &'a str,
    /// The language to prefer for the title, description and cover: `en`, `de`.
    pub language: &'a str,
    pub site: &'a str,
    pub uploads: &'a str,
    /// MangaDex's Bayesian rating out of 10.
    pub rating: Option<f64>,
    /// The manga's covers, when they were fetched for `volume`.
    pub covers: &'a [Cover],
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

// MangaDex descriptions are Markdown; clients expect plain text. A rule (`___`, `---`) starts the
// credits and links that editors append below the synopsis.
static RULE: LazyLock<Regex> = LazyLock::new(|| regex(r"(?m)^[ \t]*(?:_{3,}|-{3,}|\*{3,})[ \t]*$"));
static MARKDOWN_LINK: LazyLock<Regex> = LazyLock::new(|| regex(r"\[([^\]]+)\]\([^)]*\)"));
static MARKDOWN_STRONG: LazyLock<Regex> = LazyLock::new(|| regex(r"\*\*(.+?)\*\*|__(.+?)__"));
static MARKDOWN_EM: LazyLock<Regex> = LazyLock::new(|| regex(r"\*(.+?)\*"));
static HARD_BREAK: LazyLock<Regex> = LazyLock::new(|| regex(r"[ \t]+\n"));
static BLANK_LINES: LazyLock<Regex> = LazyLock::new(|| regex(r"\n{3,}"));

/// Takes a volume number off a search query: the title is what MangaDex knows, the number is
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

pub fn map_manga(m: &Manga, ctx: &Context) -> BookMetadata {
    let a = &m.attributes;
    let series_title = tidy_title(&preferred_title(m, ctx.language));
    let volume = ctx.volume;
    // The series' start says when volume 1 came out, not a later one.
    let dated = volume.is_empty() || parse_volume(volume) == Some(1.0);

    let names = |kind: &str| -> Vec<String> {
        let names: Vec<String> = m
            .relationships
            .iter()
            .filter(|r| r.kind == kind)
            .filter_map(|r| r.attributes.as_ref()?.name.clone())
            .collect();
        unique(&names)
    };
    let mut authors = names("author");
    if authors.is_empty() {
        authors = names("artist");
    }

    let cover_file = volume_cover(
        ctx.covers,
        volume,
        ctx.language,
        a.original_language.as_deref(),
    )
    .or_else(|| {
        m.relationships
            .iter()
            .find(|r| r.kind == "cover_art")
            .and_then(|r| r.attributes.as_ref()?.file_name.clone())
    });

    let (genres, tags) = genres_and_tags(m);
    BookMetadata {
        // MangaDex holds comics only: manga, manhwa, manhua, webtoons and doujinshi.
        media_type: "comic",
        // A volume's id carries its number, so looking it up again answers the same book.
        provider_id: if volume.is_empty() {
            m.id.clone()
        } else {
            format!("{}v{volume}", m.id)
        },
        title: if volume.is_empty() {
            series_title.clone()
        } else {
            format!("{series_title}, Vol. {volume}")
        },
        series: vec![SeriesEntry {
            series: series_title,
            sequence: volume.to_string(),
        }],
        authors,
        published_year: a
            .year
            .filter(|year| dated && *year > 0)
            .map(|year| year.to_string())
            .unwrap_or_default(),
        description: in_language(&a.description, ctx.language)
            .or_else(|| in_language(&a.description, "en"))
            .map(|text| plain_text(&text))
            .unwrap_or_default(),
        cover: cover_file
            .map(|file| {
                format!(
                    "{}/covers/{}/{file}",
                    ctx.uploads.trim_end_matches('/'),
                    m.id
                )
            })
            .unwrap_or_default(),
        genres,
        tags,
        original_language_code: a.original_language.clone().unwrap_or_default(),
        // MangaDex rates out of 10; the spec rates out of 5.
        rating: ctx
            .rating
            .filter(|rating| *rating > 0.0)
            .map(|rating| (rating.min(10.0) / 2.0 * 100.0).round() / 100.0),
        url: format!("{}/title/{}", ctx.site.trim_end_matches('/'), m.id),
    }
}

/// The text in `language`, or in a regional form of it (`pt` finds `pt-br`). A romanization
/// (`ja-ro`) is not the language itself.
fn in_language(texts: &Localized, language: &str) -> Option<String> {
    let usable = |text: &&String| !text.trim().is_empty();
    texts.get(language).filter(usable).cloned().or_else(|| {
        let prefix = format!("{language}-");
        let mut regional: Vec<(&String, &String)> = texts
            .iter()
            .filter(|(code, text)| {
                code.starts_with(&prefix) && !code.ends_with("-ro") && usable(text)
            })
            .collect();
        regional.sort();
        regional.first().map(|(_, text)| (*text).clone())
    })
}

/// The title in the asked-for language, else the English one, else MangaDex's main title, which
/// is most often the romanized original ("Shingeki no Kyojin").
pub fn preferred_title(m: &Manga, language: &str) -> String {
    let a = &m.attributes;
    let find = |language: &str| {
        in_language(&a.title, language).or_else(|| {
            a.alt_titles
                .iter()
                .find_map(|title| in_language(title, language))
        })
    };
    find(language)
        .or_else(|| find("en"))
        .or_else(|| {
            let mut main: Vec<(&String, &String)> = a
                .title
                .iter()
                .filter(|(_, text)| !text.trim().is_empty())
                .collect();
            // A romanization before the native script, so a Latin-script library gets letters
            // it can sort.
            main.sort_by_key(|(code, _)| (!code.ends_with("-ro"), code.to_string()));
            main.first().map(|(_, text)| (*text).clone())
        })
        .unwrap_or_default()
}

/// The cover of `volume`, in the asked-for language's edition, else the original's, else any.
fn volume_cover(
    covers: &[Cover],
    volume: &str,
    language: &str,
    original: Option<&str>,
) -> Option<String> {
    let wanted = parse_volume(volume)?;
    let of_volume: Vec<&Cover> = covers
        .iter()
        .filter(|c| {
            c.attributes
                .volume
                .as_deref()
                .and_then(parse_volume)
                .is_some_and(|v| (v - wanted).abs() < 1e-9)
        })
        .filter(|c| c.attributes.file_name.is_some())
        .collect();
    let locale_is = |c: &&&Cover, language: &str| {
        c.attributes
            .locale
            .as_deref()
            .is_some_and(|locale| locale == language || locale.starts_with(&format!("{language}-")))
    };
    of_volume
        .iter()
        .find(|c| locale_is(c, language))
        .or_else(|| original.and_then(|o| of_volume.iter().find(|c| locale_is(c, o))))
        .or_else(|| of_volume.first())
        .and_then(|c| c.attributes.file_name.clone())
}

/// Genre and theme tags, the demographic ("Seinen") and `Adult` for erotica and pornographic
/// works are genres; format and content tags ("Long Strip", "Gore") are tags.
fn genres_and_tags(m: &Manga) -> (Vec<String>, Vec<String>) {
    let a = &m.attributes;
    let mut genres = Vec::new();
    let mut tags = Vec::new();
    for tag in &a.tags {
        let Some(name) = in_language(&tag.attributes.name, "en") else {
            continue;
        };
        match tag.attributes.group.as_str() {
            "genre" | "theme" => genres.push(name),
            _ => tags.push(name),
        }
    }
    if let Some(demographic) = a.publication_demographic.as_deref() {
        genres.push(capitalize(demographic));
    }
    if a.content_rating
        .as_deref()
        .is_some_and(|rating| crate::ADULT_RATINGS.contains(&rating))
    {
        genres.push("Adult".to_string());
    }
    (unique(&genres), unique(&tags))
}

/// A fan work: MangaDex tags doujinshi with the `Doujinshi` format.
pub fn is_doujinshi(m: &Manga) -> bool {
    m.attributes.tags.iter().any(|tag| {
        tag.attributes.group == "format"
            && tag
                .attributes
                .name
                .get("en")
                .is_some_and(|name| name == "Doujinshi")
    })
}

fn capitalize(word: &str) -> String {
    let mut chars = word.trim().chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

const SMALL_WORDS: &[&str] = &[
    "a", "an", "and", "as", "at", "but", "by", "for", "in", "nor", "of", "on", "or", "the", "to",
    "vs", "x",
];

/// Catalogue capitals ("ONE PIECE", "SPY×FAMILY") read as the title a library shelves: "One
/// Piece", "Spy x Family". A title that already mixes case is left as it was written.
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
            capitalize(&lower)
        })
        .collect::<Vec<String>>()
        .join(" ")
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

fn all_titles(m: &Manga) -> Vec<&str> {
    let a = &m.attributes;
    a.title
        .values()
        .chain(a.alt_titles.iter().flat_map(|t| t.values()))
        .map(String::as_str)
        .collect()
}

/// One of the series' names is exactly what was asked for.
pub fn names_exactly(m: &Manga, query: &str) -> bool {
    let wanted = title_words(query);
    !wanted.is_empty()
        && all_titles(m)
            .iter()
            .any(|title| title_words(title) == wanted)
}

/// One of the series' names shares a whole word with the query. MangaDex's search also matches
/// inside words, so "Berserk" brings back "Berserker"; a record no name of which has any asked-for
/// word is not it.
pub fn shares_a_word(m: &Manga, query: &str) -> bool {
    let wanted = title_words(query);
    let significant: Vec<&String> = wanted.iter().filter(|w| w.chars().count() >= 3).collect();
    let wanted: Vec<&String> = if significant.is_empty() {
        wanted.iter().collect()
    } else {
        significant
    };
    all_titles(m).iter().any(|title| {
        let words = title_words(title);
        wanted.iter().any(|w| words.contains(w))
    })
}

/// True when every word of the asked-for author is in one of the series' creators' names, in any
/// order and with long vowels folded: MangaDex writes "Miura Kentarou" where a file says "Kentaro
/// Miura". A name that differs only in its separators matches too: "Chugong" is "Chu-Gong".
pub fn author_matches(m: &Manga, author: &str) -> bool {
    let wanted = name_words(author);
    if wanted.is_empty() {
        return true;
    }
    m.relationships
        .iter()
        .filter(|r| r.kind == "author" || r.kind == "artist")
        .filter_map(|r| r.attributes.as_ref()?.name.as_deref())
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
        .map(fold_long_vowels)
        .collect()
}

/// "Kentarou", "Kentaroo" and "Kentarō" are all "Kentaro".
fn fold_long_vowels(word: &str) -> String {
    let word = word
        .replace(['ō', 'ô'], "o")
        .replace(['ū', 'û'], "u")
        .replace(['ā', 'â'], "a");
    let mut out = String::with_capacity(word.len());
    let mut prev = '\0';
    for c in word.chars() {
        let long = (prev == 'o' && (c == 'u' || c == 'o')) || (prev == 'u' && c == 'u');
        if !long {
            out.push(c);
        }
        prev = c;
    }
    out
}

pub fn plain_text(markdown: &str) -> String {
    let text = markdown.replace("\r\n", "\n");
    let text = match RULE.find(&text) {
        Some(rule) if !text[..rule.start()].trim().is_empty() => text[..rule.start()].to_string(),
        _ => text,
    };
    let text = MARKDOWN_LINK.replace_all(&text, "$1");
    let text = MARKDOWN_STRONG.replace_all(&text, "$1$2");
    let text = MARKDOWN_EM.replace_all(&text, "$1");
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
mod tests {
    use super::*;

    fn load<T: serde::de::DeserializeOwned>(json: &str) -> T {
        serde_json::from_str(json).expect("fixture parses")
    }

    #[derive(serde::Deserialize)]
    struct Entity {
        data: Manga,
    }

    #[derive(serde::Deserialize)]
    struct List<T> {
        data: Vec<T>,
    }

    fn berserk() -> Manga {
        load::<Entity>(include_str!("../testdata/manga-berserk.json")).data
    }

    fn search() -> Vec<Manga> {
        load::<List<Manga>>(include_str!("../testdata/search-berserk.json")).data
    }

    fn covers() -> Vec<Cover> {
        load::<List<Cover>>(include_str!("../testdata/covers-berserk.json")).data
    }

    fn context<'a>(volume: &'a str, covers: &'a [Cover]) -> Context<'a> {
        Context {
            volume,
            language: "en",
            site: "https://mangadex.org",
            uploads: "https://uploads.mangadex.org",
            rating: Some(9.691579564850066),
            covers,
        }
    }

    const BERSERK: &str = "801513ba-a712-498c-8f57-cae55b38cc92";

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
    fn maps_a_series() {
        let book = map_manga(&berserk(), &context("", &[]));
        assert_eq!(
            (
                book.provider_id.as_str(),
                book.title.as_str(),
                book.media_type
            ),
            (BERSERK, "Berserk", "comic")
        );
        assert_eq!(book.authors, ["Miura Kentarou", "Mori Kouji"]);
        assert_eq!(book.published_year, "1989");
        assert_eq!(book.original_language_code, "ja");
        assert_eq!(book.rating, Some(4.85));
        assert_eq!(
            book.series,
            [SeriesEntry {
                series: "Berserk".into(),
                sequence: String::new()
            }]
        );
        assert_eq!(
            book.cover,
            format!("https://uploads.mangadex.org/covers/{BERSERK}/81e1c82d-6672-400c-8c58-4ff9bfb89031.jpg")
        );
        assert_eq!(book.url, format!("https://mangadex.org/title/{BERSERK}"));
        // Genres and themes, the demographic, and Adult for an erotica rating.
        for genre in ["Action", "Fantasy", "Monsters", "Seinen", "Adult"] {
            assert!(book.genres.iter().any(|g| g == genre), "{genre}");
        }
        for tag in ["Award Winning", "Gore"] {
            assert!(book.tags.iter().any(|t| t == tag), "{tag}");
            assert!(!book.genres.iter().any(|g| g == tag), "{tag}");
        }
        assert!(book
            .description
            .starts_with("From Dark Horse:\nHis name is Guts"));
        // The credits below the rule are not the synopsis.
        assert!(!book.description.contains("Tezuka"));
    }

    #[test]
    fn maps_a_volume_with_its_cover() {
        let covers = covers();
        let book = map_manga(&berserk(), &context("3", &covers));
        assert_eq!(
            (book.provider_id.as_str(), book.title.as_str()),
            (format!("{BERSERK}v3").as_str(), "Berserk, Vol. 3")
        );
        assert_eq!(book.series[0].sequence, "3");
        // Volume 3 has a Ukrainian and a Japanese cover; the original's wins over another
        // translation when there is no English one.
        assert_eq!(
            book.cover,
            format!("https://uploads.mangadex.org/covers/{BERSERK}/5ca0c30f-e5b7-405c-8014-39b9cdbfbe91.jpg")
        );
        // A later volume keeps no date: the series' start is volume 1's.
        assert_eq!(book.published_year, "");
        assert_eq!(
            map_manga(&berserk(), &context("1", &covers)).published_year,
            "1989"
        );
    }

    #[test]
    fn a_volume_without_its_own_cover_keeps_the_series_cover() {
        let book = map_manga(&berserk(), &context("900", &covers()));
        assert!(book
            .cover
            .ends_with("/81e1c82d-6672-400c-8c58-4ff9bfb89031.jpg"));
    }

    #[test]
    fn prefers_the_cover_in_the_asked_for_language() {
        let covers = covers();
        let mut ctx = context("1", &covers);
        ctx.language = "it";
        assert!(map_manga(&berserk(), &ctx)
            .cover
            .ends_with("/ee1198fa-7a6c-46b6-a310-9280ac91d25a.jpg"));
    }

    #[test]
    fn prefers_an_english_title_over_the_romanized_one() {
        // Berserk's main title is the romanized one; the English and Japanese are alternatives.
        assert_eq!(preferred_title(&berserk(), "en"), "Berserk");
        assert_eq!(preferred_title(&berserk(), "ja"), "ベルセルク");
        let romanized = Manga {
            attributes: crate::mangadex::MangaAttributes {
                title: [("ja-ro".to_string(), "Shingeki no Kyojin".to_string())].into(),
                alt_titles: vec![
                    [("ja".to_string(), "進撃の巨人".to_string())].into(),
                    [("en".to_string(), "Attack on Titan".to_string())].into(),
                    [("de".to_string(), "Angriff auf Titan".to_string())].into(),
                ],
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(preferred_title(&romanized, "en"), "Attack on Titan");
        assert_eq!(preferred_title(&romanized, "de"), "Angriff auf Titan");
        assert_eq!(preferred_title(&romanized, "fr"), "Attack on Titan");
        let untranslated = Manga {
            attributes: crate::mangadex::MangaAttributes {
                title: [("ja-ro".to_string(), "Shingeki no Kyojin".to_string())].into(),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(preferred_title(&untranslated, "en"), "Shingeki no Kyojin");
    }

    #[test]
    fn marks_pornographic_works_adult() {
        let found = search();
        let doujinshi = found
            .iter()
            .find(|m| m.attributes.content_rating.as_deref() == Some("pornographic"))
            .expect("the fixture has one");
        let book = map_manga(doujinshi, &context("", &[]));
        assert!(book.genres.iter().any(|g| g == "Adult"));
        assert!(book.tags.iter().any(|t| t == "Doujinshi"));
        let safe = found
            .iter()
            .find(|m| m.attributes.content_rating.as_deref() == Some("suggestive"))
            .expect("the fixture has one");
        assert!(!map_manga(safe, &context("", &[]))
            .genres
            .iter()
            .any(|g| g == "Adult"));
    }

    #[test]
    fn reads_an_empty_localized_text_sent_as_a_list() {
        let manga: Manga = load(
            r#"{"id":"x","attributes":{"title":{"en":"X"},"altTitles":[],"description":[],"tags":[]},"relationships":[]}"#,
        );
        assert!(manga.attributes.description.is_empty());
        assert_eq!(map_manga(&manga, &context("", &[])).description, "");
    }

    #[test]
    fn tidies_catalogue_capitals() {
        for (raw, tidy) in [
            ("ONE PIECE", "One Piece"),
            ("SPY×FAMILY", "Spy x Family"),
            ("ATTACK ON TITAN", "Attack on Titan"),
            (
                "Frieren: Beyond Journey’s End",
                "Frieren: Beyond Journey’s End",
            ),
            ("GTO", "GTO"),
        ] {
            assert_eq!(tidy_title(raw), tidy, "{raw}");
        }
    }

    #[test]
    fn keeps_only_series_that_share_a_word() {
        let found = search();
        let kept: Vec<&str> = found
            .iter()
            .filter(|m| shares_a_word(m, "Berserk"))
            .map(|m| m.id.as_str())
            .collect();
        assert!(kept.contains(&BERSERK));
        // "…I'm Actually a Berserker!" shares no whole word with "Berserk".
        assert!(!kept.contains(&"b00acc54-2bf1-440e-8f33-da87227d82d6"));
        assert!(names_exactly(&berserk(), "berserk"));
    }

    #[test]
    fn matches_authors_in_any_order_and_spelling() {
        let m = berserk();
        assert!(author_matches(&m, "Kentaro Miura"));
        assert!(author_matches(&m, "Miura Kentarō"));
        assert!(author_matches(&m, "miura"));
        assert!(!author_matches(&m, "Eiichiro Oda"));
    }

    #[test]
    fn turns_markdown_into_plain_text() {
        let got = plain_text("**THE HUNTER!**\r\n\n\n\nFrom [Tapas](https://tapas.io):  \nThe *prototype* chapter, __really__.\n___\n**Links:**\n- [Raw](https://example.com)");
        assert_eq!(
            got,
            "THE HUNTER!\n\nFrom Tapas:\nThe prototype chapter, really."
        );
        // A description that is nothing but a rule and links keeps its text.
        assert_eq!(plain_text("---\n[Raw](https://x)"), "---\nRaw");
    }

    #[test]
    fn folds_long_vowels() {
        assert_eq!(fold_long_vowels("kentarou"), "kentaro");
        assert_eq!(fold_long_vowels("yuuki"), "yuki");
        assert_eq!(fold_long_vowels("koouji"), "koji");
    }
}
