use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

use crate::anilist::Media;

/// The genre an 18+ work carries, so a library can tell it apart.
pub const ADULT_GENRE: &str = "Adult";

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
    pub series: Vec<SeriesEntry>,

    #[serde(skip_serializing_if = "String::is_empty")]
    pub published_date: String,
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

// AniList descriptions are HTML-ish even with `asHtml: false`: `<br>`, `<i>`, links, entities, and
// `~!spoiler!~` blocks. Clients expect plain text.
static SPOILER: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)~!.*?!~"));
static LINE_BREAK: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)<br\s*/?>[ \t]*\n?"));
static TAG: LazyLock<Regex> = LazyLock::new(|| regex(r"<[^>]*>"));
static ENTITY: LazyLock<Regex> =
    LazyLock::new(|| regex(r"&(#[0-9]{1,7}|#[xX][0-9a-fA-F]{1,6}|[a-zA-Z]{2,8});"));
static MARKDOWN_LINK: LazyLock<Regex> = LazyLock::new(|| regex(r"\[([^\]]+)\]\([^)]*\)"));
static MARKDOWN_STRONG: LazyLock<Regex> = LazyLock::new(|| regex(r"\*\*(.+?)\*\*|__(.+?)__"));
static LINE_END_SPACE: LazyLock<Regex> = LazyLock::new(|| regex(r"[ \t]+\n"));
static BLANK_LINES: LazyLock<Regex> = LazyLock::new(|| regex(r"\n{3,}"));
// "Story & Art (vols 1-41)" is a "Story & Art" credit.
static ROLE_NOTE: LazyLock<Regex> = LazyLock::new(|| regex(r"\s*\([^)]*\)\s*"));

/// Staff roles that make someone an author of the work. Translators,
/// letterers, editors and a light novel's illustrator are left out.
const AUTHOR_ROLES: &[&str] = &[
    "original creator",
    "original story",
    "story & art",
    "story",
    "art",
];

/// Takes a volume number off a search query: the title is what AniList knows, the number is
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

pub fn media_type(m: &Media) -> &'static str {
    // Light novels are books; manga, manhwa, manhua and one-shots are comics.
    if m.format.as_deref() == Some("NOVEL") {
        "book"
    } else {
        "comic"
    }
}

pub fn map_media(m: &Media, volume: &str, tag_min_rank: u32) -> BookMetadata {
    let series_title = tidy_title(&display_title(m));
    // The series' start says when volume 1 came out, not a later one.
    let dated = volume.is_empty() || volume == "1";
    let start = m.start_date.as_ref();
    let year = start.and_then(|d| d.year).filter(|year| *year > 0);
    let published_date = match (year, start.and_then(|d| d.month), start.and_then(|d| d.day)) {
        (Some(year), Some(month), Some(day)) if dated => format!("{year:04}-{month:02}-{day:02}"),
        _ => String::new(),
    };
    BookMetadata {
        media_type: media_type(m),
        // A volume's id carries its number, so looking it up again answers the same book.
        provider_id: if volume.is_empty() {
            m.id.to_string()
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
        authors: authors(m),
        published_year: year
            .filter(|_| dated)
            .map(|year| year.to_string())
            .unwrap_or_default(),
        description: m.description.as_deref().map(plain_text).unwrap_or_default(),
        cover: m
            .cover_image
            .as_ref()
            .and_then(|cover| cover.extra_large.clone())
            .unwrap_or_default(),
        genres: genres(m, tag_min_rank),
        published_date,
        // AniList scores out of 100; the spec rates out of 5.
        rating: m
            .average_score
            .or(m.mean_score)
            .filter(|score| *score > 0.0)
            .map(|score| (score.min(100.0) / 20.0 * 100.0).round() / 100.0),
        url: m.site_url.clone().unwrap_or_default(),
    }
}

/// The English name when AniList has one, which is what an English edition and a file name carry,
/// else the romanised one, else the native one.
fn display_title(m: &Media) -> String {
    let title = m.title.as_ref();
    [
        title.and_then(|t| t.english.as_deref()),
        title.and_then(|t| t.romaji.as_deref()),
        title.and_then(|t| t.native.as_deref()),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|t| !t.is_empty())
    .unwrap_or_default()
    .to_string()
}

const SMALL_WORDS: &[&str] = &[
    "a", "an", "and", "as", "at", "but", "by", "for", "in", "nor", "of", "on", "or", "the", "to",
    "vs", "x",
];

/// Catalogue capitals ("ONE PIECE", "SPY×FAMILY") read as the title a library shelves: "One
/// Piece", "Spy x Family". A title that already mixes case is left as its publisher wrote it.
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

/// The story and art credits: the original author first ("Chugong" for Solo Leveling), then the
/// writers, then the artists.
fn authors(m: &Media) -> Vec<String> {
    let mut credited: Vec<(usize, String)> = m
        .staff
        .iter()
        .flat_map(|staff| &staff.edges)
        .filter_map(|edge| {
            let role = ROLE_NOTE
                .replace_all(edge.role.as_deref()?, " ")
                .trim()
                .to_lowercase();
            if !AUTHOR_ROLES.contains(&role.as_str()) {
                return None;
            }
            let name = edge.node.as_ref()?.name.as_ref()?.full.clone()?;
            // The original work's author, then the writers, then the artists; each in AniList's order.
            let rank = match role.as_str() {
                "original creator" | "original story" => 0,
                "art" => 2,
                _ => 1,
            };
            Some((rank, name))
        })
        .collect();
    credited.sort_by_key(|(rank, _)| *rank);
    let names: Vec<String> = credited.into_iter().map(|(_, name)| name).collect();
    unique(&names)
}

/// AniList's genres, then the tags that fit the work well and give nothing away, and `Adult` on an
/// 18+ work.
fn genres(m: &Media, tag_min_rank: u32) -> Vec<String> {
    let mut list: Vec<String> = m.genres.clone().unwrap_or_default();
    list.extend(
        m.tags
            .iter()
            .flatten()
            .filter(|tag| {
                tag.rank.unwrap_or(0) >= tag_min_rank
                    && tag.is_media_spoiler != Some(true)
                    && tag.is_general_spoiler != Some(true)
            })
            .map(|tag| tag.name.clone()),
    );
    if m.is_adult == Some(true) {
        list.push(ADULT_GENRE.to_string());
    }
    unique(&list)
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

fn all_titles(m: &Media) -> Vec<&str> {
    let title = m.title.as_ref();
    [
        title.and_then(|t| t.english.as_deref()),
        title.and_then(|t| t.romaji.as_deref()),
        title.and_then(|t| t.native.as_deref()),
    ]
    .into_iter()
    .flatten()
    .chain(m.synonyms.iter().flatten().map(String::as_str))
    .collect()
}

/// One of the work's names is exactly what was asked for.
pub fn names_exactly(m: &Media, query: &str) -> bool {
    let wanted = title_words(query);
    !wanted.is_empty()
        && all_titles(m)
            .iter()
            .any(|title| title_words(title) == wanted)
}

/// One of the work's names shares a whole word with the query. AniList's search also matches
/// inside words and on staff-given names; a record no name of which has any asked-for word is not
/// it. A query in a script without spaces (Japanese, Chinese) is matched on the whole name.
pub fn shares_a_word(m: &Media, query: &str) -> bool {
    let wanted = title_words(query);
    let significant: Vec<&String> = wanted.iter().filter(|w| w.chars().count() >= 3).collect();
    let wanted: Vec<&String> = if significant.is_empty() {
        wanted.iter().collect()
    } else {
        significant
    };
    all_titles(m).iter().any(|title| {
        let words = title_words(title);
        wanted
            .iter()
            .any(|w| words.contains(w) || (!w.is_ascii() && title.contains(w.as_str())))
    })
}

/// True when every word of the asked-for author is in one of the work's author names, in any
/// order; a name that differs only in its separators matches too: "Chu-Gong" is "Chugong".
/// AniList writes long vowels out ("Kentarou Miura"), so "ou" and "uu" also match a plain "o"/"u".
pub fn author_matches(m: &Media, author: &str) -> bool {
    let wanted = name_words(author);
    if wanted.is_empty() {
        return true;
    }
    authors(m).iter().any(|name| {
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
        .map(|word| word.replace("ou", "o").replace("uu", "u"))
        .collect()
}

pub fn plain_text(html: &str) -> String {
    let text = html.replace("\r\n", "\n");
    let text = SPOILER.replace_all(&text, "");
    let text = LINE_BREAK.replace_all(&text, "\n");
    let text = TAG.replace_all(&text, "");
    let text = ENTITY.replace_all(&text, |c: &regex::Captures| decode_entity(&c[1], &c[0]));
    let text = MARKDOWN_LINK.replace_all(&text, "$1");
    let text = MARKDOWN_STRONG.replace_all(&text, "$1$2");
    let text = LINE_END_SPACE.replace_all(&text, "\n");
    BLANK_LINES.replace_all(&text, "\n\n").trim().to_string()
}

fn decode_entity(name: &str, whole: &str) -> String {
    let code = if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
        u32::from_str_radix(hex, 16).ok()
    } else if let Some(decimal) = name.strip_prefix('#') {
        decimal.parse().ok()
    } else {
        match name {
            "amp" => Some('&' as u32),
            "lt" => Some('<' as u32),
            "gt" => Some('>' as u32),
            "quot" => Some('"' as u32),
            "apos" => Some('\'' as u32),
            "nbsp" => Some(' ' as u32),
            "hellip" => Some('…' as u32),
            "mdash" => Some('—' as u32),
            "ndash" => Some('–' as u32),
            "rsquo" => Some('’' as u32),
            "lsquo" => Some('‘' as u32),
            "rdquo" => Some('”' as u32),
            "ldquo" => Some('“' as u32),
            _ => None,
        }
    };
    code.and_then(char::from_u32)
        .map(String::from)
        .unwrap_or_else(|| whole.to_string())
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
    use crate::anilist::MediaTitle;

    fn load_media(json: &str) -> Media {
        #[derive(serde::Deserialize)]
        struct Data {
            #[serde(rename = "Media")]
            media: Media,
        }
        #[derive(serde::Deserialize)]
        struct Body {
            data: Data,
        }
        serde_json::from_str::<Body>(json)
            .expect("fixture parses")
            .data
            .media
    }

    fn load_search(json: &str) -> Vec<Media> {
        let body: serde_json::Value = serde_json::from_str(json).expect("fixture parses");
        serde_json::from_value(body["data"]["Page"]["media"].clone()).expect("media parse")
    }

    const MEDIA_30002: &str = include_str!("../testdata/media-30002.json");
    const MEDIA_86283: &str = include_str!("../testdata/media-86283.json");
    const SEARCH_BERSERK: &str = include_str!("../testdata/search-berserk.json");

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
    fn maps_a_volume_of_a_series() {
        let book = map_media(&load_media(MEDIA_30002), "3", 60);
        assert_eq!(
            (
                book.provider_id.as_str(),
                book.title.as_str(),
                book.media_type
            ),
            ("30002v3", "Berserk, Vol. 3", "comic")
        );
        // The story and art credits; the supervisor, translators and letterers are left out.
        assert_eq!(book.authors, ["Kentarou Miura", "Studio Gaga"]);
        // A later volume keeps no date: the series' start is volume 1's.
        assert_eq!(
            (book.published_year.as_str(), book.published_date.as_str()),
            ("", "")
        );
        assert_eq!(book.rating, Some(4.6));
        assert_eq!(
            book.series,
            [SeriesEntry {
                series: "Berserk".into(),
                sequence: "3".into()
            }]
        );
        assert!(book
            .cover
            .starts_with("https://s4.anilist.co/file/anilistcdn/media/manga/cover/large/"));
        assert_eq!(book.url, "https://anilist.co/manga/30002");
    }

    #[test]
    fn dates_the_first_volume_and_the_series_itself() {
        let media = load_media(MEDIA_30002);
        for volume in ["", "1"] {
            let book = map_media(&media, volume, 60);
            assert_eq!(
                (book.published_year.as_str(), book.published_date.as_str()),
                ("1989", "1989-08-25"),
                "{volume:?}"
            );
        }
        assert_eq!(map_media(&media, "", 60).title, "Berserk");
        assert_eq!(map_media(&media, "", 60).provider_id, "30002");
    }

    #[test]
    fn genres_take_well_ranked_tags_that_spoil_nothing() {
        let book = map_media(&load_media(MEDIA_30002), "", 60);
        assert_eq!(
            book.genres[..6],
            [
                "Action",
                "Adventure",
                "Drama",
                "Fantasy",
                "Horror",
                "Psychological"
            ]
        );
        assert!(book.genres.contains(&"Seinen".to_string()));
        assert!(book.genres.contains(&"Revenge".to_string()));
        // "Cosmic Horror" ranks 90 but spoils this story; "Tragedy" would spoil any story.
        assert!(!book.genres.contains(&"Cosmic Horror".to_string()));
        assert!(!book.genres.contains(&"Tragedy".to_string()));
        assert!(!book.genres.contains(&ADULT_GENRE.to_string()));
        // A higher bar keeps fewer tags.
        assert!(map_media(&load_media(MEDIA_30002), "", 95).genres.len() < book.genres.len());
    }

    #[test]
    fn marks_an_adult_work() {
        let book = map_media(&load_media(MEDIA_86283), "", 60);
        assert_eq!(book.title, "Harem Marriage");
        assert_eq!(book.genres.last().map(String::as_str), Some(ADULT_GENRE));
        assert!(book.genres.contains(&"Marriage".to_string()));
        assert_eq!(book.description.lines().last(), Some("(Source: Japanzai)"));
    }

    #[test]
    fn tells_novels_from_comics() {
        let found = load_search(SEARCH_BERSERK);
        let kinds: Vec<(i64, &str)> = found.iter().map(|m| (m.id, media_type(m))).collect();
        assert_eq!(
            kinds,
            [
                (30002, "comic"),
                (101625, "comic"),
                (36408, "comic"),
                (100687, "book"),
                (120937, "book")
            ]
        );
        // The novel's author is its writer, not its illustrator.
        assert_eq!(map_media(&found[3], "", 60).authors, ["Ichika Isshiki"]);
        // The manga adaptation credits the novel's author, then its own.
        assert_eq!(
            map_media(&found[1], "", 60).authors,
            ["Ichika Isshiki", "Daisuke Takino"]
        );
        let staff = |pairs: &[(&str, &str)]| Media {
            staff: Some(crate::anilist::StaffConnection {
                edges: pairs
                    .iter()
                    .map(|(role, name)| crate::anilist::StaffEdge {
                        role: Some(role.to_string()),
                        node: Some(crate::anilist::Staff {
                            name: Some(crate::anilist::StaffName {
                                full: Some(name.to_string()),
                            }),
                        }),
                    })
                    .collect(),
            }),
            ..Media::default()
        };
        // Solo Leveling's credits as AniList lists them.
        let leveling = staff(&[
            ("Story (chs 1-92)", "So-Ryeong Gi"),
            ("Art (chs 1-179)", "Seong-Rak Jang"),
            ("Original Story", "Chu-Gong"),
            ("Translator (Polish)", "Adrianna Jarzębowska"),
            ("Lettering (English)", "Abigail Blackman"),
        ]);
        assert_eq!(
            map_media(&leveling, "", 60).authors,
            ["Chu-Gong", "So-Ryeong Gi", "Seong-Rak Jang"]
        );
    }

    #[test]
    fn falls_back_to_the_romanised_title() {
        let found = load_search(SEARCH_BERSERK);
        assert_eq!(
            map_media(&found[4], "", 60).title,
            "Isekai Guild no Berserk"
        );
        let shouted = Media {
            title: Some(MediaTitle {
                romaji: Some("BERSERK THE PROTOTYPE".into()),
                ..MediaTitle::default()
            }),
            ..Media::default()
        };
        assert_eq!(map_media(&shouted, "", 60).title, "Berserk the Prototype");
    }

    #[test]
    fn turns_html_into_plain_text() {
        let book = map_media(&load_media(MEDIA_30002), "", 60);
        assert!(book.description.starts_with("His name is Guts"));
        assert!(book
            .description
            .contains("vengeance.\n\n(Source: Dark Horse)\n\nNotes:\n- Volumes 1-5"));
        assert!(book.description.contains("“Berserk: The Prototype”"));
        assert!(!book.description.contains('<'));
        assert_eq!(
            plain_text("A &amp; B&#039;s <b>bold</b> ~!secret ending!~end<br />two&quot;"),
            "A & B's bold end\ntwo\""
        );
    }

    #[test]
    fn keeps_only_works_that_share_a_word() {
        let named = |title: &str| Media {
            title: Some(MediaTitle {
                english: Some(title.into()),
                ..MediaTitle::default()
            }),
            ..Media::default()
        };
        assert!(shares_a_word(&named("SPY×FAMILY"), "Spy x Family"));
        assert!(!shares_a_word(&named("June"), "Dune"));
        assert!(shares_a_word(&named("ベルセルク"), "ベルセルク"));
        assert!(names_exactly(&named("SPY×FAMILY"), "Spy x Family"));
        assert!(!names_exactly(
            &named("Spy x Family: Family Portrait"),
            "Spy x Family"
        ));
        // A synonym counts as a name.
        let berserk = load_media(MEDIA_30002);
        assert!(names_exactly(&berserk, "Berserk Max"));
    }

    #[test]
    fn matches_authors_in_any_order_and_spelling() {
        let berserk = load_media(MEDIA_30002);
        assert!(author_matches(&berserk, "Kentaro Miura"));
        assert!(author_matches(&berserk, "Miura Kentarou"));
        assert!(author_matches(&berserk, "miura"));
        assert!(!author_matches(&berserk, "Eiichiro Oda"));
        // A translator is not an author.
        assert!(!author_matches(&berserk, "Jason DeAngelis"));
    }
}
