use serde::{Deserialize, Serialize};

use crate::nhentai::{Cdn, Gallery, SearchHit, Tag};

pub const SITE: &str = "https://nhentai.net";

/// The spec's schema. Fields after the blank line are proposed extensions that a client which
/// does not know them ignores.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookMetadata {
    pub media_type: String,
    pub provider_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub publisher: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub published_year: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cover: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language_code: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pages: i64,

    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub original_title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

/// What a record is built from, whether it came from a search answer or a gallery lookup.
struct Source<'a> {
    id: u64,
    english: &'a str,
    japanese: &'a str,
    pretty: &'a str,
    tags: Vec<&'a Tag>,
    pages: i64,
    upload_date: i64,
    cover: String,
}

/// A gallery looked up by id. The cover is the first page at full size, which is what nhentai
/// shows as the cover, falling back to its small cover image.
pub fn map_gallery(g: &Gallery, cdn: Option<&Cdn>) -> BookMetadata {
    let cover = cdn
        .map(|cdn| {
            let first_page = g
                .pages
                .first()
                .map(|page| cdn.image(&g.media_id, &page.path))
                .unwrap_or_default();
            if first_page.is_empty() {
                g.cover
                    .as_ref()
                    .map(|cover| cdn.thumb(&g.media_id, &cover.path))
                    .unwrap_or_default()
            } else {
                first_page
            }
        })
        .unwrap_or_default();
    map(Source {
        id: g.id,
        english: g.title.english.as_deref().unwrap_or_default(),
        japanese: g.title.japanese.as_deref().unwrap_or_default(),
        pretty: g.title.pretty.as_deref().unwrap_or_default(),
        tags: g.tags.iter().collect(),
        pages: g.num_pages,
        upload_date: g.upload_date,
        cover,
    })
}

/// A gallery from a search answer. Its tags are looked up by id; the answer has no upload date,
/// and its only image is the thumbnail.
pub fn map_hit(
    hit: &SearchHit,
    tags: &std::collections::HashMap<u64, Tag>,
    cdn: Option<&Cdn>,
) -> BookMetadata {
    map(Source {
        id: hit.id,
        english: hit.english_title.as_deref().unwrap_or_default(),
        japanese: hit.japanese_title.as_deref().unwrap_or_default(),
        pretty: "",
        tags: hit.tag_ids.iter().filter_map(|id| tags.get(id)).collect(),
        pages: hit.num_pages,
        upload_date: 0,
        cover: cdn
            .map(|cdn| cdn.thumb(&hit.media_id, &hit.thumbnail))
            .unwrap_or_default(),
    })
}

fn map(mut s: Source) -> BookMetadata {
    let (title, original_title) = titles(s.english, s.japanese, s.pretty);
    // The most used tags first. A gallery and a search answer list them in different orders, so
    // this also keeps a record the same whichever way it was found.
    s.tags
        .sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    let names = |kind: &str| -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for tag in s.tags.iter().filter(|tag| tag.kind == kind) {
            let name = display_name(&tag.name);
            if !name.is_empty() && !out.contains(&name) {
                out.push(name);
            }
        }
        out
    };

    let categories = names("category");
    let mut genres = categories.clone();
    // Everything on nhentai is for adults; a Non-H gallery is not hentai, though.
    if !categories.iter().any(|c| c == "Non-H") {
        genres.push("Hentai".into());
    }
    genres.push("Adult".into());
    for tag in names("tag") {
        if !genres.contains(&tag) {
            genres.push(tag);
        }
    }

    let mut tags: Vec<String> = names("parody")
        .into_iter()
        .filter(|parody| parody != "Original")
        .collect();
    for character in names("character") {
        if !tags.contains(&character) {
            tags.push(character);
        }
    }

    let authors = names("artist");
    let mut b = BookMetadata {
        media_type: "comic".into(),
        provider_id: s.id.to_string(),
        url: format!("{SITE}/g/{}/", s.id),
        title,
        original_title,
        author: authors.join(", "),
        authors,
        publisher: names("group").join(", "),
        cover: s.cover,
        genres,
        tags,
        language_code: language(&s.tags),
        pages: s.pages.max(0),
        ..BookMetadata::default()
    };
    if s.upload_date > 0 {
        b.published_year = year_of(s.upload_date).to_string();
    }
    b
}

/// nhentai's English title is the romanised title and a translation, "Kenki-tachi no Kyouen |
/// Banquet of Swordswomen". The translation is the title; the Japanese title, else the romanised
/// one, is the original.
fn titles(english: &str, japanese: &str, pretty: &str) -> (String, String) {
    let base = if pretty.trim().is_empty() {
        clean_title(english)
    } else {
        pretty.trim().to_string()
    };
    let parts: Vec<&str> = base
        .split(" | ")
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    let first = parts.first().copied().unwrap_or_default().to_string();
    let title = parts.last().copied().unwrap_or_default().to_string();
    let japanese = clean_title(japanese);
    let original = if !japanese.is_empty() {
        japanese
    } else {
        first
    };
    if title.is_empty() {
        let fallback = if original.is_empty() {
            english.trim().to_string()
        } else {
            original
        };
        return (fallback, String::new());
    }
    if original == title {
        (title, String::new())
    } else {
        (title, original)
    }
}

/// Takes off nhentai's naming convention: the event and circle in front, "(C95) [Circle
/// (Artist)]", and the parody, language, translator and edition notes behind, "(Parody)
/// [English] [Translator] [Digital]".
pub fn clean_title(raw: &str) -> String {
    let mut s = raw.trim();
    loop {
        let Some(rest) = strip_group_front(s) else {
            break;
        };
        if rest.is_empty() {
            break;
        }
        s = rest;
    }
    loop {
        let Some(rest) = strip_group_back(s) else {
            break;
        };
        if rest.is_empty() {
            break;
        }
        s = rest;
    }
    s.to_string()
}

const OPENERS: [char; 5] = ['(', '[', '{', '（', '【'];
const CLOSERS: [char; 5] = [')', ']', '}', '）', '】'];

fn strip_group_front(s: &str) -> Option<&str> {
    let open = s.chars().next()?;
    let kind = OPENERS.iter().position(|c| *c == open)?;
    let mut depth = 0;
    for (index, c) in s.char_indices() {
        if c == OPENERS[kind] {
            depth += 1;
        } else if c == CLOSERS[kind] {
            depth -= 1;
            if depth == 0 {
                return Some(s[index + c.len_utf8()..].trim());
            }
        }
    }
    None
}

fn strip_group_back(s: &str) -> Option<&str> {
    let close = s.chars().next_back()?;
    let kind = CLOSERS.iter().position(|c| *c == close)?;
    let mut depth = 0;
    for (index, c) in s.char_indices().rev() {
        if c == CLOSERS[kind] {
            depth += 1;
        } else if c == OPENERS[kind] {
            depth -= 1;
            if depth == 0 {
                return Some(s[..index].trim());
            }
        }
    }
    None
}

/// nhentai writes tag names in lower case and gives an alias after a bar: "boole | sang ha" is
/// "Boole", "geralt of rivia" is "Geralt of Rivia", "artist cg" is "Artist CG".
pub fn display_name(raw: &str) -> String {
    const SMALL: &[&str] = &[
        "a", "an", "and", "as", "at", "by", "for", "in", "of", "on", "or", "the", "to", "with",
        "no", "ni", "wa", "ga", "wo", "de", "to", "x",
    ];
    let name = raw.split(" | ").next().unwrap_or_default().trim();
    name.split(' ')
        .filter(|word| !word.is_empty())
        .enumerate()
        .map(|(index, word)| match word {
            "cg" => "CG".to_string(),
            "non-h" => "Non-H".to_string(),
            _ if index > 0 && SMALL.contains(&word) => word.to_string(),
            _ => word
                .split('-')
                .map(capitalize)
                .collect::<Vec<_>>()
                .join("-"),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The language the gallery's text is in. "translated", "rewrite", "speechless" and "text
/// cleaned" describe the text, not a language.
fn language(tags: &[&Tag]) -> String {
    let codes: Vec<&str> = tags
        .iter()
        .filter(|tag| tag.kind == "language")
        .filter_map(|tag| language_code(&tag.name))
        .collect();
    let translated = tags
        .iter()
        .any(|tag| tag.kind == "language" && tag.name == "translated");
    // A translation also tagged japanese is a bilingual edition; the translation is what it adds.
    codes
        .iter()
        .find(|code| !translated || **code != "ja")
        .or(codes.first())
        .map(|code| code.to_string())
        .unwrap_or_default()
}

fn language_code(name: &str) -> Option<&'static str> {
    Some(match name {
        "english" => "en",
        "japanese" => "ja",
        "chinese" => "zh",
        "korean" => "ko",
        "spanish" => "es",
        "french" => "fr",
        "german" => "de",
        "italian" => "it",
        "portuguese" => "pt",
        "russian" => "ru",
        "polish" => "pl",
        "dutch" => "nl",
        "thai" => "th",
        "vietnamese" => "vi",
        "indonesian" => "id",
        "tagalog" => "tl",
        "turkish" => "tr",
        "arabic" => "ar",
        "czech" => "cs",
        "hungarian" => "hu",
        "swedish" => "sv",
        "finnish" => "fi",
        "norwegian" => "no",
        "danish" => "da",
        "greek" => "el",
        "hebrew" => "he",
        "ukrainian" => "uk",
        "romanian" => "ro",
        "malay" => "ms",
        _ => return None,
    })
}

/// The calendar year of a Unix time, UTC.
fn year_of(unix_seconds: i64) -> i64 {
    // Howard Hinnant's civil-from-days.
    let z = unix_seconds.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    yoe + era * 400 + i64::from(month <= 2)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn gallery(json: &str) -> Gallery {
        serde_json::from_str(json).expect("fixture parses")
    }

    fn cdn() -> Cdn {
        serde_json::from_str(include_str!("../testdata/cdn.json")).unwrap()
    }

    #[test]
    fn maps_a_translated_parody() {
        let g = gallery(include_str!("../testdata/gallery-338240.json"));
        let b = map_gallery(&g, Some(&cdn()));
        assert_eq!(
            (b.title.as_str(), b.original_title.as_str()),
            ("Banquet of Swordswomen", "剣姫たちの饗宴")
        );
        assert_eq!(
            (b.provider_id.as_str(), b.media_type.as_str()),
            ("338240", "comic")
        );
        assert_eq!(b.authors, ["Mifune Seijirou"]);
        assert_eq!(b.author, "Mifune Seijirou");
        assert_eq!(b.publisher, "Mean Machine");
        assert_eq!(
            b.tags,
            [
                "Soulcalibur",
                "The Witcher",
                "Ivy Valentine",
                "Sophitia Alexandra",
                "Taki",
                "Geralt of Rivia"
            ]
        );
        assert_eq!(
            b.genres[..4],
            ["Doujinshi", "Hentai", "Adult", "Big Breasts"]
        );
        assert!(b.genres.contains(&"Dilf".to_string()));
        assert!(!b.genres.iter().any(|g| g == "Translated" || g == "English"));
        assert_eq!((b.language_code.as_str(), b.pages), ("en", 22));
        assert_eq!(b.published_year, "2020");
        assert_eq!(b.cover, "https://i2.nhentai.net/galleries/1789889/1.jpg");
        assert_eq!(b.url, "https://nhentai.net/g/338240/");
    }

    #[test]
    fn maps_an_english_original_without_a_japanese_title() {
        let g = gallery(include_str!("../testdata/gallery-536802.json"));
        let b = map_gallery(&g, None);
        assert_eq!(b.title, "The Witcher - Feast for the Wolf");
        assert_eq!(b.original_title, "");
        assert_eq!(b.authors, ["Cresxart"]);
        assert_eq!(b.publisher, "");
        assert_eq!(b.tags, ["The Witcher"]);
        assert_eq!((b.language_code.as_str(), b.pages), ("en", 16));
        assert_eq!(b.published_year, "2024");
        // Without the CDN list there is no cover rather than a guessed host.
        assert_eq!(b.cover, "");
    }

    #[test]
    fn search_hits_map_like_their_gallery() {
        let page: serde_json::Value =
            serde_json::from_str(include_str!("../testdata/search-witcher.json")).unwrap();
        let hits: Vec<SearchHit> = serde_json::from_value(page["result"].clone()).unwrap();
        let tags: Vec<Tag> =
            serde_json::from_str(include_str!("../testdata/tags-witcher.json")).unwrap();
        let tags: HashMap<u64, Tag> = tags.into_iter().map(|t| (t.id, t)).collect();
        let hit = map_hit(&hits[0], &tags, Some(&cdn()));
        let full = map_gallery(
            &gallery(include_str!("../testdata/gallery-338240.json")),
            None,
        );
        assert_eq!(hit.title, full.title);
        assert_eq!(hit.original_title, full.original_title);
        assert_eq!(hit.authors, full.authors);
        assert_eq!(hit.publisher, full.publisher);
        assert_eq!(hit.language_code, full.language_code);
        assert_eq!(hit.pages, full.pages);
        assert_eq!(hit.genres, full.genres);
        assert_eq!(hit.tags, full.tags);
        // The search answer has no upload date, and only the thumbnail.
        assert_eq!(hit.published_year, "");
        assert_eq!(
            hit.cover,
            "https://t2.nhentai.net/galleries/1789889/thumb.jpg"
        );
    }

    #[test]
    fn clean_title_matches_nhentais_own_pretty_title() {
        for fixture in [
            include_str!("../testdata/gallery-338240.json"),
            include_str!("../testdata/gallery-536802.json"),
        ] {
            let g = gallery(fixture);
            assert_eq!(
                clean_title(g.title.english.as_deref().unwrap()),
                g.title.pretty.as_deref().unwrap()
            );
        }
        assert_eq!(
            clean_title("[ibenz009]Demon lord Ch3 act1（Original + Textless）"),
            "Demon lord Ch3 act1"
        );
        assert_eq!(
            clean_title("[Robert Silva] Deglan (The Witcher: Nightmare of the Wolf) Imageset"),
            "Deglan (The Witcher: Nightmare of the Wolf) Imageset"
        );
        // A title that is nothing but brackets is kept rather than emptied.
        assert_eq!(clean_title("[Artist]"), "[Artist]");
        assert_eq!(clean_title("(Unbalanced"), "(Unbalanced");
    }

    #[test]
    fn titles_without_a_translation_keep_the_romanised_title() {
        assert_eq!(
            titles("[Toono Esuke] Choro Mesu Days [Digital]", "", ""),
            ("Choro Mesu Days".to_string(), String::new())
        );
        assert_eq!(
            titles("", "", "Romaji | English"),
            ("English".to_string(), "Romaji".to_string())
        );
        assert_eq!(
            titles("", "【サークル】 タイトル", ""),
            ("タイトル".to_string(), String::new())
        );
    }

    #[test]
    fn display_names_read_as_words() {
        assert_eq!(display_name("boole | sang ha"), "Boole");
        assert_eq!(display_name("geralt of rivia"), "Geralt of Rivia");
        assert_eq!(display_name("spider-man"), "Spider-Man");
        assert_eq!(display_name("artist cg"), "Artist CG");
        assert_eq!(display_name("non-h"), "Non-H");
        assert_eq!(display_name("the witcher"), "The Witcher");
        assert_eq!(display_name("level.41"), "Level.41");
    }

    #[test]
    fn language_skips_markers_and_prefers_the_translation() {
        let tag = |name: &str| Tag {
            id: 0,
            kind: "language".into(),
            name: name.into(),
            count: 0,
        };
        let (en, ja, tr, speechless) = (
            tag("english"),
            tag("japanese"),
            tag("translated"),
            tag("speechless"),
        );
        assert_eq!(language(&[&tr, &en]), "en");
        assert_eq!(language(&[&ja, &tr, &en]), "en");
        assert_eq!(language(&[&ja]), "ja");
        assert_eq!(language(&[&speechless]), "");
    }

    #[test]
    fn non_h_galleries_are_adult_but_not_hentai() {
        let g = Gallery {
            id: 1,
            title: crate::nhentai::Title {
                pretty: Some("x".into()),
                ..Default::default()
            },
            tags: vec![Tag {
                id: 1,
                kind: "category".into(),
                name: "non-h".into(),
                count: 0,
            }],
            ..Default::default()
        };
        assert_eq!(map_gallery(&g, None).genres, ["Non-H", "Adult"]);
    }

    #[test]
    fn years_from_unix_time() {
        assert_eq!(year_of(1_606_964_339), 2020);
        assert_eq!(year_of(0), 1970);
        assert_eq!(year_of(1_704_067_199), 2023);
        assert_eq!(year_of(1_704_067_200), 2024);
    }
}
