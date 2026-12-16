use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::ehentai::Gallery;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

/// E-Hentai's category for galleries with no sexual content. Every other category is adult.
pub const NON_H: &str = "Non-H";

/// The genre that marks an adult gallery, so a library can tell it from an all-ages one, as the
/// other BookOrbit providers mark theirs.
pub const ADULT_GENRE: &str = "Adult";

/// E-Hentai's own word for an adult gallery, kept beside [`ADULT_GENRE`].
pub const HENTAI_GENRE: &str = "Hentai";

/// Language tags that name a language. `translated`, `rewrite`, `speechless` and `text cleaned`
/// describe the gallery, not its language.
const LANGUAGES: &[(&str, &str)] = &[
    ("japanese", "ja"),
    ("english", "en"),
    ("chinese", "zh"),
    ("korean", "ko"),
    ("spanish", "es"),
    ("portuguese", "pt"),
    ("french", "fr"),
    ("german", "de"),
    ("italian", "it"),
    ("russian", "ru"),
    ("thai", "th"),
    ("vietnamese", "vi"),
    ("indonesian", "id"),
    ("polish", "pl"),
    ("dutch", "nl"),
    ("turkish", "tr"),
    ("hungarian", "hu"),
    ("czech", "cs"),
    ("slovak", "sk"),
    ("arabic", "ar"),
    ("tagalog", "tl"),
    ("swedish", "sv"),
    ("finnish", "fi"),
    ("norwegian", "no"),
    ("danish", "da"),
    ("greek", "el"),
    ("hebrew", "he"),
    ("ukrainian", "uk"),
    ("romanian", "ro"),
    ("bulgarian", "bg"),
    ("croatian", "hr"),
    ("serbian", "sr"),
    ("lithuanian", "lt"),
    ("estonian", "et"),
    ("persian", "fa"),
    ("malay", "ms"),
    ("catalan", "ca"),
    ("hindi", "hi"),
    ("latin", "la"),
    ("esperanto", "eo"),
];

pub fn language_code(name: &str) -> Option<&'static str> {
    let name = name.trim().to_lowercase();
    LANGUAGES
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, code)| *code)
}

/// The code itself, when it is one a gallery can be tagged with.
pub fn known_language_code(code: &str) -> Option<&'static str> {
    LANGUAGES
        .iter()
        .find(|(_, known)| *known == code)
        .map(|(_, code)| *code)
}

pub fn is_adult(g: &Gallery) -> bool {
    g.category != NON_H
}

/// The gallery's tags in one namespace, without the namespace.
fn tagged<'a>(g: &'a Gallery, namespace: &str) -> Vec<&'a str> {
    g.tags
        .iter()
        .filter_map(|tag| tag.split_once(':'))
        .filter(|(ns, _)| *ns == namespace)
        .map(|(_, value)| value)
        .collect()
}

/// The first language tag that names a language, as ISO 639-1.
pub fn gallery_language(g: &Gallery) -> Option<&'static str> {
    tagged(g, "language").into_iter().find_map(language_code)
}

pub fn map_gallery(g: &Gallery, site: &str) -> BookMetadata {
    let raw_title = html_escape::decode_html_entities(&g.title).into_owned();
    let raw_jpn = html_escape::decode_html_entities(&g.title_jpn).into_owned();
    let parodies: Vec<&str> = tagged(g, "parody")
        .into_iter()
        .filter(|p| *p != "original")
        .collect();
    let characters = tagged(g, "character");
    let known: Vec<String> = parodies
        .iter()
        .chain(&characters)
        .map(|name| squash(name))
        .collect();

    let language = gallery_language(g);
    let (clean, dropped) = clean_title(&raw_title, |inside| drops_from_title(inside, &known));
    let clean = drop_inner_parodies(&clean, &known);
    let title = pick_translation(&clean, language.unwrap_or_default());
    // The Japanese title has the same trailing notes as the romanised one, in Japanese, so it loses
    // as many of them.
    let mut dropped_jpn = 0;
    let (jpn, _) = clean_title(&raw_jpn, |_| {
        dropped_jpn += 1;
        dropped_jpn <= dropped
    });

    let credits = credits_in_title(&raw_title);
    let artists = names(&tagged(g, "artist"), &credits);
    let groups = names(&tagged(g, "group"), &credits);

    let mut genres = vec![g.category.clone()];
    if is_adult(g) {
        genres.push(ADULT_GENRE.to_string());
        genres.push(HENTAI_GENRE.to_string());
    }
    for ns in ["female", "male", "mixed", "other"] {
        for tag in tagged(g, ns) {
            push_unique(&mut genres, title_case(tag));
        }
    }
    let mut tags = Vec::new();
    for name in parodies.iter().chain(&characters) {
        push_unique(&mut tags, title_case(name));
    }

    let mut b = BookMetadata {
        media_type: "comic".into(),
        provider_id: format!("{}_{}", g.gid, g.token),
        url: format!("{}/g/{}/{}/", site.trim_end_matches('/'), g.gid, g.token),
        title: if title.is_empty() {
            raw_title.trim().to_string()
        } else {
            title
        },
        // Without an artist tag the circle is the only credit there is.
        authors: if artists.is_empty() {
            groups.clone()
        } else {
            artists
        },
        publisher: groups.join(", "),
        genres,
        tags,
        language_code: language.unwrap_or_default().to_string(),
        pages: g.filecount.trim().parse().unwrap_or(0),
        ..BookMetadata::default()
    };
    if g.thumb.starts_with("https://") || g.thumb.starts_with("http://") {
        b.cover = g.thumb.clone();
    }
    if let Ok(posted) = g.posted.trim().parse::<i64>() {
        if posted > 0 {
            b.published_year = year_of(posted).to_string();
        }
    }
    if let Ok(rating) = g.rating.trim().parse::<f64>() {
        if rating > 0.0 && rating <= 5.0 {
            b.rating = Some((rating * 100.0).round() / 100.0);
        }
    }
    if !jpn.is_empty() && jpn != b.title {
        b.original_title = jpn;
    }
    b.author = b.authors.join(", ");
    b
}

/// Whether a trailing `(...)` note is metadata rather than part of the title: the parody or a
/// character ("(Dragon Quest III)"), the magazine it ran in ("(COMIC HOTMiLK 2015-08)") or a
/// language. Anything else ("(Part 1)", "(incomplete)") stays in the title.
fn drops_from_title(inside: &str, known: &[String]) -> bool {
    let squashed = squash(inside);
    if squashed.is_empty() {
        return true;
    }
    let lower = inside.trim().to_lowercase();
    lower.starts_with("comic") || language_code(&lower).is_some() || names_known(&squashed, known)
}

/// Whether a squashed note names a parody or character: "dragonquestiii" names "dragonquest".
fn names_known(squashed: &str, known: &[String]) -> bool {
    squashed.len() >= 3
        && known
            .iter()
            .any(|k| k.len() >= 3 && (squashed.starts_with(k.as_str()) || k.starts_with(squashed)))
}

static LEADING_GROUP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:\([^()]*\)|\[[^\[\]]*\]|\{[^{}]*\})").expect("valid"));
static TRAILING_NOTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:\[[^\[\]]*\]|\{[^{}]*\}|=[^=]*=)\s*$").expect("valid"));
static TRAILING_PAREN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\(([^()]*)\)\s*$").expect("valid"));

/// Takes E-Hentai's naming convention off a gallery title:
/// `(C101) [Circle (Artist)] Title (Parody) [English] [Translator] {Group} =Team=` is `Title`.
/// The leading event and credits always go, as do trailing `[...]`, `{...}` and `=...=` notes; a
/// trailing `(...)` goes only when `drop_paren` says so. Returns the title and how many trailing
/// `(...)` it dropped.
pub fn clean_title(raw: &str, mut drop_paren: impl FnMut(&str) -> bool) -> (String, usize) {
    let mut s = raw.trim().to_string();
    while let Some(m) = LEADING_GROUP.find(&s) {
        if m.end() >= s.trim_end().len() {
            break;
        }
        s = s[m.end()..].trim_start().to_string();
    }
    let mut dropped = 0;
    loop {
        let trimmed = s.trim_end();
        if let Some(m) = TRAILING_NOTE.find(trimmed).filter(|m| m.start() > 0) {
            s = trimmed[..m.start()].to_string();
            continue;
        }
        if let Some(c) = TRAILING_PAREN.captures(trimmed) {
            let whole = c.get(0).expect("whole match");
            if whole.start() > 0 && drop_paren(&c[1]) {
                s = trimmed[..whole.start()].to_string();
                dropped += 1;
                continue;
            }
        }
        break;
    }
    (collapse_spaces(&s), dropped)
}

/// A title often carries the original and the translation: "Namaiki | Cheeky". A translated
/// gallery is named by its translation, a Japanese one by the original.
fn pick_translation(title: &str, language: &str) -> String {
    match title.split_once(" | ") {
        Some((_, translated)) if language != "ja" && !translated.trim().is_empty() => {
            translated.trim().to_string()
        }
        Some((original, _)) => original.trim().to_string(),
        None => title.trim().to_string(),
    }
}

static INNER_PAREN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*\(([^()]*)\)").expect("valid"));

/// The parody note is not always last: "Zenmetu no Symphony (Dragon Quest III) + Omake".
fn drop_inner_parodies(title: &str, known: &[String]) -> String {
    let out = INNER_PAREN.replace_all(title, |c: &regex::Captures| {
        if names_known(&squash(&c[1]), known) {
            String::new()
        } else {
            c[0].to_string()
        }
    });
    if out.trim().is_empty() {
        title.to_string()
    } else {
        collapse_spaces(&out)
    }
}

static CREDITS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:\([^()]*\)\s*)*\[([^\[\]]*)\]").expect("valid"));

/// The names in the title's credit, "[DA HOOTCH (ShindoL, hato)]", as the title spells them.
fn credits_in_title(title: &str) -> Vec<String> {
    CREDITS
        .captures(title)
        .map(|c| {
            c[1].split(['(', ')', ',', '、'])
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Tag values are lower case ("shindol"); the title usually spells the name properly ("ShindoL").
fn names(tags: &[&str], credits: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for tag in tags {
        let key = squash(tag);
        let name = credits
            .iter()
            .find(|credit| squash(credit) == key)
            .cloned()
            .unwrap_or_else(|| title_case(tag));
        push_unique(&mut out, name);
    }
    out
}

/// "big breasts" is "Big Breasts", "dragon quest iii" is "Dragon Quest III".
pub fn title_case(s: &str) -> String {
    let word = |w: &str| {
        if w.len() <= 4 && w.chars().all(|c| matches!(c, 'i' | 'v' | 'x')) {
            return w.to_uppercase();
        }
        let mut chars = w.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().chain(chars).collect(),
            None => String::new(),
        }
    };
    s.split(' ')
        .map(|w| w.split('-').map(word).collect::<Vec<_>>().join("-"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Lower case letters and digits only, for comparing names however they are spaced or punctuated.
pub fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Lower-case words of letters and digits.
pub fn words(s: &str) -> HashSet<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn collapse_spaces(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn push_unique(list: &mut Vec<String>, value: String) {
    if !value.is_empty() && !list.contains(&value) {
        list.push(value);
    }
}

/// The UTC calendar year of a UNIX time.
fn year_of(unix: i64) -> i64 {
    // Howard Hinnant's days-to-civil algorithm.
    let z = unix.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    yoe + era * 400 + i64::from(month <= 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn galleries(fixture: &str) -> Vec<Gallery> {
        #[derive(Deserialize)]
        struct Body {
            gmetadata: Vec<Gallery>,
        }
        serde_json::from_str::<Body>(fixture).unwrap().gmetadata
    }

    fn gallery(gid: u64) -> Gallery {
        galleries(include_str!("../testdata/gdata-onna-yuusha-no-tabi.json"))
            .into_iter()
            .find(|g| g.gid == gid)
            .expect("gallery in the fixture")
    }

    #[test]
    fn maps_an_english_doujinshi() {
        let b = map_gallery(&gallery(2524726), "https://e-hentai.org");
        assert_eq!(b.provider_id, "2524726_c02c4f3d91");
        assert_eq!(b.url, "https://e-hentai.org/g/2524726/c02c4f3d91/");
        assert_eq!(
            b.title,
            "Onna Yuusha no Tabi 5 Yoru no Machi no Onna Boukensha"
        );
        assert_eq!(b.original_title, "女ゆうしゃノ旅5 夜の街の女冒険者");
        assert_eq!(b.authors, ["ShindoL"]);
        assert_eq!(b.author, "ShindoL");
        assert_eq!(b.publisher, "DA HOOTCH");
        assert_eq!(b.language_code, "en");
        assert_eq!(b.pages, 33);
        assert_eq!(b.published_year, "2023");
        assert_eq!(b.rating, Some(4.65));
        assert_eq!(b.media_type, "comic");
        assert_eq!(b.cover, "https://ehgt.org/w/01/241/14174-rcwsxbqi.webp");
        assert_eq!(&b.genres[..4], ["Doujinshi", "Adult", "Hentai", "Ahegao"]);
        assert!(b.genres.contains(&"Multi-Work Series".to_string()));
        assert!(b.genres.contains(&"X-Ray".to_string()));
        assert_eq!(&b.tags[..2], ["Dragon Quest III", "Cleric"]);
    }

    #[test]
    fn translated_title_after_the_bar_names_a_translation() {
        // "(C108) [DA HOOTCH (ShindoL)] Onna Yuusha no Tabi 9 | 여자용사의 모험 9 (Dragon Quest III) [Korean]"
        let b = map_gallery(&gallery(4272982), "https://e-hentai.org");
        assert_eq!(b.title, "여자용사의 모험 9");
        assert_eq!(b.language_code, "ko");
        // The parody tag is "dragon quest", the title's note "(Dragon Quest III)": still the parody.
        assert_eq!(b.tags, ["Dragon Quest", "Hero"]);
    }

    #[test]
    fn japanese_gallery_keeps_the_original() {
        let b = map_gallery(&gallery(4281003), "https://e-hentai.org");
        assert_eq!(b.title, "Onna Yuusha no Tabi 9");
        assert_eq!(b.language_code, "ja");
    }

    #[test]
    fn two_artists_are_both_credited() {
        let b = map_gallery(&gallery(1104015), "https://e-hentai.org");
        assert_eq!(b.authors, ["hato", "ShindoL"]);
        assert_eq!(b.title, "여자 용사의 여행 3 전멸의 샨파니 + Omake");
    }

    #[test]
    fn title_without_conventions_is_kept_whole() {
        let g = galleries(include_str!("../testdata/gdata-yoki-tsuma.json"))
            .pop()
            .unwrap();
        let b = map_gallery(&g, "https://e-hentai.org");
        assert_eq!(b.title, "Yoki Tsuma - The Good Wife (incomplete)");
        assert_eq!(b.original_title, "");
        assert_eq!(b.authors, ["Shindol"]);
        assert_eq!(b.publisher, "Da Hootch");
        assert_eq!(b.published_year, "2026");
    }

    #[test]
    fn clean_title_handles_the_naming_convention() {
        let keep_none = |_: &str| false;
        assert_eq!(
            clean_title(
                "[ShindoL] (Rewrite) a dairy cow's life - Premium Edition Rewrite (Junai-Irregulars) [English]",
                keep_none
            )
            .0,
            "a dairy cow's life - Premium Edition Rewrite (Junai-Irregulars)"
        );
        assert_eq!(
            clean_title(
                "(C94) [DA HOOTCH (ShindoL)] Raku 20 (Fate/Grand Order) [English] =P666HF=",
                |inside| drops_from_title(inside, &[squash("fate grand order")])
            ),
            ("Raku 20".to_string(), 1)
        );
        assert_eq!(
            clean_title(
                "[ShindoL] Dance Dance (Comic HOTMiLK 2015-08)  [English] [Digital]",
                |inside| drops_from_title(inside, &[])
            )
            .0,
            "Dance Dance"
        );
        // A title that is nothing but brackets is left as it is rather than emptied.
        assert_eq!(clean_title("[Artist]", keep_none).0, "[Artist]");
    }

    #[test]
    fn years_and_case() {
        assert_eq!(year_of(1681579359), 2023);
        assert_eq!(year_of(0), 1970);
        assert_eq!(year_of(951_782_400), 2000); // 2000-02-29
        assert_eq!(title_case("dragon quest iii"), "Dragon Quest III");
        assert_eq!(title_case("x-ray"), "X-Ray");
        assert_eq!(language_code("English"), Some("en"));
        assert_eq!(language_code("translated"), None);
    }
}
