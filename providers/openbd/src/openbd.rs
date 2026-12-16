//! openBD: ONIX records by ISBN, with the publisher's own description, cover, C-code and exact
//! release date where the publisher supplies them.

use std::collections::HashMap;

use serde_json::Value;

use crate::upstream::{fetch, http_client, Gate, UpstreamError};

const MAX_BODY_BYTES: usize = 4 << 20;

/// The part of an openBD record the provider reads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Record {
    pub isbn: String,
    pub title: String,
    pub subtitle: String,
    pub volume: String,
    pub contributors: Vec<Contributor>,
    pub publisher: String,
    /// `YYYYMMDD` or `YYYYMM`, as openBD writes it.
    pub pub_date: String,
    pub pages: Option<u32>,
    /// The Japanese book trade's C-code without its `C`, such as `0979`.
    pub ccode: String,
    pub description: String,
    pub cover: String,
    /// ONIX's three-letter code, such as `jpn`.
    pub language: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Contributor {
    pub name: String,
    /// ONIX roles, such as `A01` (author) or `A38` (original author).
    pub roles: Vec<String>,
}

pub struct Client {
    base: String,
    http: reqwest::Client,
    gate: Gate,
}

impl Client {
    pub fn new(base: &str, user_agent: &str, gate: Gate) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
            http: http_client(user_agent),
            gate,
        }
    }

    /// The records openBD has for these ISBN-13s, in one request, keyed by ISBN.
    pub async fn get(&self, isbns: &[String]) -> Result<HashMap<String, Record>, UpstreamError> {
        if isbns.is_empty() {
            return Ok(HashMap::new());
        }
        let _permit = self.gate.enter().await?;
        let request = self
            .http
            .get(format!("{}/v1/get", self.base))
            .query(&[("isbn", isbns.join(","))])
            .header("Accept", "application/json");
        let body = fetch(request, "openBD", MAX_BODY_BYTES).await?;
        let answer: Value = serde_json::from_slice(&body)
            .map_err(|error| UpstreamError::Failed(format!("openBD answer unreadable: {error}")))?;
        let Value::Array(entries) = answer else {
            return Err(UpstreamError::Failed("openBD answer is not a list".into()));
        };
        Ok(entries
            .iter()
            .filter_map(parse_record)
            .map(|record| (record.isbn.clone(), record))
            .collect())
    }
}

/// One entry of an openBD answer; `null` for an ISBN openBD does not have.
pub fn parse_record(raw: &Value) -> Option<Record> {
    let summary = raw.get("summary")?;
    let onix = raw.get("onix").unwrap_or(&Value::Null);
    let detail = onix.get("DescriptiveDetail").unwrap_or(&Value::Null);
    let collateral = onix.get("CollateralDetail").unwrap_or(&Value::Null);
    let publishing = onix.get("PublishingDetail").unwrap_or(&Value::Null);

    // ONIX allows one title element or a list of them.
    let title_element = detail
        .pointer("/TitleDetail/TitleElement")
        .map(|element| match element {
            Value::Array(list) => list.first().unwrap_or(&Value::Null),
            one => one,
        })
        .unwrap_or(&Value::Null);

    let isbn = text(summary.get("isbn"));
    if isbn.is_empty() {
        return None;
    }
    Some(Record {
        title: first_text(&[
            title_element.pointer("/TitleText/content"),
            summary.get("title"),
        ]),
        subtitle: text(title_element.pointer("/Subtitle/content")),
        volume: text(summary.get("volume")),
        contributors: list(detail.get("Contributor"))
            .iter()
            .map(|c| Contributor {
                name: text(c.pointer("/PersonName/content")),
                roles: list(c.get("ContributorRole"))
                    .iter()
                    .map(|role| text(Some(role)))
                    .collect(),
            })
            .filter(|c| !c.name.is_empty())
            .collect(),
        publisher: first_text(&[
            publishing.pointer("/Imprint/ImprintName"),
            summary.get("publisher"),
        ]),
        pub_date: publishing_date(publishing, summary),
        pages: list(detail.get("Extent"))
            .iter()
            .find(|e| text(e.get("ExtentType")) == "11")
            .and_then(|e| text(e.get("ExtentValue")).parse().ok())
            .filter(|pages| *pages > 0),
        ccode: list(detail.get("Subject"))
            .iter()
            .find(|s| text(s.get("SubjectSchemeIdentifier")) == "78")
            .map(|s| text(s.get("SubjectCode")))
            .unwrap_or_default(),
        description: description(collateral),
        cover: cover(collateral, summary),
        language: list(detail.get("Language"))
            .iter()
            .find(|l| text(l.get("LanguageRole")) == "01")
            .map(|l| text(l.get("LanguageCode")))
            .unwrap_or_default(),
        isbn,
    })
}

/// The release date (role 01), else the month it was published in (role 11).
fn publishing_date(publishing: &Value, summary: &Value) -> String {
    let dates = list(publishing.get("PublishingDate"));
    let by_role = |role: &str| {
        dates
            .iter()
            .find(|d| text(d.get("PublishingDateRole")) == role)
            .map(|d| text(d.get("Date")))
            .filter(|date| !date.is_empty())
    };
    by_role("01")
        .or_else(|| by_role("11"))
        .unwrap_or_else(|| text(summary.get("pubdate")))
}

/// The long description (text type 03), else the short one (02); the general audience's version
/// of either first. Type 04 is the table of contents, not a description.
fn description(collateral: &Value) -> String {
    let texts = list(collateral.get("TextContent"));
    for kind in ["03", "02"] {
        let mut of_kind: Vec<&Value> = texts
            .iter()
            .filter(|t| text(t.get("TextType")) == kind)
            .collect();
        of_kind.sort_by_key(|t| text(t.get("ContentAudience")) != "00");
        if let Some(found) = of_kind
            .iter()
            .map(|t| text(t.get("Text")))
            .find(|t| !t.is_empty())
        {
            return found;
        }
    }
    String::new()
}

fn cover(collateral: &Value, summary: &Value) -> String {
    let linked = list(collateral.get("SupportingResource"))
        .iter()
        .filter(|r| text(r.get("ResourceContentType")) == "01")
        .flat_map(|r| list(r.get("ResourceVersion")))
        .map(|v| text(v.get("ResourceLink")))
        .find(|link| !link.is_empty());
    let url = first_text(&[summary.get("cover")]);
    let url = if url.is_empty() {
        linked.unwrap_or_default()
    } else {
        url
    };
    if url.starts_with("https://") || url.starts_with("http://") {
        url
    } else {
        String::new()
    }
}

fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn first_text(values: &[Option<&Value>]) -> String {
    values
        .iter()
        .map(|value| text(*value))
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

fn list(value: Option<&Value>) -> &[Value] {
    value
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(json: &str) -> Record {
        let answer: Value = serde_json::from_str(json).unwrap();
        parse_record(&answer[0]).expect("a record")
    }

    #[test]
    fn reads_a_publisher_supplied_record() {
        let record = fixture(include_str!("../testdata/openbd-9784434208423.json"));
        assert_eq!(record.title, "異世界でカフェを開店しました。1");
        assert_eq!(record.publisher, "アルファポリス");
        assert_eq!(record.pub_date, "20150901");
        assert_eq!(record.pages, Some(192));
        assert_eq!(record.ccode, "0979");
        assert_eq!(record.language, "jpn");
        assert_eq!(record.cover, "https://cover.openbd.jp/9784434208423.jpg");
        assert!(record.description.starts_with("レジーナCOMICS創刊第2弾!!"));
        assert_eq!(
            record
                .contributors
                .iter()
                .map(|c| (c.name.as_str(), c.roles[0].as_str()))
                .collect::<Vec<_>>(),
            [("野口芽衣", "A01"), ("甘沢林檎", "A38")]
        );
    }

    #[test]
    fn reads_a_catalogue_derived_record() {
        // Most manga in openBD now carry the NDL's data: no cover, no description, and the only
        // text is the table of contents.
        let record = fixture(include_str!("../testdata/openbd-9784088817804.json"));
        assert_eq!(record.title, "チェンソーマン = Chain saw man 1");
        assert_eq!(record.pub_date, "201903");
        assert_eq!(record.description, "");
        assert_eq!(record.cover, "");
        assert_eq!(record.pages, None);
        assert_eq!(record.contributors[0].name, "藤本, タツキ");
    }

    #[test]
    fn a_missing_isbn_is_null() {
        assert_eq!(parse_record(&Value::Null), None);
    }
}
