use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use scraper::{ElementRef, Html, Selector};
use serde::Serialize;
use serde_json::Value;

use crate::fakku::SITE;

/// Every work on FAKKU is sexually explicit, so every record carries this genre.
pub const ADULT: &str = "Adult";

/// The spec's schema. Fields after the blank line are proposed extensions that a client which
/// does not know them ignores.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BookMetadata {
    pub media_type: &'static str,
    pub provider_id: String,
    pub title: String,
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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub series: Vec<SeriesEntry>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub language_code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rating: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rating_count: Option<u64>,

    #[serde(skip_serializing_if = "String::is_empty")]
    pub published_date: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct SeriesEntry {
    pub series: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sequence: String,
}

/// One work as a search result card shows it.
#[derive(Debug, Default, PartialEq)]
pub struct Card {
    pub slug: String,
    pub title: String,
    pub artists: Vec<String>,
    pub cover: String,
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

fn selector(css: &str) -> Selector {
    Selector::parse(css).expect("valid selector")
}

/// A slug as FAKKU writes them: `hot-ready-delivery-english`, `horny-mama-english_1785361525`.
pub static SLUG: LazyLock<Regex> = LazyLock::new(|| regex(r"^[A-Za-z0-9][A-Za-z0-9_-]{0,199}$"));
static WORK_HREF: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^(?:https?://[^/]+)?/hentai/([A-Za-z0-9][A-Za-z0-9_-]*)/?$"));
// "Nana & Kaoru Last Year, Vol. 02", "Marry Me ...! Vol.8", "The Dick Pub Volume 3". A bare
// trailing number is left alone: "Black Moon Prophecy 3" is as often a sequel's title.
static TITLE_VOLUME: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)^(.*?)[\s,:;\-\x{2013}\x{2014}]*(?-u:\b)vol(?:ume)?\.?\s*0*([0-9]{1,4})\s*$")
});
// The same in a search phrase, anywhere in it: "marry me vol 3", "Kurosawa v01".
static QUERY_VOLUME: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)(?-u:\b)(?:vol(?:ume)?|v)\.?\s*0*([0-9]{1,4})(?-u:\b)"));
// "2pm August 6th, 2026", or the month alone for a paperback: "January 2027".
static DAY_DATE: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)(January|February|March|April|May|June|July|August|September|October|November|December)\s+([0-9]{1,2})(?:st|nd|rd|th)?,?\s+([0-9]{4})",
    )
});
static YEAR: LazyLock<Regex> = LazyLock::new(|| regex(r"(?-u:\b)((?:19|20)[0-9]{2})(?-u:\b)"));
static NUMBER: LazyLock<Regex> = LazyLock::new(|| regex(r"[0-9][0-9,]*"));
static BLANK_LINES: LazyLock<Regex> = LazyLock::new(|| regex(r"\n{3,}"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| regex(r"[ \t\u{a0}]+"));

static CARD: LazyLock<Selector> = LazyLock::new(|| selector("div.content-card"));
static CARD_TITLE: LazyLock<Selector> =
    LazyLock::new(|| selector(r#"a.touch-target[href*="/hentai/"]"#));
static CARD_LINK: LazyLock<Selector> = LazyLock::new(|| selector(r#"a[href*="/hentai/"]"#));
static ARTIST_LINK: LazyLock<Selector> = LazyLock::new(|| selector(r#"a[href^="/artists/"]"#));
static IMG: LazyLock<Selector> = LazyLock::new(|| selector("img"));
static H1: LazyLock<Selector> = LazyLock::new(|| selector("h1"));
static ROW: LazyLock<Selector> = LazyLock::new(|| selector("div.table"));
static ROW_LABEL: LazyLock<Selector> = LazyLock::new(|| selector("div.inline-block.w-24"));
static ROW_VALUE: LazyLock<Selector> = LazyLock::new(|| selector("div.table-cell"));
static LINK: LazyLock<Selector> = LazyLock::new(|| selector("a"));
static TAG: LazyLock<Selector> = LazyLock::new(|| selector(r#"a[href^="/tags/"]"#));
static DESCRIPTION: LazyLock<Selector> = LazyLock::new(|| selector("div.whitespace-pre-line"));
static COVER_FULL: LazyLock<Selector> =
    LazyLock::new(|| selector(r#"link[itemprop~="contentUrl"]"#));
static COVER_THUMB: LazyLock<Selector> =
    LazyLock::new(|| selector(r#"img[itemprop="thumbnailUrl"]"#));
static JSON_LD: LazyLock<Selector> =
    LazyLock::new(|| selector(r#"script[type="application/ld+json"]"#));

/// The works on a search page, in FAKKU's order.
pub fn parse_search(html: &str) -> Vec<Card> {
    let doc = Html::parse_document(html);
    let mut seen = HashSet::new();
    let mut cards = Vec::new();
    for card in doc.select(&CARD) {
        let title_link = card
            .select(&CARD_TITLE)
            .next()
            .or_else(|| card.select(&CARD_LINK).next());
        let Some(slug) = title_link
            .and_then(|a| a.attr("href"))
            .and_then(slug_of_href)
        else {
            continue;
        };
        if !seen.insert(slug.clone()) {
            continue;
        }
        let title = title_link
            .and_then(|a| a.attr("title").map(str::to_string))
            .filter(|t| !t.trim().is_empty())
            .or_else(|| title_link.map(text_of))
            .map(|t| clean_line(&t))
            .unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        let artists = unique(card.select(&ARTIST_LINK).map(text_of));
        let cover = card.select(&IMG).next().map(card_cover).unwrap_or_default();
        cards.push(Card {
            slug,
            title,
            artists,
            cover,
        });
    }
    cards
}

/// The larger of a card's two cover sizes: the `2x` entry of `srcset`, else `src`.
fn card_cover(img: ElementRef) -> String {
    let from_srcset = img
        .attr("srcset")
        .and_then(|set| set.split_whitespace().next())
        .map(str::to_string);
    from_srcset
        .or_else(|| img.attr("src").map(str::to_string))
        .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
        .unwrap_or_default()
}

fn slug_of_href(href: &str) -> Option<String> {
    WORK_HREF
        .captures(href)
        .map(|captures| captures[1].to_string())
}

/// A search card as a record. The card has the title, artists and cover; the rest is on the page.
pub fn map_card(card: &Card) -> BookMetadata {
    BookMetadata {
        media_type: "comic",
        provider_id: card.slug.clone(),
        title: card.title.clone(),
        authors: card.artists.clone(),
        cover: card.cover.clone(),
        genres: vec![ADULT.to_string()],
        series: title_series(&card.title).into_iter().collect(),
        language_code: "en".into(),
        url: work_url(&card.slug),
        ..BookMetadata::default()
    }
}

/// A work's page as a record, or `None` when the page is not a work.
pub fn parse_work(html: &str, slug: &str) -> Option<BookMetadata> {
    let doc = Html::parse_document(html);
    let h1 = doc.select(&H1).next()?;
    let title = clean_line(&text_of(h1));
    if title.is_empty() {
        return None;
    }
    // The title, the attribute rows, the description and the tags share the h1's box.
    let details = h1
        .parent()
        .and_then(ElementRef::wrap)
        .unwrap_or_else(|| doc.root_element());

    let mut rows = Rows::default();
    for row in details.select(&ROW) {
        let Some(label) = row.select(&ROW_LABEL).next().map(text_of) else {
            continue;
        };
        let Some(value) = row.select(&ROW_VALUE).next() else {
            continue;
        };
        let links: Vec<String> = unique(value.select(&LINK).map(text_of));
        let text = clean_line(&text_of(value));
        match clean_line(&label).as_str() {
            "Artist" => rows.artists = links,
            "Circle" => rows.circles = links,
            "Parody" => rows.parodies = links,
            "Publisher" => rows.publisher = links.into_iter().next().unwrap_or(text),
            "Book" => rows.book = links.into_iter().next().unwrap_or(text),
            "Pages" => {
                rows.pages = NUMBER
                    .find(&text)
                    .and_then(|m| m.as_str().replace(',', "").parse().ok())
            }
            "Digital" => rows.digital = text,
            "Paperback" => rows.paperback = text,
            _ => {}
        }
    }

    let description = details
        .select(&DESCRIPTION)
        .next()
        .map(|div| plain_text(&text_of(div)))
        .unwrap_or_default();
    let tags = unique(details.select(&TAG).map(text_of));
    let cover = doc
        .select(&COVER_FULL)
        .next()
        .and_then(|link| link.attr("href"))
        .or_else(|| {
            doc.select(&COVER_THUMB)
                .next()
                .and_then(|img| img.attr("src"))
        })
        .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
        .unwrap_or_default()
        .to_string();
    // A chapter of a book carries the book's JSON-LD: only a block that is about this very page
    // counts, or a chapter would take the book's description, rating and date.
    let ld = doc
        .select(&JSON_LD)
        .filter_map(|script| serde_json::from_str::<Value>(&script.inner_html()).ok())
        .find(|value| {
            value["url"]
                .as_str()
                .and_then(|url| url.trim_end_matches('/').rsplit("/hentai/").next())
                .is_some_and(|tail| tail == slug)
        });

    let mut published_date = full_date(&rows.digital);
    let mut published_year = published_date.get(..4).unwrap_or_default().to_string();
    if published_date.is_empty() {
        if let Some(date) = ld.as_ref().and_then(ld_date_published) {
            published_year = date[..4].to_string();
            published_date = date;
        }
    }
    if published_year.is_empty() {
        published_year = [&rows.digital, &rows.paperback]
            .iter()
            .find_map(|text| YEAR.captures(text).map(|c| c[1].to_string()))
            .unwrap_or_default();
    }

    let description = if description.is_empty() {
        ld.as_ref()
            .and_then(|ld| ld["description"].as_str())
            .map(plain_text)
            // FAKKU fills an empty description with an advert for itself.
            .filter(|text| !text.starts_with("Read and download English hentai"))
            .unwrap_or_default()
    } else {
        description
    };
    let (rating, rating_count) = ld.as_ref().map(ld_rating).unwrap_or((None, None));

    let mut genres = vec![ADULT.to_string()];
    for tag in tags {
        if !genres.iter().any(|g| g.eq_ignore_ascii_case(&tag)) {
            genres.push(tag);
        }
    }
    for parody in &rows.parodies {
        if !parody.eq_ignore_ascii_case("Original Work") {
            genres.push(format!("Parody: {parody}"));
        }
    }

    let series = title_series(&title).or_else(|| {
        (!rows.book.is_empty()).then(|| SeriesEntry {
            series: rows.book.clone(),
            sequence: String::new(),
        })
    });

    Some(BookMetadata {
        media_type: "comic",
        provider_id: slug.to_string(),
        authors: if rows.artists.is_empty() {
            rows.circles
        } else {
            rows.artists
        },
        title,
        publisher: rows.publisher,
        published_year,
        description,
        cover,
        genres,
        series: series.into_iter().collect(),
        language_code: "en".into(),
        pages: rows.pages.filter(|n| *n > 0),
        rating,
        rating_count,
        published_date,
        url: work_url(slug),
    })
}

#[derive(Default)]
struct Rows {
    artists: Vec<String>,
    circles: Vec<String>,
    parodies: Vec<String>,
    publisher: String,
    book: String,
    pages: Option<u32>,
    digital: String,
    paperback: String,
}

/// The earliest `datePublished` of a book's editions, as `YYYY-MM-DD`.
fn ld_date_published(ld: &Value) -> Option<String> {
    ld["workExample"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(std::iter::once(ld))
        .filter_map(|edition| edition["datePublished"].as_str())
        .filter_map(|date| date.get(..10))
        .filter(|date| date.as_bytes()[4] == b'-' && date.as_bytes()[7] == b'-')
        .min()
        .map(str::to_string)
}

fn ld_rating(ld: &Value) -> (Option<f64>, Option<u64>) {
    let aggregate = &ld["aggregateRating"];
    let count = aggregate["ratingCount"].as_u64().filter(|n| *n > 0);
    let value = aggregate["ratingValue"]
        .as_f64()
        .filter(|v| *v > 0.0 && count.is_some())
        .map(|v| {
            // Out of the block's own best rating, which is 5 today.
            let best = aggregate["bestRating"].as_f64().unwrap_or(5.0).max(1.0);
            ((v / best * 5.0).min(5.0) * 100.0).round() / 100.0
        });
    (value, count.filter(|_| value.is_some()))
}

/// `2pm August 6th, 2026` as `2026-08-06`.
fn full_date(text: &str) -> String {
    let Some(captures) = DAY_DATE.captures(text) else {
        return String::new();
    };
    let month = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ]
    .iter()
    .position(|m| captures[1].eq_ignore_ascii_case(m))
    .map_or(0, |i| i + 1);
    let day: u32 = captures[2].parse().unwrap_or(0);
    if month == 0 || !(1..=31).contains(&day) {
        return String::new();
    }
    format!("{}-{month:02}-{day:02}", &captures[3])
}

/// The series and volume a title names: "Nana & Kaoru Last Year, Vol. 02" is volume 2 of
/// "Nana & Kaoru Last Year".
pub fn title_series(title: &str) -> Option<SeriesEntry> {
    let captures = TITLE_VOLUME.captures(title)?;
    let name = captures[1].trim();
    (!name.is_empty()).then(|| SeriesEntry {
        series: name.to_string(),
        sequence: captures[2].to_string(),
    })
}

/// The volume a search phrase asks for, without leading zeros: "Kurosawa Vol. 01" asks for "1".
pub fn query_volume(phrase: &str) -> Option<String> {
    QUERY_VOLUME
        .captures(phrase)
        .map(|captures| captures[1].to_string())
}

/// Whether one of the names is the asked-for author, ignoring case, order and separators.
pub fn author_matches(names: &[String], author: &str) -> bool {
    let wanted = name_key(author);
    !wanted.is_empty() && names.iter().any(|name| name_key(name) == wanted)
}

fn name_key(name: &str) -> Vec<String> {
    let mut words: Vec<String> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    words.sort();
    words
}

pub fn work_url(slug: &str) -> String {
    format!("{SITE}/hentai/{slug}")
}

fn text_of(element: ElementRef) -> String {
    element.text().collect()
}

fn clean_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Text that keeps its paragraphs: lines trimmed, runs of blank lines cut to one.
fn plain_text(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    let lines: Vec<String> = text
        .lines()
        .map(|line| SPACES.replace_all(line.trim(), " ").into_owned())
        .collect();
    BLANK_LINES
        .replace_all(lines.join("\n").trim(), "\n\n")
        .into_owned()
}

fn unique(values: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .map(|value| clean_line(&value))
        .filter(|value| !value.is_empty() && seen.insert(value.to_lowercase()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH: &str = include_str!("../testdata/search-marry-me.html");
    const NO_RESULTS: &str = include_str!("../testdata/search-no-results.html");
    const BOOK: &str = include_str!("../testdata/hot-ready-delivery-english.html");
    const CHAPTER: &str = include_str!("../testdata/horny-mama-english_1785361525.html");
    const DOUJIN: &str =
        include_str!("../testdata/marry-me-ill-fuck-you-until-youre-pregnant-vol1-english.html");

    #[test]
    fn search_cards_carry_slug_title_artist_and_cover() {
        let cards = parse_search(SEARCH);
        assert_eq!(cards.len(), 8);
        let first = &cards[0];
        assert_eq!(
            first.slug,
            "marry-me-ill-fuck-you-until-youre-pregnant-vol8-english"
        );
        assert_eq!(
            first.title,
            "Marry Me, I'll Fuck You Until You're Pregnant! Vol.8"
        );
        assert_eq!(first.artists, vec!["Hiroyoshi Kira"]);
        assert!(first.cover.starts_with("https://img.fakku.net/"));
        assert!(first.cover.contains("/w:768/"), "{}", first.cover);

        let record = map_card(first);
        assert_eq!(record.media_type, "comic");
        assert_eq!(record.genres, vec!["Adult"]);
        assert_eq!(record.language_code, "en");
        assert_eq!(
            record.series,
            vec![SeriesEntry {
                series: "Marry Me, I'll Fuck You Until You're Pregnant!".into(),
                sequence: "8".into(),
            }]
        );
        assert_eq!(
            record.url,
            "https://www.fakku.net/hentai/marry-me-ill-fuck-you-until-youre-pregnant-vol8-english"
        );
    }

    #[test]
    fn an_empty_search_page_has_no_cards() {
        assert!(parse_search(NO_RESULTS).is_empty());
    }

    #[test]
    fn a_book_page_maps_every_field() {
        let book = parse_work(BOOK, "hot-ready-delivery-english").unwrap();
        assert_eq!(book.title, "Hot & Ready Delivery");
        assert_eq!(book.authors, vec!["Sanjuurou"]);
        assert_eq!(book.publisher, "FAKKU");
        assert_eq!(book.pages, Some(225));
        // The digital release, not the later paperback.
        assert_eq!(
            (book.published_date.as_str(), book.published_year.as_str()),
            ("2026-08-06", "2026")
        );
        assert!(book
            .description
            .starts_with("Served Hot and Ready!\n\nHer delivery work"));
        assert!(book.description.contains("he's got an extra package"));
        assert!(!book.description.contains("\n\n\n"));
        assert_eq!(book.genres[0], "Adult");
        assert!(book.genres.contains(&"MILF".to_string()));
        assert!(book.genres.contains(&"Vanilla".to_string()));
        assert!(!book.genres.iter().any(|g| g.starts_with("Parody")));
        assert!(!book.genres.contains(&"Unlimited".to_string()));
        assert_eq!((book.rating, book.rating_count), (Some(5.0), Some(1)));
        assert!(book.cover.starts_with("https://img.fakku.net/"));
        assert!(book.cover.contains("/w:1500/"), "{}", book.cover);
        assert!(book.series.is_empty());
        assert_eq!(book.language_code, "en");
        assert_eq!(
            book.url,
            "https://www.fakku.net/hentai/hot-ready-delivery-english"
        );
    }

    #[test]
    fn a_chapter_names_its_book_but_not_the_books_details() {
        let chapter = parse_work(CHAPTER, "horny-mama-english_1785361525").unwrap();
        assert_eq!(chapter.title, "Horny Mama");
        assert_eq!(chapter.authors, vec!["Sanjuurou"]);
        assert_eq!(chapter.pages, Some(30));
        assert_eq!(chapter.published_date, "2026-08-07");
        assert_eq!(
            chapter.series,
            vec![SeriesEntry {
                series: "Hot & Ready Delivery".into(),
                sequence: String::new(),
            }]
        );
        // The page carries the book's JSON-LD; none of it is the chapter's.
        assert!(chapter.description.is_empty());
        assert_eq!((chapter.rating, chapter.rating_count), (None, None));
        assert!(chapter.genres.contains(&"MILF".to_string()));
    }

    #[test]
    fn a_doujin_volume_reads_its_series_and_circle() {
        let doujin = parse_work(
            DOUJIN,
            "marry-me-ill-fuck-you-until-youre-pregnant-vol1-english",
        )
        .unwrap();
        assert_eq!(
            doujin.title,
            "Marry Me, I'll Fuck You Until You're Pregnant! Vol.1"
        );
        assert_eq!(
            doujin.series,
            vec![SeriesEntry {
                series: "Marry Me, I'll Fuck You Until You're Pregnant!".into(),
                sequence: "1".into(),
            }]
        );
        // The artist; the circle (WWWave) stands in only when no artist is named.
        assert_eq!(doujin.authors, vec!["Hiroyoshi Kira"]);
        assert!(doujin.genres.contains(&"Doujin".to_string()));
        assert_eq!(doujin.pages, Some(75));
    }

    #[test]
    fn a_page_without_a_title_is_not_a_work() {
        assert!(parse_work(NO_RESULTS.replace("<h1", "<h2").as_str(), "x").is_none());
    }

    #[test]
    fn volumes_in_titles_and_queries() {
        let entry = |series: &str, sequence: &str| {
            Some(SeriesEntry {
                series: series.into(),
                sequence: sequence.into(),
            })
        };
        assert_eq!(
            title_series("Nana & Kaoru Last Year, Vol. 02"),
            entry("Nana & Kaoru Last Year", "2")
        );
        assert_eq!(
            title_series("The Dick Pub Volume 3"),
            entry("The Dick Pub", "3")
        );
        assert_eq!(title_series("Black Moon Prophecy 3"), None);
        assert_eq!(title_series("Vol. 3"), None);
        assert_eq!(title_series("Volcano Love"), None);
        assert_eq!(query_volume("marry me vol 3").as_deref(), Some("3"));
        assert_eq!(query_volume("Kurosawa, Vol. 01").as_deref(), Some("1"));
        assert_eq!(query_volume("Hot & Ready Delivery"), None);
    }

    #[test]
    fn dates_and_authors() {
        assert_eq!(full_date("2pm August 6th, 2026"), "2026-08-06");
        assert_eq!(full_date("May 1st 2024"), "2024-05-01");
        assert_eq!(full_date("January 2027"), "");
        assert!(author_matches(
            &["Hiroyoshi Kira".to_string()],
            "kira hiroyoshi"
        ));
        assert!(!author_matches(&["Hiroyoshi Kira".to_string()], ""));
    }
}
