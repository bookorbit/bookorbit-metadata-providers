use crate::author_normalizer::normalize_author_names;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BookMetadata {
    pub media_type: &'static str,
    pub provider_id: String,
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub subtitle: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rating: Option<f64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub isbn: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language_code: Option<&'static str>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub published_date: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub cover_width: u32,
    #[serde(skip_serializing_if = "is_zero")]
    pub cover_height: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SeriesEntry {
    pub series: String,
    pub sequence: String,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Yes24Envelope {
    #[serde(default)]
    pub success: bool,
    pub error_code: Option<String>,
    #[serde(default)]
    pub data: Option<Yes24Data>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct Yes24Data {
    #[serde(default)]
    pub items: Vec<Yes24Item>,
    #[serde(default)]
    pub current_page: u32,
    #[serde(default)]
    pub page_size: u32,
    #[serde(default)]
    pub total_count: u64,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Yes24Item {
    #[serde(default)]
    pub item_id: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub sub_title: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub goods_type: String,
    #[serde(default)]
    pub goods_sort_nm: String,
    #[serde(default)]
    pub adult_yn: String,
    #[serde(default)]
    pub publisher: String,
    #[serde(default)]
    pub isbn10: String,
    #[serde(default)]
    pub isbn13: String,
    #[serde(default, deserialize_with = "deserialize_optional_u32")]
    pub pages: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub star_score: Option<f64>,
    #[serde(default)]
    pub series_name: String,
    #[serde(default)]
    pub publish_date: String,
    #[serde(default)]
    pub cover: String,
    #[serde(default)]
    pub link: String,
    #[serde(default)]
    pub content_detail: Option<ContentDetail>,
    #[serde(default)]
    pub series: Vec<Yes24Series>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentDetail {
    pub book_introduction: Option<String>,
    pub book_summary: Option<String>,
    pub table_of_contents: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct Yes24Series {
    #[serde(default)]
    pub series_id: u64,
    #[serde(default)]
    pub series_name: String,
}

impl Yes24Item {
    pub fn is_supported_media(&self) -> bool {
        let category = format!("{} {}", self.goods_type, self.goods_sort_nm);
        !category.contains("오디오북")
    }

    pub fn provider_id(&self) -> String {
        // BookOrbit stores the provider's native ID, without a provider-name prefix.
        // YES24 exposes this stable numeric identifier as itemId.
        self.item_id.to_string()
    }

    pub fn into_metadata(self) -> BookMetadata {
        let provider_id = self.provider_id();
        let published_date = normalize_date(&self.publish_date);
        let published_year = published_date.get(..4).unwrap_or_default().to_string();
        let authors = split_authors(&self.author);
        let subtitle = self.sub_title.trim().to_string();
        let description = self
            .content_detail
            .and_then(|content| {
                content
                    .book_introduction
                    .filter(|value| !strip_html(value).trim().is_empty())
                    .or(content.book_summary)
            })
            .map(|value| strip_html(&value))
            .unwrap_or_default();
        // BookOrbit metadata uses a single series entry for this provider.
        // Prefer the first non-empty series from YES24's series array.
        let first_series = self
            .series
            .into_iter()
            .find(|item| !item.series_name.trim().is_empty())
            .map(|item| item.series_name.trim().to_string())
            .or_else(|| {
                let name = self.series_name.trim();
                if name.is_empty() {
                    None
                } else {
                    Some(name.to_string())
                }
            });
        let series = first_series
            .into_iter()
            .map(|name| SeriesEntry {
                series: name,
                sequence: String::new(),
            })
            .collect();

        let genres = if self.goods_sort_nm.trim().is_empty() {
            Vec::new()
        } else {
            vec![self.goods_sort_nm.trim().to_string()]
        };

        let (isbn13, isbn10) =
            pick_isbns(&[self.isbn13.clone(), self.isbn10.clone()], &self.isbn13);

        let isbn13_was_provided = is_valid_isbn13(&normalize_isbn(&self.isbn13));

        let isbn = if isbn13_was_provided && !isbn13.is_empty() {
            isbn13
        } else if !isbn10.is_empty() {
            isbn10
        } else {
            isbn13
        };

        let category = format!("{} {}", self.goods_type, self.goods_sort_nm);
        let media_type = if category.contains("만화")
            && !category.contains("국내도서-만화/라이트노벨-라이트노벨")
        {
            "comic"
        } else {
            "book"
        };
        let rating = self.star_score.map(|score| (score / 2.0).clamp(0.0, 5.0));
        BookMetadata {
            media_type,
            provider_id,
            title: self.title.trim().to_string(),
            subtitle,
            authors,
            publisher: self.publisher.trim().to_string(),
            published_year,
            description,
            cover: prefer_large_cover(&self.cover),
            genres,
            series,
            pages: self.pages,
            rating,
            isbn,
            // YES24 does not provide edition-level language metadata.
            language_code: None,
            published_date,
            cover_width: 0,
            cover_height: 0,
            url: if self.link.trim().is_empty() && self.item_id > 0 {
                format!("https://www.yes24.com/product/goods/{}", self.item_id)
            } else {
                self.link
            },
        }
    }
}

fn deserialize_optional_u32<'de, D>(deserializer: D) -> Result<Option<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| match value {
        serde_json::Value::Number(number) => number.as_u64().and_then(|n| u32::try_from(n).ok()),
        serde_json::Value::String(text) => text.trim().parse::<u32>().ok(),
        _ => None,
    }))
}

fn deserialize_optional_f64<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value
        .and_then(|value| match value {
            serde_json::Value::Number(number) => number.as_f64(),
            serde_json::Value::String(text) => text.trim().parse::<f64>().ok(),
            _ => None,
        })
        .filter(|score| score.is_finite()))
}

pub fn normalize_isbn(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == 'X' || *c == 'x')
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

pub fn to_isbn13(isbn: &str) -> String {
    let isbn = normalize_isbn(isbn);
    if isbn.len() == 13 && is_valid_isbn13(&isbn) {
        return isbn;
    }
    // A 979 ISBN-13 cannot be inferred from ISBN-10. ISBN-10 lookup must use
    // the upstream ISBN-10 search path and retain the ISBN-13 actually returned.
    if isbn.len() != 10 || !is_valid_isbn10(&isbn) {
        return String::new();
    }
    let mut digits = format!("978{}", &isbn[..9]);
    let sum: u32 = digits
        .chars()
        .enumerate()
        .map(|(index, ch)| ch.to_digit(10).unwrap_or(0) * if index % 2 == 0 { 1 } else { 3 })
        .sum();
    digits.push(char::from_digit((10 - sum % 10) % 10, 10).unwrap());
    digits
}

pub fn is_valid_isbn10(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 10
        || !bytes[..9].iter().all(|byte| byte.is_ascii_digit())
        || !(bytes[9].is_ascii_digit() || bytes[9] == b'X')
        || bytes[..9] == *b"000000000"
    {
        return false;
    }
    let sum: u32 = bytes
        .iter()
        .enumerate()
        .map(|(i, byte)| {
            let digit = if *byte == b'X' {
                10
            } else {
                (*byte - b'0') as u32
            };
            digit * (10 - i as u32)
        })
        .sum();
    sum.is_multiple_of(11)
}

pub fn is_valid_isbn13(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 13
        || !bytes.iter().all(|byte| byte.is_ascii_digit())
        || (!value.starts_with("978") && !value.starts_with("979"))
        || bytes[3..12] == *b"000000000"
    {
        return false;
    }
    let sum: u32 = bytes[..12]
        .iter()
        .enumerate()
        .map(|(i, byte)| (*byte - b'0') as u32 * if i % 2 == 0 { 1 } else { 3 })
        .sum();
    (10 - sum % 10) % 10 == (bytes[12] - b'0') as u32
}

fn list_contains_isbn(valid: &[String], preferred: &str) -> bool {
    let preferred = normalize_isbn(preferred);
    valid.iter().any(|candidate| {
        candidate == &preferred
            || (preferred.len() == 13 && candidate.len() == 10 && to_isbn13(candidate) == preferred)
            || (preferred.len() == 10
                && candidate.len() == 13
                && to_isbn13(&preferred) == *candidate)
    })
}

/// Prefer the ISBN the client searched for when it identifies the same edition,
/// while retaining the ISBN-10 explicitly supplied by YES24.
fn pick_isbns(list: &[String], preferred: &str) -> (String, String) {
    let valid: Vec<String> = list
        .iter()
        .map(|candidate| normalize_isbn(candidate))
        .filter(|isbn| is_valid_isbn10(isbn) || is_valid_isbn13(isbn))
        .collect();

    let preferred = normalize_isbn(preferred);

    let mut isbn13 = String::new();

    if !preferred.is_empty() && list_contains_isbn(&valid, &preferred) {
        if preferred.len() == 13 {
            isbn13 = preferred.clone();
        } else if let Some(actual_isbn13) = valid.iter().find(|isbn| isbn.len() == 13) {
            isbn13 = actual_isbn13.clone();
        }
    }

    if isbn13.is_empty() {
        if let Some(first) = valid
            .iter()
            .find(|isbn| isbn.len() == 13 && is_valid_isbn13(isbn))
        {
            isbn13 = first.clone();
        } else if let Some(first) = valid
            .iter()
            .find(|isbn| isbn.len() == 10 && is_valid_isbn10(isbn))
        {
            isbn13 = to_isbn13(first);
        }
    }

    // Preserve the actual ISBN-10 supplied by YES24.
    // A 979 ISBN-13 cannot be converted back to ISBN-10.
    let isbn10 = valid
        .iter()
        .find(|isbn| {
            isbn.len() == 10
                && (isbn13.is_empty() || isbn13.starts_with("979") || to_isbn13(isbn) == isbn13)
        })
        .cloned()
        .unwrap_or_default();

    (isbn13, isbn10)
}

fn normalize_date(value: &str) -> String {
    let value = value.trim();
    if value.len() == 8 && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return format!("{}-{}-{}", &value[..4], &value[4..6], &value[6..8]);
    }
    if value.len() >= 10 {
        let date = &value[..10];
        if date.as_bytes().get(4) == Some(&b'-') && date.as_bytes().get(7) == Some(&b'-') {
            return date.to_string();
        }
    }
    value.to_string()
}

fn prefer_large_cover(value: &str) -> String {
    let value = value.trim();
    if let Some(base) = value.strip_suffix("/L") {
        format!("{base}/XL")
    } else {
        value.to_string()
    }
}

fn split_authors(value: &str) -> Vec<String> {
    let contributors: Vec<&str> = value
        .split(['/', ',', ';', '|', '\n', '\r'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    let filtered = contributors
        .into_iter()
        .filter(|part| {
            !(part.ends_with("역")
                || part.ends_with("감수")
                || part.ends_with("번역")
                || part.ends_with("옮김")
                || (part.ends_with("그림") && !part.ends_with("글그림")))
        })
        .collect::<Vec<_>>()
        .join("/");
    normalize_author_names(&filtered)
}

fn strip_html(value: &str) -> String {
    let normalized = value
        .replace("</p>", "\n")
        .replace("</P>", "\n")
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("</div>", "\n")
        .replace("</li>", "\n");
    let mut output = String::with_capacity(normalized.len());
    let mut in_tag = false;

    for character in normalized.chars() {
        match character {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => output.push(character),
            _ => {}
        }
    }

    output
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&#39;", "'")
        .replace("&quot;", "\"")
        .split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isbn10_979_pair_uses_actual_isbn13_from_yes24() {
        let (isbn13, isbn10) = pick_isbns(
            &["9791168340770".to_string(), "1168340772".to_string()],
            "1168340772",
        );
        assert_eq!(isbn13, "9791168340770");
        assert_eq!(isbn10, "1168340772");
        assert_eq!(to_isbn13("1168340772"), "9781168340771");
    }

    #[test]
    fn yes24_envelope_accepts_null_data_as_empty_result() {
        let envelope: Yes24Envelope =
            serde_json::from_str(r#"{"success":true,"message":"","errorCode":null,"data":null}"#)
                .unwrap();
        assert!(envelope.data.is_none());
    }

    #[test]
    fn into_metadata_prefers_isbn13_when_both_isbns_are_available() {
        let item = Yes24Item {
            isbn10: "1168340772".to_string(),
            isbn13: "9791168340770".to_string(),
            ..Default::default()
        };

        let metadata = item.into_metadata();

        assert_eq!(metadata.isbn, "9791168340770");
    }

    #[test]
    fn into_metadata_falls_back_to_isbn10_when_isbn13_is_missing() {
        let item = Yes24Item {
            isbn10: "1168340772".to_string(),
            ..Default::default()
        };

        let metadata = item.into_metadata();

        assert_eq!(metadata.isbn, "1168340772");
    }

    #[test]
    fn does_not_pair_unrelated_isbn10_and_isbn13() {
        let (isbn13, isbn10) = pick_isbns(
            &["9788966260959".to_string(), "1168340772".to_string()],
            "9788966260959",
        );

        assert_eq!(isbn13, "9788966260959");
        assert_eq!(isbn10, "");
    }

    #[test]
    fn maps_extended_yes24_item() {
        let item: Yes24Item = serde_json::from_str(r#"{
          "itemId":12345678,"title":"클린 코드","subTitle":"애자일 소프트웨어 장인 정신",
          "author":"로버트 C. 마틴","publisher":"인사이트","isbn10":"8966260957","isbn13":"9788966260959",
          "pages":"584","starScore":9.2,"goodsSortNm":"컴퓨터/IT",
          "publishDate":"2013-12-24","cover":"https://image.yes24.com/goods/12345678/L",
          "link":"https://www.yes24.com/product/goods/12345678",
          "contentDetail":{"bookIntroduction":"소개","bookSummary":null,"tableOfContents":"1장"},
          "seriesName":"마틴 파울러 시리즈",
          "series":[
            {"seriesId":10001,"seriesName":"마틴 파울러 시리즈"},
            {"seriesId":10002,"seriesName":"다른 시리즈"}
          ]
        }"#).unwrap();
        let book = item.into_metadata();
        assert_eq!(book.provider_id, "12345678");
        assert_eq!(book.title, "클린 코드");
        assert_eq!(book.subtitle, "애자일 소프트웨어 장인 정신");
        assert_eq!(book.authors, ["로버트 C. 마틴"]);
        assert_eq!(book.published_date, "2013-12-24");
        assert_eq!(book.language_code, None);
        assert!(serde_json::to_value(&book)
            .unwrap()
            .get("languageCode")
            .is_none());
        assert_eq!(book.cover, "https://image.yes24.com/goods/12345678/XL");
        assert_eq!(book.published_year, "2013");
        assert_eq!(book.description, "소개");
        assert_eq!(book.series[0].series, "마틴 파울러 시리즈");
        assert_eq!(
            serde_json::to_value(&book.series).unwrap()[0]["sequence"],
            ""
        );
        assert_eq!(book.pages, Some(584));
        assert_eq!(book.rating, Some(4.6));
        assert_eq!(book.isbn, "9788966260959");
        assert_eq!(book.genres, ["컴퓨터/IT"]);
    }

    #[test]
    fn captured_item_116599423_maps_compact_date_and_xl_cover() {
        for fixture in [
            include_str!("../testdata/response-search.json"),
            include_str!("../testdata/response-detail-ItemId.json"),
            include_str!("../testdata/response-detail-isbn13.json"),
        ] {
            let envelope: Yes24Envelope = serde_json::from_str(fixture).unwrap();
            let item = envelope
                .data
                .map(|data| data.items)
                .unwrap_or_default()
                .into_iter()
                .find(|item| item.item_id == 116599423)
                .unwrap();
            let book = item.into_metadata();
            assert_eq!(book.published_date, "2022-12-28");
            assert_eq!(book.published_year, "2022");
            assert_eq!(book.cover, "https://image.yes24.com/goods/116599423/XL");
        }
    }

    #[test]
    fn normalizes_compact_dates_and_preserves_iso_dates() {
        assert_eq!(normalize_date("20221228"), "2022-12-28");
        assert_eq!(normalize_date("2022-12-28"), "2022-12-28");
    }

    #[test]
    fn prefers_xl_cover_and_preserves_other_urls() {
        assert_eq!(
            prefer_large_cover("https://image.yes24.com/goods/116599423/L"),
            "https://image.yes24.com/goods/116599423/XL"
        );
        assert_eq!(
            prefer_large_cover("https://example.com/cover.jpg"),
            "https://example.com/cover.jpg"
        );
    }

    #[test]
    fn classifies_comics_and_omits_audiobooks() {
        let comic: Yes24Item = serde_json::from_str(
            r#"{"itemId":183793937,"goodsType":"eBook","goodsSortNm":"eBook-만화"}"#,
        )
        .unwrap();
        let audiobook: Yes24Item = serde_json::from_str(
            r#"{"itemId":178395884,"goodsType":"오디오북","goodsSortNm":"오디오북"}"#,
        )
        .unwrap();
        assert!(comic.is_supported_media());
        assert_eq!(comic.into_metadata().media_type, "comic");
        assert!(!audiobook.is_supported_media());
    }

    #[test]
    fn splits_yes24_contributors_separated_by_slashes() {
        let authors = split_authors("기시미 이치로,고가 후미타케 저/전경아 역/김정운 감수");
        assert_eq!(authors, ["기시미 이치로", "고가 후미타케"]);
    }

    #[test]
    fn description_strips_html_and_excludes_contents() {
        let item: Yes24Item = serde_json::from_str(r#"{"title":"x","goodsType":"만화","contentDetail":{"bookIntroduction":"<p>소개</p>","tableOfContents":"<b>목차</b>"}}"#).unwrap();
        let book = item.into_metadata();
        assert_eq!(book.description, "소개");
        assert_eq!(book.media_type, "comic");
    }

    #[test]
    fn prefers_isbn13_and_converts_matching_isbn10() {
        let (isbn13, isbn10) = pick_isbns(
            &["8966260950".to_string(), "9788966260959".to_string()],
            "8966260950",
        );
        assert_eq!(isbn13, "9788966260959");
        assert_eq!(isbn10, "8966260950");
    }

    #[test]
    fn handles_null_extended_fields_and_missing_item_id() {
        let item: Yes24Item = serde_json::from_str(
            r#"{"title":"테스트","author":"A, B","contentDetail":null,"series":[]}"#,
        )
        .unwrap();
        let book = item.into_metadata();
        assert_eq!(book.authors, ["A", "B"]);
        assert!(book.description.is_empty());
        assert_eq!(book.provider_id, "0");
    }
}
