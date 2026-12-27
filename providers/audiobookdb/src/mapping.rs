use std::collections::HashSet;

use icu_normalizer::DecomposingNormalizerBorrowed;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

const MAX_DESCRIPTION_CHARS: usize = 50_000;
const MAX_IMAGE_DIMENSION: u64 = u32::MAX as u64;
/// Audible writes some credits into the name itself, as in "Shane Salk - producer".
const CREDIT_ROLES: [&str; 12] = [
    "adapter",
    "adaptor",
    "afterword",
    "contributor",
    "director",
    "editor",
    "foreword",
    "illustrator",
    "introduction",
    "narrator",
    "producer",
    "translator",
];

/// One record in the shape BookOrbit reads.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BookMetadata {
    pub provider_id: String,
    pub media_type: String,
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub subtitle: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub narrators: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub publisher: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub published_year: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub published_date: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cover: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_height: Option<u32>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub isbn10: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub isbn13: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub series: Vec<SeriesEntry>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub language_code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<u64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abridged: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesEntry {
    pub series: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sequence: Option<String>,
}

// ---------------------------------------------------------------------------
// AudiobookDB response shapes. Only fields the provider reads are declared;
// serde ignores the rest.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Book {
    pub id: Option<String>,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub description: Option<String>,
    #[serde(deserialize_with = "deserialize_lenient_bool")]
    pub is_hidden: Option<bool>,
    pub merged_into: Option<String>,
    pub matched_release_id: Option<String>,
    pub cover_image: Option<Image>,
    pub images: Vec<Image>,
    pub people: Vec<RolePerson>,
    pub series: Vec<SeriesRelation>,
    pub genres: Vec<Named>,
    pub releases: Vec<Release>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Release {
    pub id: Option<String>,
    #[serde(deserialize_with = "deserialize_lenient_bool")]
    pub is_hidden: Option<bool>,
    #[serde(deserialize_with = "deserialize_lenient_bool")]
    pub abridged: Option<bool>,
    pub isbn: Option<String>,
    pub duration: Option<Value>,
    pub release_date: Option<String>,
    pub language: Option<Named>,
    pub publishers: Option<Vec<Publisher>>,
    #[serde(deserialize_with = "deserialize_publisher_field")]
    pub publisher: Option<PublisherField>,
    pub people: Option<Vec<RolePerson>>,
    pub images: Option<Vec<Image>>,
    pub book: Option<BookRef>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BookRef {
    pub id: Option<String>,
    #[serde(deserialize_with = "deserialize_lenient_bool")]
    pub is_hidden: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Image {
    pub url: Option<String>,
    pub source_url: Option<String>,
    pub width: Option<Value>,
    pub height: Option<Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RolePerson {
    pub role: Option<Named>,
    pub name: Option<String>,
    pub person: Option<PersonRef>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PersonRef {
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Named {
    pub name: Option<String>,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SeriesRelation {
    pub ordinal: Option<String>,
    pub position: Option<SeriesPosition>,
    pub series: Option<SeriesRef>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct SeriesPosition {
    pub value: Option<String>,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct SeriesRef {
    pub title: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Publisher {
    pub name: Option<String>,
    pub credited_name: Option<String>,
}

#[derive(Debug, Clone)]
pub enum PublisherField {
    Text(String),
    Credit {
        credited_name: Option<String>,
        name: Option<String>,
    },
}

fn deserialize_lenient_bool<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| value.as_bool()))
}

fn deserialize_publisher_field<'de, D>(deserializer: D) -> Result<Option<PublisherField>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(Value::String(text)) => Some(PublisherField::Text(text)),
        Some(Value::Object(map)) => Some(PublisherField::Credit {
            credited_name: map
                .get("creditedName")
                .and_then(Value::as_str)
                .map(str::to_string),
            name: map.get("name").and_then(Value::as_str).map(str::to_string),
        }),
        _ => None,
    })
}

pub fn is_valid_id(id: &str) -> bool {
    id.len() == 12
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Maps a hydrated book and all of its visible releases. Returns empty when the
/// book is hidden or has no usable title, or when no visible release can be mapped.
pub fn map_book(book: &Book) -> Vec<BookMetadata> {
    map_book_with_limit(book, usize::MAX)
}

/// Maps at most `limit` visible, deduplicated releases from a hydrated book.
pub fn map_book_with_limit(book: &Book, limit: usize) -> Vec<BookMetadata> {
    if limit == 0 || book.is_hidden == Some(true) || non_empty(book.title.as_deref()).is_none() {
        return Vec::new();
    }
    let mut seen_release_ids = HashSet::new();
    let mut selected = Vec::new();
    for release in &book.releases {
        if selected.len() >= limit {
            break;
        }
        if release.is_hidden == Some(true) {
            continue;
        }
        let Some(release_id) = release
            .id
            .as_deref()
            .map(str::trim)
            .filter(|id| is_valid_id(id))
        else {
            continue;
        };
        if !seen_release_ids.insert(release_id.to_string()) {
            continue;
        }
        selected.push((release, release_id));
    }
    if selected.is_empty() {
        return Vec::new();
    }
    let Some(shared) = shared_fields(book) else {
        return Vec::new();
    };
    selected
        .into_iter()
        .map(|(release, release_id)| map_release(&shared, release, release_id))
        .collect()
}

/// Maps one requested visible release from a hydrated book without mapping its siblings.
pub fn map_release_by_id(book: &Book, release_id: &str) -> Option<BookMetadata> {
    if !is_valid_id(release_id)
        || book.is_hidden == Some(true)
        || non_empty(book.title.as_deref()).is_none()
    {
        return None;
    }
    let release = book.releases.iter().find(|release| {
        release.is_hidden != Some(true) && release.id.as_deref().map(str::trim) == Some(release_id)
    })?;
    let shared = shared_fields(book)?;
    Some(map_release(&shared, release, release_id))
}

struct SharedFields {
    title: String,
    subtitle: String,
    authors: Vec<String>,
    genres: Vec<String>,
    series: Vec<SeriesEntry>,
    description: String,
    book_cover: Option<Cover>,
}

fn shared_fields(book: &Book) -> Option<SharedFields> {
    if book.is_hidden == Some(true) {
        return None;
    }
    let title = non_empty(book.title.as_deref())?;
    Some(SharedFields {
        title: title.to_string(),
        subtitle: non_empty(book.subtitle.as_deref())
            .unwrap_or_default()
            .to_string(),
        authors: book_authors(book),
        genres: unique_titles(&book.genres),
        series: map_series(&book.series),
        description: book
            .description
            .as_deref()
            .map(html_to_text)
            .unwrap_or_default(),
        book_cover: book
            .cover_image
            .as_ref()
            .and_then(usable_image)
            .or_else(|| book.images.iter().find_map(usable_image)),
    })
}

fn map_release(shared: &SharedFields, release: &Release, release_id: &str) -> BookMetadata {
    let narrators = release
        .people
        .as_deref()
        .map(|people| role_names(people, "narrator"))
        .unwrap_or_default();
    let publisher = map_publisher(release);
    let (published_date, published_year) =
        normalize_date(release.release_date.as_deref()).unwrap_or_default();
    let language_code = release
        .language
        .as_ref()
        .and_then(|language| non_empty(language.name.as_deref()))
        .and_then(crate::languages::code)
        .unwrap_or_default()
        .to_string();
    let (isbn10, isbn13) = release.isbn.as_deref().map(parse_isbn).unwrap_or_default();
    let duration = release.duration.as_ref().and_then(parse_duration);
    let cover = release
        .images
        .as_deref()
        .and_then(|images| images.iter().find_map(usable_image))
        .or_else(|| shared.book_cover.clone());

    BookMetadata {
        provider_id: release_id.to_string(),
        media_type: "audiobook".to_string(),
        title: shared.title.clone(),
        subtitle: shared.subtitle.clone(),
        authors: shared.authors.clone(),
        narrators,
        publisher,
        published_year,
        published_date,
        description: shared.description.clone(),
        cover: cover
            .as_ref()
            .map(|cover| cover.url.clone())
            .unwrap_or_default(),
        cover_width: cover.as_ref().and_then(|cover| cover.width),
        cover_height: cover.as_ref().and_then(|cover| cover.height),
        isbn10,
        isbn13,
        genres: shared.genres.clone(),
        series: shared.series.clone(),
        language_code,
        duration,
        url: format!("https://audiobookdb.org/releases/{release_id}"),
        abridged: release.abridged,
    }
}

pub fn book_authors(book: &Book) -> Vec<String> {
    author_names(&book.people)
}

/// Credited authors. A name that carries another role is left out unless no other name remains.
pub fn author_names(people: &[RolePerson]) -> Vec<String> {
    let names = role_names(people, "author");
    let authors: Vec<String> = names
        .iter()
        .filter(|name| without_credit_role(name).is_none())
        .cloned()
        .collect();
    if !authors.is_empty() {
        return authors;
    }
    names
        .iter()
        .map(|name| without_credit_role(name).unwrap_or(name).to_string())
        .collect()
}

fn without_credit_role(name: &str) -> Option<&str> {
    let (base, role) = name.rsplit_once(" - ")?;
    let role = role.trim();
    CREDIT_ROLES
        .iter()
        .any(|known| role.eq_ignore_ascii_case(known))
        .then(|| base.trim_end())
        .filter(|base| !base.is_empty())
}

/// Whether `author`, as a library writes it, names one of the credited authors. The two often differ
/// in accents, "Last, First" order, initials or how much of the name is kept, so a credit matches
/// when every word of the shorter name is found in the longer one.
pub fn author_matches_request(author: &str, credited: &[String]) -> bool {
    let wanted = name_words(author);
    let credited: Vec<Vec<String>> = credited
        .iter()
        .map(|name| name_words(name))
        .filter(|words| !words.is_empty())
        .collect();
    wanted.is_empty()
        || credited.is_empty()
        || credited.iter().any(|credit| same_name(&wanted, credit))
}

fn same_name(left: &[String], right: &[String]) -> bool {
    // "Jean-Luc" and "Jeanluc" differ only in where the words break.
    if left.concat() == right.concat() {
        return true;
    }
    let (short, long) = if left.len() <= right.len() {
        (left, right)
    } else {
        (right, left)
    };
    // Initials alone name nobody, so at least one word has to be the same in full.
    short.iter().any(|word| long.contains(word))
        && short
            .iter()
            .all(|word| long.iter().any(|other| same_word(word, other)))
}

/// Equal, or one is the other's initial.
fn same_word(left: &str, right: &str) -> bool {
    left == right
        || (left.chars().count() == 1 && right.starts_with(left))
        || (right.chars().count() == 1 && left.starts_with(right))
}

/// The lowercase words of a name, without accents or punctuation.
fn name_words(name: &str) -> Vec<String> {
    let mut folded = String::with_capacity(name.len());
    for character in DecomposingNormalizerBorrowed::new_nfkd()
        .normalize(name)
        .chars()
        .flat_map(char::to_lowercase)
    {
        match character {
            // Accents, split off by the decomposition, and apostrophes do not break a word.
            '\u{0300}'..='\u{036f}' | '\'' | '\u{2018}' | '\u{2019}' => {}
            // Letters that do not decompose.
            '\u{00f8}' => folded.push('o'),
            '\u{0142}' => folded.push('l'),
            '\u{0111}' | '\u{00f0}' => folded.push('d'),
            '\u{0127}' => folded.push('h'),
            '\u{0131}' => folded.push('i'),
            '\u{00e6}' => folded.push_str("ae"),
            '\u{0153}' => folded.push_str("oe"),
            '\u{00df}' => folded.push_str("ss"),
            '\u{00fe}' => folded.push_str("th"),
            // Punctuation beyond ASCII: middle dots, dashes, curly quotes and the CJK comma.
            '\u{00b7}'
            | '\u{30fb}'
            | '\u{2010}'..='\u{2015}'
            | '\u{201c}'
            | '\u{201d}'
            | '\u{3001}' => folded.push(' '),
            other if other.is_ascii_punctuation() || other.is_whitespace() => folded.push(' '),
            other => folded.push(other),
        }
    }
    folded.split_whitespace().map(str::to_string).collect()
}

fn role_names(people: &[RolePerson], wanted_role: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for person in people {
        let role = person
            .role
            .as_ref()
            .and_then(|role| non_empty(role.name.as_deref()));
        if !role.is_some_and(|role| role.eq_ignore_ascii_case(wanted_role)) {
            continue;
        }
        let name = person
            .person
            .as_ref()
            .and_then(|person| non_empty(person.name.as_deref()))
            .or_else(|| non_empty(person.name.as_deref()));
        let Some(name) = name else {
            continue;
        };
        if seen.insert(name.to_string()) {
            names.push(name.to_string());
        }
    }
    names
}

fn unique_titles(genres: &[Named]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for genre in genres {
        let Some(title) = non_empty(genre.title.as_deref()) else {
            continue;
        };
        if seen.insert(title.to_string()) {
            names.push(title.to_string());
        }
    }
    names
}

fn map_series(relations: &[SeriesRelation]) -> Vec<SeriesEntry> {
    let mut seen = HashSet::new();
    let mut series = Vec::new();
    for relation in relations {
        let Some(name) = relation
            .series
            .as_ref()
            .and_then(|series| non_empty(series.title.as_deref()))
        else {
            continue;
        };
        if !seen.insert(name.to_string()) {
            continue;
        }
        series.push(SeriesEntry {
            series: name.to_string(),
            sequence: series_number(relation),
        });
    }
    series
}

fn series_number(relation: &SeriesRelation) -> Option<String> {
    if let Some(position) = relation.position.as_ref() {
        let label = non_empty(position.label.as_deref());
        let value = non_empty(position.value.as_deref());
        if let Some(sequence) = label.and_then(parse_series_number) {
            return Some(sequence);
        }
        if let Some(sequence) = value.and_then(parse_series_number) {
            return Some(sequence);
        }
        // A display label or a range is not a usable index, so ordinal must not
        // turn a range like "1-2" into its first number.
        if label.is_some() || value.is_some() {
            return None;
        }
    }
    non_empty(relation.ordinal.as_deref()).and_then(parse_series_number)
}

fn parse_series_number(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 20 {
        return None;
    }
    let bytes = raw.as_bytes();
    let mut dot = false;
    let mut digits_before = 0usize;
    let mut digits_after = 0usize;
    for byte in bytes {
        if byte.is_ascii_digit() {
            if dot {
                digits_after += 1;
            } else {
                digits_before += 1;
            }
        } else if *byte == b'.' && !dot && digits_before > 0 {
            dot = true;
        } else {
            return None;
        }
    }
    if digits_before == 0 || (dot && digits_after == 0) {
        return None;
    }
    Some(raw.to_string())
}

fn map_publisher(release: &Release) -> String {
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for publisher in release.publishers.iter().flatten() {
        let Some(name) = choose_credit(
            publisher.credited_name.as_deref(),
            publisher.name.as_deref(),
        ) else {
            continue;
        };
        if seen.insert(name.clone()) {
            names.push(name);
        }
    }
    if names.is_empty() {
        if let Some(publisher) = &release.publisher {
            let name = match publisher {
                PublisherField::Text(text) => non_empty(Some(text.as_str())).map(str::to_string),
                PublisherField::Credit {
                    credited_name,
                    name,
                } => choose_credit(credited_name.as_deref(), name.as_deref()),
            };
            if let Some(name) = name {
                names.push(name);
            }
        }
    }
    names.join(", ")
}

fn choose_credit(credited_name: Option<&str>, name: Option<&str>) -> Option<String> {
    non_empty(credited_name)
        .or_else(|| non_empty(name))
        .map(str::to_string)
}

#[derive(Debug, Clone)]
struct Cover {
    url: String,
    width: Option<u32>,
    height: Option<u32>,
}

fn usable_image(image: &Image) -> Option<Cover> {
    let (url, original) = select_image_url(image)?;
    Some(Cover {
        url,
        width: original
            .then(|| image.width.as_ref().and_then(positive_dimension))
            .flatten(),
        height: original
            .then(|| image.height.as_ref().and_then(positive_dimension))
            .flatten(),
    })
}

fn select_image_url(image: &Image) -> Option<(String, bool)> {
    if let Some(source_url) = non_empty(image.source_url.as_deref()) {
        if let Some(url) = http_url(source_url) {
            return Some((url, true));
        }
    }
    let raw = non_empty(image.url.as_deref())?;
    let mut parsed = reqwest::Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let path = parsed.path().to_ascii_lowercase();
    let has_image_suffix = [".jpg", ".jpeg", ".png", ".webp"]
        .iter()
        .any(|suffix| path.ends_with(suffix));
    if !has_image_suffix {
        let trimmed = parsed.path().trim_end_matches('/').to_string();
        parsed.set_path(&format!("{trimmed}/detail.jpg"));
    }
    Some((parsed.to_string(), false))
}

fn http_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let parsed = reqwest::Url::parse(raw).ok()?;
    matches!(parsed.scheme(), "http" | "https").then(|| raw.to_string())
}

fn positive_dimension(value: &Value) -> Option<u32> {
    let value = value.as_u64()?;
    (value > 0 && value <= MAX_IMAGE_DIMENSION).then_some(value as u32)
}

fn normalize_date(raw: Option<&str>) -> Option<(String, String)> {
    let raw = raw?.trim();
    let bytes = raw.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    for index in [0, 1, 2, 3, 5, 6, 8, 9] {
        if !bytes[index].is_ascii_digit() {
            return None;
        }
    }
    let year = raw[0..4].parse::<u32>().ok()?;
    let month = raw[5..7].parse::<u32>().ok()?;
    let day = raw[8..10].parse::<u32>().ok()?;
    if year == 0 || !(1..=12).contains(&month) {
        return None;
    }
    let max_day = days_in_month(year, month);
    if day == 0 || day > max_day {
        return None;
    }
    if bytes.len() > 10 && !valid_time_suffix(&raw[10..]) {
        return None;
    }
    Some((raw[0..10].to_string(), raw[0..4].to_string()))
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn is_leap_year(year: u32) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn valid_time_suffix(rest: &str) -> bool {
    let bytes = rest.as_bytes();
    if bytes.is_empty() {
        return true;
    }
    if !matches!(bytes[0], b'T' | b't' | b' ') || bytes.len() < 9 {
        return false;
    }
    if bytes[3] != b':' || bytes[6] != b':' {
        return false;
    }
    for index in [1, 2, 4, 5, 7, 8] {
        if !bytes[index].is_ascii_digit() {
            return false;
        }
    }
    let hours = two_digits(bytes[1], bytes[2]);
    let minutes = two_digits(bytes[4], bytes[5]);
    let seconds = two_digits(bytes[7], bytes[8]);
    if hours > 23 || minutes > 59 || seconds > 60 {
        return false;
    }
    let mut index = 9;
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        let start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == start {
            return false;
        }
    }
    if index == bytes.len() {
        return true;
    }
    match bytes[index] {
        b'Z' | b'z' => index + 1 == bytes.len(),
        b'+' | b'-' => {
            if index + 6 != bytes.len() {
                return false;
            }
            let offset = index + 1;
            if bytes[offset + 2] != b':' {
                return false;
            }
            for position in [offset, offset + 1, offset + 3, offset + 4] {
                if !bytes[position].is_ascii_digit() {
                    return false;
                }
            }
            two_digits(bytes[offset], bytes[offset + 1]) <= 23
                && two_digits(bytes[offset + 3], bytes[offset + 4]) <= 59
        }
        _ => false,
    }
}

fn two_digits(a: u8, b: u8) -> u8 {
    (a - b'0') * 10 + (b - b'0')
}

fn parse_isbn(raw: &str) -> (String, String) {
    let normalized: String = raw
        .chars()
        .filter(|character| !character.is_whitespace() && *character != '-')
        .collect();
    match normalized.len() {
        10 if valid_isbn10(&normalized) => (normalized.to_ascii_uppercase(), String::new()),
        13 if valid_isbn13(&normalized) => (String::new(), normalized),
        _ => (String::new(), String::new()),
    }
}

fn valid_isbn10(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 10 {
        return false;
    }
    let mut sum = 0u32;
    for (index, byte) in bytes.iter().enumerate() {
        let digit = if index == 9 && matches!(*byte, b'X' | b'x') {
            10
        } else if byte.is_ascii_digit() {
            u32::from(byte - b'0')
        } else {
            return false;
        };
        sum += digit * (10 - index as u32);
    }
    sum.is_multiple_of(11)
}

fn valid_isbn13(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 13 || !bytes.iter().all(u8::is_ascii_digit) {
        return false;
    }
    let mut sum = 0u32;
    for (index, byte) in bytes.iter().enumerate() {
        let digit = u32::from(byte - b'0');
        sum += if index % 2 == 0 { digit } else { digit * 3 };
    }
    sum.is_multiple_of(10)
}

fn parse_duration(value: &Value) -> Option<u64> {
    match value {
        Value::Number(number) => {
            if let Some(seconds) = number.as_u64() {
                return (seconds > 0).then_some(seconds);
            }
            let seconds = number.as_f64()?;
            if !seconds.is_finite() || seconds <= 0.0 || seconds > u64::MAX as f64 {
                return None;
            }
            let rounded = seconds.round() as u64;
            (rounded > 0).then_some(rounded)
        }
        Value::String(text) => parse_duration_string(text),
        _ => None,
    }
}

fn parse_duration_string(raw: &str) -> Option<u64> {
    let parts: Vec<&str> = raw.trim().split(':').collect();
    match parts.as_slice() {
        [minutes, seconds] => {
            let minutes = parse_digits(minutes)?;
            let seconds = parse_digits(seconds)?;
            if seconds >= 60 {
                return None;
            }
            let total = minutes.checked_mul(60)?.checked_add(seconds)?;
            (total > 0).then_some(total)
        }
        [hours, minutes, seconds] => {
            let hours = parse_digits(hours)?;
            let minutes = parse_digits(minutes)?;
            let seconds = parse_digits(seconds)?;
            if minutes >= 60 || seconds >= 60 {
                return None;
            }
            let total = hours
                .checked_mul(3600)?
                .checked_add(minutes.checked_mul(60)?)?
                .checked_add(seconds)?;
            (total > 0).then_some(total)
        }
        _ => None,
    }
}

fn parse_digits(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn html_to_text(input: &str) -> String {
    let characters: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut index = 0;
    while index < characters.len() {
        if characters[index] != '<' {
            let start = index;
            while index < characters.len() && characters[index] != '<' {
                index += 1;
            }
            decode_segment(&characters[start..index], &mut out);
            continue;
        }

        if starts_with_ignore_case(&characters, index, "<!--") {
            index = skip_comment(&characters, index);
            continue;
        }

        if !valid_tag_start(&characters[index + 1..]) {
            out.push('<');
            index += 1;
            continue;
        }
        let Some(end) = find_tag_end(&characters, index + 1) else {
            out.push('<');
            decode_segment(&characters[index + 1..], &mut out);
            break;
        };
        let raw_tag = &characters[index + 1..end];
        let (closing, name, self_closing) = parse_tag(raw_tag);
        index = end + 1;

        if name == "script" || name == "style" {
            if !closing && !self_closing {
                index = skip_element_content(&characters, index, &name);
            }
            continue;
        }

        if closing {
            if is_block_tag(&name) {
                push_paragraph_break(&mut out);
            }
            continue;
        }

        if name == "br" {
            push_newline(&mut out);
        } else if name == "hr" || is_block_tag(&name) {
            push_paragraph_break(&mut out);
        }
    }
    normalize_text(&out)
}

fn starts_with_ignore_case(characters: &[char], index: usize, pattern: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    if index + pattern.len() > characters.len() {
        return false;
    }
    characters[index..index + pattern.len()]
        .iter()
        .zip(pattern.iter())
        .all(|(left, right)| left.eq_ignore_ascii_case(right))
}

fn skip_comment(characters: &[char], index: usize) -> usize {
    let mut cursor = index + 4;
    while cursor + 2 < characters.len() {
        if characters[cursor] == '-'
            && characters[cursor + 1] == '-'
            && characters[cursor + 2] == '>'
        {
            return cursor + 3;
        }
        cursor += 1;
    }
    characters.len()
}

fn valid_tag_start(raw_tag: &[char]) -> bool {
    let index = usize::from(raw_tag.first() == Some(&'/'));
    raw_tag
        .get(index)
        .is_some_and(|character| character.is_ascii_alphabetic())
}

fn find_tag_end(characters: &[char], start: usize) -> Option<usize> {
    let mut quote = None;
    let mut index = start;
    while index < characters.len() {
        let character = characters[index];
        if let Some(open) = quote {
            if character == open {
                quote = None;
            }
        } else if character == '"' || character == '\'' {
            quote = Some(character);
        } else if character == '>' {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn parse_tag(raw_tag: &[char]) -> (bool, String, bool) {
    let mut index = 0;
    while index < raw_tag.len() && raw_tag[index].is_whitespace() {
        index += 1;
    }
    let closing = raw_tag.get(index) == Some(&'/');
    if closing {
        index += 1;
        while index < raw_tag.len() && raw_tag[index].is_whitespace() {
            index += 1;
        }
    }
    let start = index;
    while index < raw_tag.len()
        && (raw_tag[index].is_ascii_alphanumeric()
            || raw_tag[index] == '-'
            || raw_tag[index] == ':')
    {
        index += 1;
    }
    let name: String = raw_tag[start..index]
        .iter()
        .collect::<String>()
        .to_ascii_lowercase();
    let self_closing = raw_tag
        .iter()
        .rev()
        .find(|character| !character.is_whitespace())
        == Some(&'/');
    (closing, name, self_closing)
}

fn skip_element_content(characters: &[char], mut index: usize, name: &str) -> usize {
    while index < characters.len() {
        if characters[index] == '<' && characters.get(index + 1) == Some(&'/') {
            let mut cursor = index + 2;
            while cursor < characters.len() && characters[cursor].is_whitespace() {
                cursor += 1;
            }
            let start = cursor;
            while cursor < characters.len()
                && (characters[cursor].is_ascii_alphanumeric()
                    || characters[cursor] == '-'
                    || characters[cursor] == ':')
            {
                cursor += 1;
            }
            let found: String = characters[start..cursor]
                .iter()
                .collect::<String>()
                .to_ascii_lowercase();
            if found == name {
                if let Some(end) = find_tag_end(characters, index + 1) {
                    return end + 1;
                }
                return characters.len();
            }
        }
        index += 1;
    }
    characters.len()
}

fn is_block_tag(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "main"
            | "aside"
            | "nav"
            | "blockquote"
            | "ul"
            | "ol"
            | "li"
            | "dl"
            | "dt"
            | "dd"
            | "table"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "pre"
            | "figure"
            | "figcaption"
            | "address"
    )
}

fn push_paragraph_break(out: &mut String) {
    if out.is_empty() {
        return;
    }
    while out.ends_with(' ') || out.ends_with('\t') {
        out.pop();
    }
    if out.ends_with("\n\n") {
        return;
    }
    if out.ends_with('\n') {
        out.push('\n');
    } else {
        out.push_str("\n\n");
    }
}

fn push_newline(out: &mut String) {
    if !out.is_empty() {
        out.push('\n');
    }
}

fn decode_segment(segment: &[char], out: &mut String) {
    let text: String = segment.iter().collect();
    out.push_str(&html_escape::decode_html_entities(&text));
}

fn normalize_text(raw: &str) -> String {
    let replaced = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = Vec::new();
    for raw_line in replaced.split('\n') {
        let mut line = String::new();
        let mut previous_space = false;
        for character in raw_line.chars() {
            if character.is_whitespace() || character.is_control() {
                if !previous_space {
                    line.push(' ');
                    previous_space = true;
                }
            } else {
                line.push(character);
                previous_space = false;
            }
        }
        lines.push(line.trim().to_string());
    }

    let start = lines
        .iter()
        .position(|line| !line.is_empty())
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|line| !line.is_empty())
        .map(|index| index + 1)
        .unwrap_or(start);
    let mut output_lines = Vec::new();
    let mut previous_empty = false;
    for line in &lines[start..end] {
        if line.is_empty() {
            if !previous_empty {
                output_lines.push("");
            }
            previous_empty = true;
        } else {
            output_lines.push(line.as_str());
            previous_empty = false;
        }
    }
    output_lines
        .join("\n")
        .chars()
        .take(MAX_DESCRIPTION_CHARS)
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn book(value: serde_json::Value) -> Book {
        serde_json::from_value(value).expect("valid book")
    }

    #[test]
    fn maps_real_book_fixture() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../testdata/book-andorra.json")).unwrap();
        let mapped = map_book(&book(fixture.clone()));
        assert_eq!(mapped.len(), 1);
        let candidate = &mapped[0];
        assert_eq!(candidate.provider_id, "wLfkpFLWFidp");
        assert_eq!(candidate.media_type, "audiobook");
        assert_eq!(candidate.title, "Andorra: The Leah Chronicles");
        assert!(candidate.subtitle.is_empty());
        assert_eq!(
            candidate.description,
            fixture["description"].as_str().unwrap().trim()
        );
        assert_eq!(candidate.authors, vec!["Devon C. Ford"]);
        assert_eq!(candidate.narrators, vec!["Kate Reading"]);
        assert_eq!(candidate.publisher, "Podium Audio");
        assert_eq!(candidate.published_year, "2018");
        assert_eq!(candidate.published_date, "2018-12-18");
        assert_eq!(candidate.language_code, "en");
        assert_eq!(candidate.isbn13, "9781772307863");
        assert!(candidate.isbn10.is_empty());
        assert_eq!(candidate.duration, Some(8 * 3600 + 33 * 60 + 57));
        assert_eq!(
            candidate.genres,
            vec!["Science Fiction", "Fantasy", "Action & Adventure"]
        );
        assert_eq!(
            candidate.series,
            vec![SeriesEntry {
                series: "After It Happened".to_string(),
                sequence: Some("7".to_string()),
            }]
        );
        assert_eq!(
            candidate.cover,
            "https://cdn.audiobookdb.org/8411269df7555beb13a53e9d4822f424f4f05c32e3ada5b1bc11f7f8fabba992/source.jpg:book"
        );
        assert_eq!(candidate.cover_width, Some(2400));
        assert_eq!(candidate.cover_height, Some(2400));
        assert_eq!(
            candidate.url,
            "https://audiobookdb.org/releases/wLfkpFLWFidp"
        );
        assert_eq!(candidate.abridged, Some(false));

        let value = serde_json::to_value(candidate).unwrap();
        for unsupported in [
            "tags",
            "originalPublishedYear",
            "seriesTotalBooks",
            "providerIds",
            "rating",
            "ratingCount",
            "pages",
            "isbn",
        ] {
            assert!(
                value.get(unsupported).is_none(),
                "{unsupported} must not be mapped"
            );
        }
    }

    #[test]
    fn roles_are_case_insensitive_distinct_and_keep_api_order() {
        let mut value = serde_json::from_str::<serde_json::Value>(include_str!(
            "../testdata/book-andorra.json"
        ))
        .unwrap();
        value["people"] = json!([
            {"role": {"name": "author"}, "person": {"name": "Devon C. Ford"}},
            {"role": {"name": "AUTHOR"}, "person": {"name": "Devon C. Ford"}},
            {"role": {"name": "Author"}, "person": {"name": "  "}},
            {"role": {"name": "Editor"}, "person": {"name": "Someone Else"}},
            {"role": {"name": "Author"}, "person": {"name": "Second Author"}}
        ]);
        value["releases"][0]["people"] = json!([
            {"role": {"name": "narrator"}, "person": {"name": "Kate Reading"}},
            {"role": {"name": "Narrator"}, "name": "Kate Reading"},
            {"role": {"name": "Narrator"}, "person": {"name": "Other Narrator"}},
            {"role": {"name": "Author"}, "person": {"name": "Ignored"}}
        ]);
        let mapped = map_book(&book(value));
        assert_eq!(mapped[0].authors, vec!["Devon C. Ford", "Second Author"]);
        assert_eq!(mapped[0].narrators, vec!["Kate Reading", "Other Narrator"]);
    }

    #[test]
    fn series_preferences_preserve_order_and_omit_ranges() {
        let mut value = serde_json::from_str::<serde_json::Value>(include_str!(
            "../testdata/book-andorra.json"
        ))
        .unwrap();
        value["series"] = json!([
            {"ordinal": "9", "position": {"label": "2.5", "value": "3"}, "series": {"title": "Alpha"}},
            {"ordinal": "9", "position": {"label": "", "value": "3.0"}, "series": {"title": "Beta"}},
            {"ordinal": "4", "series": {"title": "Gamma"}},
            {"ordinal": "1", "position": {"label": "1-2", "value": "1-2"}, "series": {"title": "Range"}},
            {"ordinal": "5", "position": {"label": "Collection", "value": "Collection"}, "series": {"title": "Label"}},
            {"ordinal": "10", "position": {"label": "Book 5", "value": "5"}, "series": {"title": "Labeled"}},
            {"ordinal": "6", "position": {"label": "7", "value": "7"}, "series": {"title": "Alpha"}},
            {"ordinal": "8", "position": {"label": "1", "value": "1"}, "series": {"title": " "}}
        ]);
        let mapped = map_book(&book(value));
        let names: Vec<&str> = mapped[0]
            .series
            .iter()
            .map(|entry| entry.series.as_str())
            .collect();
        assert_eq!(
            names,
            vec!["Alpha", "Beta", "Gamma", "Range", "Label", "Labeled"]
        );
        let numbers: Vec<Option<&str>> = mapped[0]
            .series
            .iter()
            .map(|entry| entry.sequence.as_deref())
            .collect();
        assert_eq!(
            numbers,
            vec![Some("2.5"), Some("3.0"), Some("4"), None, None, Some("5")]
        );
        assert_eq!(parse_series_number("1.10"), Some("1.10".to_string()));
        assert_eq!(
            parse_series_number("12345678901234567890"),
            Some("12345678901234567890".to_string())
        );
        assert_eq!(parse_series_number("123456789012345678901"), None);
        assert_eq!(parse_series_number(".5"), None);
        assert_eq!(parse_series_number("1."), None);
        assert_eq!(parse_series_number("1.2.3"), None);
        assert_eq!(parse_series_number("1-2"), None);
    }

    #[test]
    fn description_strips_markup_scripts_entities_and_truncates() {
        let description = "<script>alert('x')</script><style>.x{}</style><p>Hello &amp; <b>world</b></p><p>Second&nbsp;line<br>Third &#8212; &#x1F600; &lt;tag&gt;</p><!-- hidden comment -->";
        assert_eq!(
            html_to_text(description),
            "Hello & world\n\nSecond line\nThird \u{2014} \u{1F600} <tag>"
        );
        assert_eq!(
            html_to_text("<p>A</p><p>B &frac12; C</p><p>D<br><br>E</p>"),
            "A\n\nB \u{00BD} C\n\nD\n\nE"
        );
        let long = "x".repeat(60_000);
        let mapped = html_to_text(&long);
        assert_eq!(mapped.chars().count(), 50_000);
        assert_eq!(html_to_text("  plain   text  "), "plain text");
        assert_eq!(html_to_text("A < B and 3 < 4"), "A < B and 3 < 4");
        assert_eq!(html_to_text("A < B > C"), "A < B > C");
        assert_eq!(html_to_text("Literal <without end"), "Literal <without end");
        assert_eq!(html_to_text("A < 2 > B"), "A < 2 > B");
    }

    #[test]
    fn cover_selection_prefers_release_images_then_book_images_and_derives_detail_url() {
        let mut value = fixture_with_release("aLfkpFLWFidp");
        value["releases"][0]["images"] = json!([
            {"sourceUrl": "ftp://invalid.example/cover.jpg"},
            {"url": "https://cdn.example.com/hash/", "width": 100, "height": 200}
        ]);
        let mapped = map_book(&book(value));
        assert_eq!(mapped[0].cover, "https://cdn.example.com/hash/detail.jpg");
        assert_eq!(mapped[0].cover_width, None);
        assert_eq!(mapped[0].cover_height, None);

        let mut value = fixture_with_release("aLfkpFLWFidp");
        value["releases"][0]["images"] = json!([]);
        value["coverImage"] = json!({
            "sourceUrl": "https://cdn.example.com/source.jpg:book",
            "url": "https://cdn.example.com/source",
            "width": 240,
            "height": 240
        });
        let mapped = map_book(&book(value));
        assert_eq!(mapped[0].cover, "https://cdn.example.com/source.jpg:book");
        assert_eq!(mapped[0].cover_width, Some(240));

        let mut value = fixture_with_release("aLfkpFLWFidp");
        value["releases"][0]["images"] = json!([]);
        value["coverImage"] = json!({"url": "ftp://invalid.example/cover.jpg"});
        value["images"] = json!([
            {"url": "https://cdn.example.com/foo.PNG", "width": 0, "height": -1},
            {"url": "https://cdn.example.com/bar", "width": 10, "height": 20}
        ]);
        let mapped = map_book(&book(value));
        assert_eq!(mapped[0].cover, "https://cdn.example.com/foo.PNG");
        assert_eq!(mapped[0].cover_width, None);
        assert_eq!(mapped[0].cover_height, None);

        let mut value = fixture_with_release("aLfkpFLWFidp");
        value["releases"][0]["images"] = json!([
            {"sourceUrl": "ftp://invalid.example/cover.jpg", "url": "https://cdn.example.com/pic.jpeg?x=1"}
        ]);
        let mapped = map_book(&book(value));
        assert_eq!(mapped[0].cover, "https://cdn.example.com/pic.jpeg?x=1");
        assert_eq!(mapped[0].cover_width, None);
    }

    fn fixture_with_release(release_id: &str) -> serde_json::Value {
        let mut value = serde_json::from_str::<serde_json::Value>(include_str!(
            "../testdata/book-andorra.json"
        ))
        .unwrap();
        value["releases"][0]["id"] = json!(release_id);
        value
    }

    #[test]
    fn isbn_validation_emits_matching_length_only() {
        assert_eq!(
            parse_isbn("978-1-77230-786-3"),
            (String::new(), "9781772307863".to_string())
        );
        assert_eq!(
            parse_isbn("978 1 77230 786 3"),
            (String::new(), "9781772307863".to_string())
        );
        assert_eq!(parse_isbn("9781772307864"), (String::new(), String::new()));
        assert_eq!(
            parse_isbn("0-306-40615-2"),
            ("0306406152".to_string(), String::new())
        );
        assert_eq!(
            parse_isbn("080442957x"),
            ("080442957X".to_string(), String::new())
        );
        assert_eq!(parse_isbn("0804429572"), (String::new(), String::new()));
        assert_eq!(parse_isbn("12345"), (String::new(), String::new()));
    }

    #[test]
    fn duration_parses_hhmmss_mmss_and_numbers() {
        assert_eq!(parse_duration(&json!("08:33:57")), Some(30_837));
        assert_eq!(parse_duration(&json!("33:57")), Some(2_037));
        assert_eq!(parse_duration(&json!(" 1:2:3 ")), Some(3_723));
        assert_eq!(parse_duration(&json!(123)), Some(123));
        assert_eq!(parse_duration(&json!(123.4)), Some(123));
        assert_eq!(parse_duration(&json!(0)), None);
        assert_eq!(parse_duration(&json!(0.0)), None);
        assert_eq!(parse_duration(&json!("00:00:00")), None);
        assert_eq!(parse_duration(&json!("abc")), None);
        assert_eq!(parse_duration(&json!("1:60:00")), None);
        assert_eq!(parse_duration(&json!("12:60")), None);
        assert_eq!(parse_duration(&json!(null)), None);
    }

    #[test]
    fn dates_are_normalized_only_when_real() {
        assert_eq!(
            normalize_date(Some("2018-12-18T00:00:00Z")),
            Some(("2018-12-18".to_string(), "2018".to_string()))
        );
        assert_eq!(
            normalize_date(Some("2020-02-29T23:59:59.999+05:30")),
            Some(("2020-02-29".to_string(), "2020".to_string()))
        );
        assert_eq!(
            normalize_date(Some("2018-12-18")),
            Some(("2018-12-18".to_string(), "2018".to_string()))
        );
        assert_eq!(normalize_date(Some("2019-02-29")), None);
        assert_eq!(normalize_date(Some("2018-13-01")), None);
        assert_eq!(normalize_date(Some("2018-12-18T25:00:00Z")), None);
        assert_eq!(normalize_date(Some("2018-12-18junk")), None);
        assert_eq!(normalize_date(Some("0000-01-01")), None);
        assert_eq!(normalize_date(None), None);
    }

    #[test]
    fn hidden_releases_and_duplicate_release_ids_are_skipped() {
        let mut value = fixture_with_release("aLfkpFLWFidp");
        value["releases"] = json!([
            {"id": "aLfkpFLWFidp", "title": "A", "isHidden": true},
            {"id": "bLfkpFLWFidp", "title": "B", "isHidden": false},
            {"id": "bLfkpFLWFidp", "title": "B duplicate"},
            {"id": "cLfkpFLWFidp", "title": "C"},
            {"id": "bad", "title": "invalid id"}
        ]);
        let mapped = map_book(&book(value));
        let ids: Vec<&str> = mapped
            .iter()
            .map(|candidate| candidate.provider_id.as_str())
            .collect();
        assert_eq!(ids, vec!["bLfkpFLWFidp", "cLfkpFLWFidp"]);

        let mut value = fixture_with_release("aLfkpFLWFidp");
        value["isHidden"] = json!(true);
        assert!(map_book(&book(value)).is_empty());

        let mut value = fixture_with_release("aLfkpFLWFidp");
        value["releases"] = json!([
            {"id": "aLfkpFLWFidp", "title": "A", "isHidden": true},
            {"id": "bLfkpFLWFidp", "title": "B"},
            {"id": "bLfkpFLWFidp", "title": "B duplicate"},
            {"id": "cLfkpFLWFidp", "title": "C"},
            {"id": "dLfkpFLWFidp", "title": "D"}
        ]);
        let book = book(value);
        let capped = map_book_with_limit(&book, 2);
        assert_eq!(capped.len(), 2);
        assert_eq!(
            capped
                .iter()
                .map(|candidate| candidate.provider_id.as_str())
                .collect::<Vec<_>>(),
            vec!["bLfkpFLWFidp", "cLfkpFLWFidp"]
        );
        let single = map_release_by_id(&book, "dLfkpFLWFidp").unwrap();
        assert_eq!(single.provider_id, "dLfkpFLWFidp");
        assert!(map_release_by_id(&book, "aLfkpFLWFidp").is_none());
        assert!(map_release_by_id(&book, "zLfkpFLWFidp").is_none());
    }

    #[test]
    fn publisher_credits_and_abridged_handling() {
        let mut value = fixture_with_release("aLfkpFLWFidp");
        value["releases"][0]["publishers"] = json!([
            {"creditedName": "Credited", "name": "Canonical"},
            {"creditedName": "Credited", "name": "Other"},
            {"creditedName": null, "name": "Fallback"},
            {"name": "  "}
        ]);
        value["releases"][0]["abridged"] = json!("false");
        let mapped = map_book(&book(value));
        assert_eq!(mapped[0].publisher, "Credited, Fallback");
        assert_eq!(mapped[0].abridged, None);

        let mut value = fixture_with_release("aLfkpFLWFidp");
        value["releases"][0]["publishers"] = json!([]);
        value["releases"][0]["publisher"] =
            json!({"creditedName": "Object Credit", "name": "Object"});
        let mapped = map_book(&book(value));
        assert_eq!(mapped[0].publisher, "Object Credit");

        let mut value = fixture_with_release("aLfkpFLWFidp");
        value["releases"][0]["publishers"] = json!([]);
        value["releases"][0]["publisher"] = json!("String Publisher");
        value["releases"][0]["abridged"] = json!(true);
        let mapped = map_book(&book(value));
        assert_eq!(mapped[0].publisher, "String Publisher");
        assert_eq!(mapped[0].abridged, Some(true));
    }

    #[test]
    fn author_filter_preserves_exact_credits_with_commas() {
        let credited = vec!["Martin Luther King, Jr.".to_string()];
        assert!(author_matches_request("Martin Luther King, Jr.", &credited));
        assert!(author_matches_request("martin luther king jr", &credited));
        assert!(author_matches_request("Martin Luther King", &credited));
        let credited = vec!["Devon C. Ford".to_string(), "R.C. Bray".to_string()];
        assert!(author_matches_request(
            "Devon C. Ford, R.C. Bray",
            &credited
        ));
        assert!(author_matches_request(
            "Devon C. Ford; R.C. Bray",
            &credited
        ));
        let credited = vec![
            "Martin Luther King, Jr.".to_string(),
            "Jane Doe".to_string(),
        ];
        assert!(author_matches_request(
            "Martin Luther King, Jr.; Jane Doe",
            &credited
        ));
        assert!(author_matches_request(
            "Jane Doe; Martin Luther King, Jr.",
            &credited
        ));
    }

    #[test]
    fn author_filter_ignores_accents_word_order_and_initials() {
        for (asked, credited) in [
            ("Jo Nesb\u{f8}", "Jo Nesbo"),
            ("Gabriel Garcia Marquez", "Gabriel Garc\u{ed}a M\u{e1}rquez"),
            ("Gabriel Garc\u{ed}a M\u{e1}rquez", "Gabriel Garcia Marquez"),
            ("Stanis\u{142}aw Lem", "Stanislaw Lem"),
            ("Tolkien", "J.R.R. Tolkien"),
            ("Tolkien, J.R.R.", "J.R.R. Tolkien"),
            ("JRR Tolkien", "J. R. R. Tolkien"),
            ("John Tolkien", "J.R.R. Tolkien"),
            ("O\u{2019}Brien", "Tim O'Brien"),
            ("Liu Cixin", "Cixin Liu"),
            ("Brandon Sanderson, Janci Patterson", "Brandon Sanderson"),
        ] {
            assert!(
                author_matches_request(asked, &[credited.to_string()]),
                "{asked} should match {credited}"
            );
        }
        for (asked, credited) in [
            ("Stephen King", "Stephen Fry"),
            ("J.K. Rowling", "J.K. Simmons"),
            ("J. R.", "John Smith"),
            ("John B. Smith", "John A. Smith"),
            ("Robert Galbraith", "J.K. Rowling"),
        ] {
            assert!(
                !author_matches_request(asked, &[credited.to_string()]),
                "{asked} should not match {credited}"
            );
        }
    }

    #[test]
    fn credits_with_another_role_are_not_authors_unless_they_are_the_only_names() {
        let people = |names: &[&str]| -> Vec<RolePerson> {
            names
                .iter()
                .map(|name| {
                    serde_json::from_value(
                        serde_json::json!({"role": {"name": "Author"}, "person": {"name": name}}),
                    )
                    .unwrap()
                })
                .collect()
        };
        assert_eq!(
            author_names(&people(&["Charles Dickens", "Shane Salk - producer"])),
            vec!["Charles Dickens"]
        );
        assert_eq!(
            author_names(&people(&["Steve Cook - Adaptor"])),
            vec!["Steve Cook"]
        );
        assert_eq!(
            author_names(&people(&["Anne - Marie Smith"])),
            vec!["Anne - Marie Smith"]
        );
    }

    #[test]
    fn author_filter_is_tolerant_and_keeps_books_without_author_credits() {
        let credited = vec!["Devon C. Ford".to_string()];
        assert!(author_matches_request("devon c ford", &credited));
        assert!(author_matches_request("DEVON C. FORD", &credited));
        assert!(author_matches_request(
            "R.C. Bray",
            &["R. C. Bray".to_string()]
        ));
        assert!(author_matches_request(
            "R. C. Bray",
            &["RC Bray".to_string()]
        ));
        assert!(author_matches_request("O'Connor", &["OConnor".to_string()]));
        assert!(author_matches_request("Jean-Luc", &["Jeanluc".to_string()]));
        assert!(author_matches_request(
            "R.C. Bray",
            &["R C Bray".to_string()]
        ));
        assert!(author_matches_request(
            "Devon C. Ford; R.C. Bray",
            &["Devon C. Ford".to_string(), "R. C. Bray".to_string()]
        ));
        assert!(author_matches_request(
            "Devon C. Ford; R.C. Bray",
            &["Devon C. Ford".to_string()]
        ));
        assert!(!author_matches_request(
            "Jane Doe",
            &["Devon C. Ford".to_string()]
        ));
        assert!(author_matches_request("Jane Doe", &[]));
        assert!(author_matches_request("...", &credited));
        assert!(author_matches_request(
            "A, B; C",
            &["A".to_string(), "B".to_string(), "C".to_string()]
        ));
    }
}
