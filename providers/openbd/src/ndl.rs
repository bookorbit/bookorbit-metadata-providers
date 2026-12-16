//! NDL Search (国立国会図書館サーチ) OpenSearch: the title search behind the provider, and the
//! catalogue record that gives most books their volume, page count and classification.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::mapping::{normalize_isbn, to_isbn13};
use crate::upstream::{fetch, http_client, Gate, UpstreamError};

const MAX_BODY_BYTES: usize = 4 << 20;
const DC: &str = "http://purl.org/dc/elements/1.1/";
const DCNDL: &str = "http://ndl.go.jp/dcndl/terms/";
const DCTERMS: &str = "http://purl.org/dc/terms/";
const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";
/// The NDL's own catalogue. Other data providers in NDL Search have other licences and less
/// regular records.
const NDL_CATALOGUE: &str = "iss-ndl-opac";
/// Records seen in a search are kept this long, so the lookup that usually follows a search does
/// not wait on NDL Search a second time.
const CACHE_TTL: Duration = Duration::from_secs(6 * 60 * 60);
const CACHE_MAX: usize = 5000;

/// The part of an NDL catalogue record the provider reads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Record {
    pub title: String,
    pub volume: String,
    pub volume_title: String,
    pub creators: Vec<String>,
    pub publishers: Vec<String>,
    pub publication_place: String,
    pub year: String,
    pub issued: String,
    pub extent: String,
    pub isbns: Vec<String>,
    /// The newest NDC edition the record is classified in.
    pub ndc: String,
    pub genres: Vec<String>,
    pub subjects: Vec<String>,
    pub link: String,
}

impl Record {
    /// The record's first valid ISBN, as ISBN-13.
    pub fn isbn13(&self) -> String {
        self.isbns
            .iter()
            .map(|isbn| normalize_isbn(isbn))
            .find(|isbn| !isbn.is_empty())
            .map(|isbn| to_isbn13(&isbn))
            .unwrap_or_default()
    }

    fn has_isbn(&self, isbn13: &str) -> bool {
        self.isbns.iter().any(|isbn| {
            let isbn = normalize_isbn(isbn);
            !isbn.is_empty() && to_isbn13(&isbn) == isbn13
        })
    }
}

pub struct Client {
    base: String,
    http: reqwest::Client,
    gate: Gate,
    seen: Mutex<HashMap<String, (Instant, Record)>>,
}

impl Client {
    pub fn new(base: &str, user_agent: &str, gate: Gate) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
            http: http_client(user_agent),
            gate,
            seen: Mutex::new(HashMap::new()),
        }
    }

    /// Books whose title has every word of `title`, by `creator` when one is given. NDL indexes a
    /// volume's number with its title, so "チェンソーマン 3" finds volume 3.
    pub async fn search(
        &self,
        title: &str,
        creator: &str,
        count: usize,
    ) -> Result<Vec<Record>, UpstreamError> {
        let count = count.to_string();
        let mut query = vec![
            ("title", title),
            ("mediatype", "books"),
            ("dpid", NDL_CATALOGUE),
            ("cnt", count.as_str()),
        ];
        if !creator.is_empty() {
            query.push(("creator", creator));
        }
        let records = self.get(&query).await?;
        self.remember(&records);
        Ok(records)
    }

    /// The catalogue record of the book with this ISBN-13, if the NDL has one.
    pub async fn by_isbn(&self, isbn13: &str) -> Result<Option<Record>, UpstreamError> {
        if let Some(record) = self.recall(isbn13) {
            return Ok(Some(record));
        }
        let records = self
            .get(&[("isbn", isbn13), ("dpid", NDL_CATALOGUE)])
            .await?;
        let record = records.into_iter().find(|r| r.has_isbn(isbn13));
        if let Some(record) = &record {
            self.remember(std::slice::from_ref(record));
        }
        Ok(record)
    }

    async fn get(&self, query: &[(&str, &str)]) -> Result<Vec<Record>, UpstreamError> {
        let _permit = self.gate.enter().await?;
        let request = self
            .http
            .get(format!("{}/api/opensearch", self.base))
            .query(query);
        let body = fetch(request, "NDL Search", MAX_BODY_BYTES).await?;
        let text = String::from_utf8(body)
            .map_err(|error| UpstreamError::Failed(format!("NDL Search: {error}")))?;
        parse_feed(&text)
    }

    #[cfg(test)]
    pub fn gate(&self) -> &Gate {
        &self.gate
    }

    fn recall(&self, isbn13: &str) -> Option<Record> {
        let seen = self.seen.lock().expect("cache lock poisoned");
        seen.get(isbn13)
            .filter(|(at, _)| at.elapsed() < CACHE_TTL)
            .map(|(_, record)| record.clone())
    }

    fn remember(&self, records: &[Record]) {
        let mut seen = self.seen.lock().expect("cache lock poisoned");
        if seen.len() + records.len() > CACHE_MAX {
            seen.retain(|_, (at, _)| at.elapsed() < CACHE_TTL);
            if seen.len() + records.len() > CACHE_MAX {
                seen.clear();
            }
        }
        for record in records {
            let isbn = record.isbn13();
            if !isbn.is_empty() {
                seen.insert(isbn, (Instant::now(), record.clone()));
            }
        }
    }
}

/// Reads an OpenSearch answer. NDL Search answers some refusals with a 200 and an `<error>`
/// document, such as `<code>429</code>` when too many requests are in flight.
pub fn parse_feed(xml: &str) -> Result<Vec<Record>, UpstreamError> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|error| UpstreamError::Failed(format!("NDL Search answer unreadable: {error}")))?;
    let root = doc.root_element();
    if root.has_tag_name("error") {
        let child = |name: &str| {
            root.children()
                .find(|n| n.has_tag_name(name))
                .and_then(|n| n.text())
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        return Err(match child("code").as_str() {
            "429" | "503" => UpstreamError::RateLimited {
                retry_after_seconds: 30,
            },
            code => UpstreamError::Failed(format!("NDL Search error {code}: {}", child("message"))),
        });
    }
    if !root.has_tag_name("rss") {
        return Err(UpstreamError::Failed(format!(
            "NDL Search answered <{}>",
            root.tag_name().name()
        )));
    }
    Ok(root
        .descendants()
        .filter(|n| n.has_tag_name("item"))
        .map(parse_item)
        .collect())
}

fn parse_item(item: roxmltree::Node) -> Record {
    let mut record = Record::default();
    let (mut ndc10, mut ndc9, mut ndc8) = (String::new(), String::new(), String::new());
    for node in item.children().filter(roxmltree::Node::is_element) {
        let text = node.text().unwrap_or_default().trim().to_string();
        let kind = node.attribute((XSI, "type")).unwrap_or_default();
        let name = node.tag_name();
        match (name.namespace().unwrap_or_default(), name.name()) {
            ("", "link") => record.link = text,
            (DC, "title") if record.title.is_empty() => record.title = text,
            (DCNDL, "volume") if record.volume.is_empty() => record.volume = text,
            (DCNDL, "volumeTitle") if record.volume_title.is_empty() => record.volume_title = text,
            (DC, "creator") => push_unique(&mut record.creators, text),
            (DC, "publisher") => push_unique(&mut record.publishers, text),
            (DCNDL, "publicationPlace") => record.publication_place = text,
            (DC, "date") => record.year = text,
            (DCTERMS, "issued") => record.issued = text,
            (DC, "extent") if record.extent.is_empty() => record.extent = text,
            (DC, "identifier") if kind == "dcndl:ISBN" || kind == "dcndl:ISBN13" => {
                push_unique(&mut record.isbns, text)
            }
            (DC, "subject") => match kind {
                "dcndl:NDC10" => ndc10 = text,
                "dcndl:NDC9" => ndc9 = text,
                "dcndl:NDC8" => ndc8 = text,
                "" => push_unique(&mut record.subjects, text),
                _ => {}
            },
            (DCNDL, "genre") => push_unique(&mut record.genres, text),
            _ => {}
        }
    }
    record.ndc = [ndc10, ndc9, ndc8]
        .into_iter()
        .find(|ndc| !ndc.is_empty())
        .unwrap_or_default();
    record
}

fn push_unique(list: &mut Vec<String>, value: String) {
    if !value.is_empty() && !list.contains(&value) {
        list.push(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_volume_record() {
        let records = parse_feed(include_str!("../testdata/ndl-title-chainsaw-man-3.xml")).unwrap();
        assert_eq!(records.len(), 2);
        let japanese = &records[0];
        assert_eq!(japanese.title, "チェンソーマン");
        assert_eq!(japanese.volume, "3");
        assert_eq!(japanese.creators, ["藤本, タツキ"]);
        assert_eq!(japanese.publishers, ["集英社"]);
        assert_eq!(japanese.ndc, "726.1");
        assert_eq!(japanese.genres, ["漫画"]);
        assert_eq!(japanese.isbn13(), "9784088820163");
        assert!(japanese
            .link
            .starts_with("https://ndlsearch.ndl.go.jp/books/"));
        // The English edition is in the NDL's catalogue too, with its own volume title.
        assert_eq!(records[1].volume_title, "Kill Denji");
        assert_eq!(records[1].publication_place, "US");
    }

    #[test]
    fn reads_every_publisher_and_the_ndc9_class() {
        let records = parse_feed(include_str!("../testdata/ndl-isbn-9784434208423.xml")).unwrap();
        assert_eq!(records[0].publishers, ["アルファポリス", "星雲社 (発売)"]);
        assert_eq!(records[0].ndc, "726.1");
        assert_eq!(records[0].extent, "1冊");
        assert_eq!(records[0].issued, "2015.8");
    }

    #[test]
    fn an_empty_answer_is_no_records() {
        assert!(parse_feed(include_str!("../testdata/ndl-empty.xml"))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn an_error_document_is_a_refusal() {
        assert!(matches!(
            parse_feed(include_str!("../testdata/ndl-429.xml")),
            Err(UpstreamError::RateLimited { .. })
        ));
        assert!(matches!(
            parse_feed("<html>maintenance</html>"),
            Err(UpstreamError::Failed(_))
        ));
    }
}
