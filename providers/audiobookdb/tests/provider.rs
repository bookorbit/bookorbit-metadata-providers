mod common;

use std::time::{Duration, SystemTime};

use axum::http::{header, StatusCode};
use serde_json::{json, Value};

use common::*;

const KEY: &str = "test-api-key";

fn adapted_book(book_id: &str, release_ids: &[&str]) -> Value {
    let mut value = fixture_book();
    value["id"] = json!(book_id);
    let template = value["releases"][0].clone();
    let releases: Vec<Value> = release_ids
        .iter()
        .map(|release_id| {
            let mut release = template.clone();
            release["id"] = json!(release_id);
            release
        })
        .collect();
    value["releases"] = json!(releases);
    value
}

fn adapted_release(release_id: &str, book_id: &str) -> Value {
    let mut value = fixture_release();
    value["id"] = json!(release_id);
    value["book"]["id"] = json!(book_id);
    value
}

fn hits(ids: &[String]) -> Value {
    Value::Array(ids.iter().map(|id| json!({"id": id})).collect())
}

#[tokio::test]
async fn info_reports_contract_fields_and_auth_flag() {
    let mock = MockServer::start().await;
    let (logger, _) = capture_logger();
    let app = provider_app(
        &mock.base_url,
        KEY,
        Duration::from_millis(1),
        Duration::from_secs(2),
        None,
        logger.clone(),
    );

    let response = get(&app, "/provider/info", None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        response.json(),
        json!({
            "name": "AudiobookDB",
            "key": "audiobookdb",
            "version": "0.1.0",
            "avatarUrl": "https://audiobookdb.org/apple-touch-icon.png",
            "authenticationRequired": false,
            "mediaTypes": ["audiobook"],
            "lookup": true,
            "searchParams": ["isbn", "limit", "asin"],
            "supportedFields": [
                "title",
                "subtitle",
                "description",
                "cover",
                "audioCover",
                "authors",
                "publisher",
                "isbn",
                "publishedYear",
                "language",
                "genres",
                "seriesName",
                "seriesIndex",
                "narrators",
                "duration",
                "abridged"
            ],
            "bookUrlTemplate": "https://audiobookdb.org/releases/{id}",
            "idMaxLength": 12,
            "coverShape": "square",
            "color": "#f287e7",
            "rateLimit": { "maxConcurrency": 1, "minIntervalMs": 300 }
        })
    );
    let supported = response.json()["supportedFields"]
        .as_array()
        .unwrap()
        .clone();
    assert!(supported.contains(&json!("abridged")));
    assert!(
        mock.requests().is_empty(),
        "provider info must not contact AudiobookDB or run proof"
    );

    let app = provider_app(
        &mock.base_url,
        KEY,
        Duration::from_millis(1),
        Duration::from_secs(2),
        Some("Bearer s3cret".to_string()),
        logger,
    );
    let response = get(&app, "/provider/info", None).await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert_eq!(body["key"], "audiobookdb");
    assert_eq!(body["authenticationRequired"], true);
}

#[tokio::test]
async fn auth_token_guards_search_and_lookup_but_not_info() {
    let mock = MockServer::start().await;
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(json!([])));
    }
    let (logger, _) = capture_logger();
    let app = provider_app(
        &mock.base_url,
        KEY,
        Duration::from_millis(1),
        Duration::from_secs(2),
        Some("Bearer s3cret".to_string()),
        logger,
    );

    assert_eq!(
        get(&app, "/provider/info", None).await.status,
        StatusCode::OK
    );
    assert_eq!(
        get(&app, "/search?query=Andorra", None).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        get(&app, "/search?query=Andorra", Some("Bearer wrong"))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        get(&app, &format!("/book/{}", id('a', 1)), None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        get(&app, &format!("/book/{}", id('a', 1)), Some("Bearer wrong"))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert!(
        mock.requests().is_empty(),
        "unauthorized requests must not reach upstream"
    );

    let ok = get(&app, "/search?query=Andorra", Some("Bearer s3cret")).await;
    assert_eq!(ok.status, StatusCode::OK);
    assert_eq!(ok.json(), json!({"matches": []}));

    let lookup = get(
        &app,
        &format!("/book/{}", id('a', 1)),
        Some("Bearer s3cret"),
    )
    .await;
    assert_eq!(lookup.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn title_search_maps_candidate_and_sends_the_documented_request() {
    let mock = MockServer::start().await;
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(fixture_search()));
        state
            .books
            .insert("rYHaFMg86Yen".to_string(), book_response(fixture_book()));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    let response = get(
        &app,
        &search_uri(&[("query", "Andorra"), ("mediaType", "book"), ("limit", "5")]),
        None,
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert_eq!(body["matches"].as_array().unwrap().len(), 1);
    assert!(body.get("partial").is_none());
    let candidate = &body["matches"][0];
    assert_eq!(candidate["providerId"], "wLfkpFLWFidp");
    assert_eq!(candidate["mediaType"], "audiobook");
    assert_eq!(candidate["title"], "Andorra: The Leah Chronicles");
    assert_eq!(candidate["authors"], json!(["Devon C. Ford"]));
    assert_eq!(candidate["narrators"], json!(["Kate Reading"]));
    assert_eq!(candidate["publisher"], "Podium Audio");
    assert_eq!(candidate["publishedDate"], "2018-12-18");
    assert_eq!(candidate["publishedYear"], "2018");
    assert_eq!(candidate["languageCode"], "en");
    assert_eq!(candidate["isbn13"], "9781772307863");
    assert!(candidate.get("isbn10").is_none());
    assert_eq!(candidate["duration"], json!(8 * 3600 + 33 * 60 + 57));
    assert_eq!(
        candidate["series"],
        json!([{"series": "After It Happened", "sequence": "7"}])
    );
    assert_eq!(
        candidate["url"],
        "https://audiobookdb.org/releases/wLfkpFLWFidp"
    );
    assert_eq!(candidate["abridged"], false);
    assert_eq!(
        candidate["cover"],
        "https://cdn.audiobookdb.org/8411269df7555beb13a53e9d4822f424f4f05c32e3ada5b1bc11f7f8fabba992/source.jpg:book"
    );
    assert_eq!(candidate["coverWidth"], 2400);
    assert_eq!(candidate["coverHeight"], 2400);

    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    let quota_request = &requests[0];
    assert_eq!(quota_request.method, "GET");
    assert_eq!(quota_request.path, "/api/auth/quota");
    assert_eq!(quota_request.header("x-api-key"), Some(KEY));
    assert_eq!(
        quota_request.header("user-agent"),
        Some("bookorbit-audiobookdb-provider/0.1.0 (+https://github.com/bookorbit/bookorbit-metadata-providers)")
    );
    assert_eq!(quota_request.header("accept"), Some("application/json"));

    let search_request = &requests[1];
    assert_eq!(search_request.method, "POST");
    assert_eq!(search_request.path, "/api/search");
    assert_eq!(search_request.header("x-api-key"), Some(KEY));
    assert_eq!(
        search_request.header("content-type"),
        Some("application/json")
    );
    assert_eq!(
        search_request.body,
        Some(json!({"q": "Andorra", "type": "books"}))
    );

    let book_request = &requests[2];
    assert_eq!(book_request.method, "GET");
    assert_eq!(book_request.path, "/api/books/rYHaFMg86Yen");
    assert_eq!(
        book_request.query().get("include").map(String::as_str),
        Some("people,releases,series,genres,images")
    );
    assert_eq!(book_request.header("x-api-key"), Some(KEY));
}

#[tokio::test]
async fn author_filter_is_tolerant_and_keeps_books_without_author_credits() {
    let mock = MockServer::start().await;
    let book_a = id('a', 1);
    let book_b = id('b', 1);
    let release_a = id('x', 1);
    let release_b = id('y', 1);
    let mut value_a = adapted_book(&book_a, &[&release_a]);
    value_a["people"] = json!([
        {"role": {"name": "Author"}, "person": {"name": "Devon C. Ford"}}
    ]);
    let mut value_b = adapted_book(&book_b, &[&release_b]);
    value_b["people"] = json!([
        {"role": {"name": "Editor"}, "person": {"name": "Editor Name"}}
    ]);
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(hits(&[book_a.clone(), book_b.clone()])));
        state.books.insert(book_a.clone(), book_response(value_a));
        state.books.insert(book_b.clone(), book_response(value_b));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    let response = get(
        &app,
        &search_uri(&[("query", "Andorra"), ("author", "devon c ford")]),
        None,
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    let ids: Vec<&str> = body["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|candidate| candidate["providerId"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![release_a.as_str(), release_b.as_str()]);

    let response = get(
        &app,
        &search_uri(&[("query", "Andorra"), ("author", "Jane Doe")]),
        None,
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    let ids: Vec<&str> = body["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|candidate| candidate["providerId"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![release_b.as_str()]);
}

#[tokio::test]
async fn short_titles_are_searched_as_they_are() {
    let mock = MockServer::start().await;
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    assert_eq!(
        get(&app, "/search", None).await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(&app, "/search?query=%20%20", None).await.status,
        StatusCode::BAD_REQUEST
    );

    // AudiobookDB refuses a query this short with no letter or digit in it.
    let response = get(&app, &search_uri(&[("query", "?!")]), None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"matches": []}));
    assert!(mock.requests().is_empty());

    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(fixture_search()));
        state
            .books
            .insert("rYHaFMg86Yen".to_string(), book_response(fixture_book()));
    }
    let response = get(&app, &search_uri(&[("query", "It")]), None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["matches"].as_array().unwrap().len(), 1);
    let search_request = mock
        .requests()
        .into_iter()
        .find(|request| request.path == "/api/search")
        .expect("search request");
    assert_eq!(
        search_request.body,
        Some(json!({"q": "It", "type": "books"}))
    );
}

#[tokio::test]
async fn author_is_filtered_on_the_hits_before_the_five_book_cut() {
    let mock = MockServer::start().await;
    let book_ids: Vec<String> = (1..=7).map(|n| id('b', n)).collect();
    let release_id = id('r', 7);
    let found: Vec<Value> = book_ids
        .iter()
        .enumerate()
        .map(|(index, book_id)| {
            let name = if index == 6 { "Jo Nesbo" } else { "Someone Else" };
            json!({"id": book_id, "people": [{"role": {"name": "Author"}, "person": {"name": name}}]})
        })
        .collect();
    let mut book = adapted_book(&book_ids[6], &[&release_id]);
    book["people"] = json!([{"role": {"name": "Author"}, "person": {"name": "Jo Nesbo"}}]);
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(Value::Array(found)));
        state.books.insert(book_ids[6].clone(), book_response(book));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    let response = get(
        &app,
        &search_uri(&[("query", "The Snowman"), ("author", "Jo Nesb\u{f8}")]),
        None,
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["matches"][0]["providerId"], release_id);
    assert_eq!(mock.calls("POST", "/api/search"), 1);
    assert_eq!(mock.book_calls(&book_ids[0]), 0);
}

#[tokio::test]
async fn author_missing_from_the_title_search_gets_one_combined_search() {
    let mock = MockServer::start().await;
    let book_id = id('b', 1);
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(json!([{
            "id": book_id,
            "people": [{"role": {"name": "Author"}, "person": {"name": "Someone Else"}}]
        }])));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    let response = get(
        &app,
        &search_uri(&[("query", "Home"), ("author", "Marilynne Robinson")]),
        None,
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"matches": []}));
    let queries: Vec<Value> = mock
        .requests()
        .into_iter()
        .filter(|request| request.path == "/api/search")
        .map(|request| request.body.expect("search body")["q"].clone())
        .collect();
    assert_eq!(queries, vec!["Home", "Home Marilynne Robinson"]);
    assert_eq!(mock.book_calls(&book_id), 0);
}

#[tokio::test]
async fn limit_clamps_and_release_fanout_is_capped() {
    let mock = MockServer::start().await;
    let book_id = id('b', 1);
    let release_ids: Vec<String> = (1..=7).map(|n| id('r', n)).collect();
    let refs: Vec<&str> = release_ids.iter().map(String::as_str).collect();
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(hits(std::slice::from_ref(&book_id))));
        state.books.insert(
            book_id.clone(),
            book_response(adapted_book(&book_id, &refs)),
        );
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    let response = get(
        &app,
        &search_uri(&[("query", "Andorra"), ("limit", "1")]),
        None,
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["matches"].as_array().unwrap().len(), 1);

    let response = get(
        &app,
        &search_uri(&[("query", "Andorra"), ("limit", "50")]),
        None,
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    let matches = response.json()["matches"].as_array().unwrap().clone();
    assert_eq!(matches.len(), 7);
    assert_eq!(
        matches
            .iter()
            .map(|candidate| candidate["providerId"].as_str().unwrap())
            .collect::<Vec<_>>(),
        release_ids.iter().map(String::as_str).collect::<Vec<_>>()
    );

    let response = get(
        &app,
        &search_uri(&[("query", "Andorra"), ("limit", "0")]),
        None,
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["matches"].as_array().unwrap().len(), 1);

    let response = get(
        &app,
        &search_uri(&[("query", "Andorra"), ("limit", "abc")]),
        None,
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["matches"].as_array().unwrap().len(), 5);
}

#[tokio::test]
async fn title_search_propagates_mid_hydration_rate_limit() {
    let mock = MockServer::start().await;
    let book_a = id('a', 1);
    let book_b = id('b', 1);
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(hits(&[book_a.clone(), book_b.clone()])));
        state
            .books
            .insert(book_a.clone(), book_response(adapted_book(&book_a, &[])));
        state.books.insert(
            book_b.clone(),
            MockResponse::status(429).header("Retry-After", "17"),
        );
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers.get(header::RETRY_AFTER).unwrap(), "17");
    assert_eq!(mock.calls("GET", &format!("/api/books/{book_a}")), 1);
    assert_eq!(mock.calls("GET", &format!("/api/books/{book_b}")), 1);
}

#[tokio::test]
async fn oversized_upstream_search_body_is_rejected() {
    let mock = MockServer::start().await;
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::raw(200, format!("[{}]", " ".repeat(8 << 20))));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn partial_hydration_reports_partial_and_all_failures_fail_closed() {
    let mock = MockServer::start().await;
    let book_a = id('a', 1);
    let book_b = id('b', 1);
    let release_b = id('r', 2);
    {
        let mut state = mock.state();
        state.books.insert(
            book_a.clone(),
            MockResponse::raw(500, r#"{"error":"down"}"#),
        );
        state.books.insert(
            book_b.clone(),
            book_response(adapted_book(&book_b, &[&release_b])),
        );
    }
    let (logger, logs) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(hits(&[book_a.clone(), book_b.clone()])));
    }
    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert_eq!(body["partial"], true);
    assert_eq!(body["matches"].as_array().unwrap().len(), 1);
    assert_eq!(body["matches"][0]["providerId"], release_b);

    {
        let mut state = mock.state();
        state.books.insert(
            book_b.clone(),
            MockResponse::raw(502, r#"{"error":"down"}"#),
        );
    }
    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::BAD_GATEWAY);
    assert!(!response.body.contains("\"matches\":[]"));

    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(hits(std::slice::from_ref(&book_a))));
        state.books.insert(
            book_a.clone(),
            MockResponse::raw(404, r#"{"error":"gone"}"#),
        );
    }
    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"matches": []}));

    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(hits(&[book_a.clone(), book_b.clone()])));
        state.books.insert(
            book_b.clone(),
            book_response(adapted_book(&book_b, &[&release_b])),
        );
    }
    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert!(body.get("partial").is_none());
    assert_eq!(body["matches"][0]["providerId"], release_b);

    let logs = logs.lock().unwrap().join("\n");
    assert!(!logs.contains(KEY));
    assert!(!logs.contains("Andorra"));
}

#[tokio::test]
async fn malformed_or_empty_search_answers_are_handled_correctly() {
    let mock = MockServer::start().await;
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    {
        let mut state = mock.state();
        state.search = Some(MockResponse::raw(200, "not json"));
    }
    assert_eq!(
        get(&app, &search_uri(&[("query", "Andorra")]), None)
            .await
            .status,
        StatusCode::BAD_GATEWAY
    );

    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(json!({"matches": []})));
    }
    assert_eq!(
        get(&app, &search_uri(&[("query", "Andorra")]), None)
            .await
            .status,
        StatusCode::BAD_GATEWAY
    );

    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(json!([])));
    }
    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"matches": []}));

    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(json!([{}])));
    }
    assert_eq!(
        get(&app, &search_uri(&[("query", "Andorra")]), None)
            .await
            .status,
        StatusCode::BAD_GATEWAY
    );
}

#[tokio::test]
async fn search_hydrates_at_most_five_unique_books() {
    let mock = MockServer::start().await;
    let book_ids: Vec<String> = (1..=6).map(|n| id('b', n)).collect();
    let mut hit_ids = vec![book_ids[0].clone(), book_ids[0].clone()];
    hit_ids.extend(book_ids[1..].iter().cloned());
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(hits(&hit_ids)));
        for (index, book_id) in book_ids.iter().enumerate() {
            let value = if index < 5 {
                adapted_book(book_id, &[])
            } else {
                let release_id = id('r', index as u32 + 1);
                adapted_book(book_id, &[&release_id])
            };
            state.books.insert(book_id.clone(), book_response(value));
        }
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"matches": []}));
    let requests = mock.requests();
    let hydrated: Vec<String> = requests
        .iter()
        .filter(|request| request.path.starts_with("/api/books/"))
        .map(|request| request.path.trim_start_matches("/api/books/").to_string())
        .collect();
    assert_eq!(hydrated, book_ids[..5]);
}

#[tokio::test]
async fn isbn_search_paginates_resolves_parents_caches_books_and_filters_releases() {
    let mock = MockServer::start().await;
    let book_a = id('a', 1);
    let book_b = id('b', 1);
    let rel1 = id('r', 1);
    let rel2 = id('r', 2);
    let rel3 = id('r', 3);
    let rel_other = id('r', 9);

    let mut book_a_value = adapted_book(&book_a, &[&rel1, &rel3, &rel_other]);
    book_a_value["releases"][0]
        .as_object_mut()
        .unwrap()
        .remove("abridged");
    let mut book_b_value = adapted_book(&book_b, &[&rel2, &rel_other]);
    book_b_value["title"] = json!("Book B");

    let mut detail1 = adapted_release(&rel1, &book_a);
    detail1["abridged"] = json!(true);
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(fixture_search()));
        state
            .books
            .insert(book_a.clone(), book_response(book_a_value));
        state
            .books
            .insert(book_b.clone(), book_response(book_b_value));
        state
            .releases
            .insert(rel1.clone(), release_response(detail1));
        state.releases.insert(
            rel2.clone(),
            release_response(adapted_release(&rel2, &book_b)),
        );
        state.releases.insert(
            rel3.clone(),
            release_response(adapted_release(&rel3, &book_a)),
        );
        state.release_list.insert(
            String::new(),
            MockResponse::json(json!([
                {"id": rel1},
                {"id": rel1},
                {"id": "bad"}
            ]))
            .header("X-Next-Cursor", "page2"),
        );
        state.release_list.insert(
            "page2".to_string(),
            MockResponse::json(json!([{"id": rel2}, {"id": rel3}])),
        );
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    let response = get(
        &app,
        &search_uri(&[
            ("isbn", "9781772307863"),
            ("query", "Ignored Title"),
            ("limit", "5"),
        ]),
        None,
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert!(body.get("partial").is_none());
    let matches = body["matches"].as_array().unwrap().clone();
    assert_eq!(matches.len(), 3);
    assert_eq!(
        matches
            .iter()
            .map(|candidate| candidate["providerId"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec![rel1.as_str(), rel2.as_str(), rel3.as_str()]
    );
    assert_eq!(matches[0]["abridged"], true);

    let requests = mock.requests();
    let release_list_requests: Vec<_> = requests
        .iter()
        .filter(|request| request.path == "/api/releases")
        .collect();
    assert_eq!(release_list_requests.len(), 2);
    assert_eq!(
        release_list_requests[0]
            .query()
            .get("cursor")
            .map(String::as_str),
        None
    );
    assert_eq!(
        release_list_requests[0]
            .query()
            .get("isbn")
            .map(String::as_str),
        Some("9781772307863")
    );
    assert_eq!(
        release_list_requests[0]
            .query()
            .get("take")
            .map(String::as_str),
        Some("100")
    );
    assert_eq!(
        release_list_requests[1]
            .query()
            .get("cursor")
            .map(String::as_str),
        Some("page2")
    );
    assert_eq!(mock.book_calls(&book_a), 1);
    assert_eq!(mock.book_calls(&book_b), 1);
    assert_eq!(mock.calls("POST", "/api/search"), 0);
    assert_eq!(mock.release_calls(&rel1), 1);
    assert_eq!(mock.release_calls(&rel2), 1);
    assert_eq!(mock.release_calls(&rel3), 1);
    assert_eq!(mock.release_calls(&rel_other), 0);
}

#[tokio::test]
async fn isbn_search_has_no_title_fallback_and_handles_empty_or_bad_lists() {
    let mock = MockServer::start().await;
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(fixture_search()));
        state
            .release_list
            .insert(String::new(), MockResponse::json(json!([])));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    let response = get(
        &app,
        &search_uri(&[("isbn", "9781772307863"), ("query", "Andorra")]),
        None,
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"matches": []}));
    assert_eq!(mock.calls("POST", "/api/search"), 0);
    assert_eq!(mock.calls("GET", "/api/releases"), 1);

    {
        let mut state = mock.state();
        state
            .release_list
            .insert(String::new(), MockResponse::raw(200, "not json"));
    }
    let response = get(
        &app,
        &search_uri(&[("isbn", "9781772307863"), ("query", "Andorra")]),
        None,
    )
    .await;
    assert_eq!(response.status, StatusCode::BAD_GATEWAY);

    {
        let mut state = mock.state();
        state
            .release_list
            .insert(String::new(), MockResponse::json(json!([{}])));
    }
    let response = get(
        &app,
        &search_uri(&[("isbn", "9781772307863"), ("query", "Andorra")]),
        None,
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"matches": []}));

    {
        let mut state = mock.state();
        state
            .release_list
            .insert(String::new(), MockResponse::json(json!([1])));
    }
    let response = get(
        &app,
        &search_uri(&[("isbn", "9781772307863"), ("query", "Andorra")]),
        None,
    )
    .await;
    assert_eq!(response.status, StatusCode::BAD_GATEWAY);
    assert_eq!(mock.calls("POST", "/api/search"), 0);
}

#[tokio::test]
async fn isbn_search_fails_when_no_release_can_be_hydrated() {
    let mock = MockServer::start().await;
    let release_id = id('r', 1);
    let book_id = id('b', 1);
    {
        let mut state = mock.state();
        state.release_list.insert(
            String::new(),
            MockResponse::json(json!([{"id": release_id}])),
        );
        state.releases.insert(
            release_id.clone(),
            MockResponse::raw(500, r#"{"error":"down"}"#),
        );
        state.books.insert(
            book_id.clone(),
            book_response(adapted_book(&book_id, &[&release_id])),
        );
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    let response = get(&app, &search_uri(&[("isbn", "9781772307863")]), None).await;
    assert_eq!(response.status, StatusCode::BAD_GATEWAY);
    assert_eq!(mock.release_calls(&release_id), 1);
    assert_eq!(mock.book_calls(&book_id), 0);
}

#[tokio::test]
async fn isbn_search_reports_partial_when_one_release_fails() {
    let mock = MockServer::start().await;
    let broken = id('r', 1);
    let working = id('r', 2);
    let book_id = id('b', 1);
    {
        let mut state = mock.state();
        state.release_list.insert(
            String::new(),
            MockResponse::json(json!([{"id": broken}, {"id": working}])),
        );
        state.releases.insert(
            broken.clone(),
            MockResponse::raw(500, r#"{"error":"down"}"#),
        );
        state.releases.insert(
            working.clone(),
            release_response(adapted_release(&working, &book_id)),
        );
        state.books.insert(
            book_id.clone(),
            book_response(adapted_book(&book_id, &[&working])),
        );
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    let response = get(&app, &search_uri(&[("isbn", "9781772307863")]), None).await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert_eq!(body["partial"], true);
    assert_eq!(body["matches"].as_array().unwrap().len(), 1);
    assert_eq!(body["matches"][0]["providerId"], working);
}

#[tokio::test]
async fn isbn_search_skips_releases_with_hidden_parent_books() {
    let mock = MockServer::start().await;
    let release_id = id('r', 1);
    let book_id = id('b', 1);
    let mut hidden_book = adapted_book(&book_id, &[&release_id]);
    hidden_book["isHidden"] = json!(true);
    {
        let mut state = mock.state();
        state.release_list.insert(
            String::new(),
            MockResponse::json(json!([{"id": release_id}])),
        );
        state.releases.insert(
            release_id.clone(),
            release_response(adapted_release(&release_id, &book_id)),
        );
        state
            .books
            .insert(book_id.clone(), book_response(hidden_book));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    let response = get(&app, &search_uri(&[("isbn", "9781772307863")]), None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"matches": []}));
    assert_eq!(mock.book_calls(&book_id), 1);
}

#[tokio::test]
async fn isbn_pagination_continues_past_invalid_rows() {
    let mock = MockServer::start().await;
    let rel = id('r', 1);
    let book = id('b', 1);
    {
        let mut state = mock.state();
        state.release_list.insert(
            String::new(),
            MockResponse::json(json!([{"id": "bad"}])).header("X-Next-Cursor", "page2"),
        );
        state.release_list.insert(
            "page2".to_string(),
            MockResponse::json(json!([{"id": rel}])),
        );
        state
            .releases
            .insert(rel.clone(), release_response(adapted_release(&rel, &book)));
        state
            .books
            .insert(book.clone(), book_response(adapted_book(&book, &[&rel])));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);
    let response = get(&app, &search_uri(&[("isbn", "9781772307863")]), None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["matches"][0]["providerId"], rel);
    assert_eq!(mock.calls("GET", "/api/releases"), 2);
}

#[tokio::test]
async fn isbn_search_skips_missing_hidden_and_parentless_releases() {
    let mock = MockServer::start().await;
    let rel1 = id('r', 1);
    let rel2 = id('r', 2);
    let rel3 = id('r', 3);
    let rel4 = id('r', 4);
    let book4 = id('b', 4);
    {
        let mut state = mock.state();
        state.release_list.insert(
            String::new(),
            MockResponse::json(json!([
                {"id": rel1}, {"id": rel2}, {"id": rel3}, {"id": rel4}
            ])),
        );
        state.releases.insert(
            rel1.clone(),
            MockResponse::raw(404, r#"{"error":"not found"}"#),
        );
        let mut hidden = adapted_release(&rel2, &id('b', 2));
        hidden["isHidden"] = json!(true);
        state
            .releases
            .insert(rel2.clone(), release_response(hidden));
        let mut parentless = adapted_release(&rel3, &id('b', 3));
        parentless["book"] = json!({});
        state
            .releases
            .insert(rel3.clone(), release_response(parentless));
        state.releases.insert(
            rel4.clone(),
            release_response(adapted_release(&rel4, &book4)),
        );
        state.books.insert(
            book4.clone(),
            MockResponse::raw(404, r#"{"error":"not found"}"#),
        );
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);
    let response = get(&app, &search_uri(&[("isbn", "9781772307863")]), None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"matches": []}));
    assert_eq!(mock.calls("GET", "/api/books/b00000000002"), 0);
    assert_eq!(mock.calls("GET", "/api/books/b00000000003"), 0);
    assert_eq!(mock.book_calls(&book4), 1);
}

#[tokio::test]
async fn isbn_pagination_is_capped_at_ten_pages() {
    let mock = MockServer::start().await;
    let rel = id('r', 1);
    {
        let mut state = mock.state();
        state.release_list.insert(
            String::new(),
            MockResponse::json(json!([{"id": rel}])).header("X-Next-Cursor", "p1"),
        );
        for page in 1..=9 {
            state.release_list.insert(
                format!("p{page}"),
                MockResponse::json(json!([{"id": rel}]))
                    .header("X-Next-Cursor", &format!("p{}", page + 1)),
            );
        }
        state.releases.insert(
            rel.clone(),
            MockResponse::raw(404, r#"{"error":"not found"}"#),
        );
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);
    let response = get(&app, &search_uri(&[("isbn", "9781772307863")]), None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"matches": []}));
    assert_eq!(mock.calls("GET", "/api/releases"), 10);
    let cursors: Vec<String> = mock
        .requests()
        .into_iter()
        .filter(|request| request.path == "/api/releases")
        .map(|request| request.query().get("cursor").cloned().unwrap_or_default())
        .collect();
    assert_eq!(cursors.last().map(String::as_str), Some("p9"));
}

#[tokio::test]
async fn asin_search_returns_only_matched_release_with_all_mapped_fields() {
    let mock = MockServer::start().await;
    let asin = "b0abc123de";
    let mut book = fixture_book();
    book["matchedReleaseId"] = json!("wLfkpFLWFidp");
    let mut sibling = book["releases"][0].clone();
    sibling["id"] = json!(id('r', 9));
    book["releases"].as_array_mut().unwrap().push(sibling);
    {
        let mut state = mock.state();
        state
            .audible_external
            .insert("B0ABC123DE".to_string(), MockResponse::json(book));
        state.search = Some(MockResponse::json(fixture_search()));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    let response = get(
        &app,
        &search_uri(&[
            ("asin", asin),
            ("query", "Ignored Title"),
            ("isbn", "9781772307863"),
            ("limit", "5"),
        ]),
        None,
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert!(body.get("partial").is_none());
    let matches = body["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1);
    let candidate = &matches[0];
    assert_eq!(candidate["providerId"], "wLfkpFLWFidp");
    assert_eq!(candidate["mediaType"], "audiobook");
    assert_eq!(candidate["title"], "Andorra: The Leah Chronicles");
    assert_eq!(candidate["authors"], json!(["Devon C. Ford"]));
    assert_eq!(candidate["narrators"], json!(["Kate Reading"]));
    assert_eq!(candidate["publisher"], "Podium Audio");
    assert_eq!(candidate["publishedDate"], "2018-12-18");
    assert_eq!(candidate["publishedYear"], "2018");
    assert_eq!(candidate["languageCode"], "en");
    assert_eq!(candidate["isbn13"], "9781772307863");
    assert!(candidate.get("isbn10").is_none());
    assert_eq!(candidate["duration"], json!(8 * 3600 + 33 * 60 + 57));
    assert_eq!(
        candidate["series"],
        json!([{"series": "After It Happened", "sequence": "7"}])
    );
    assert_eq!(
        candidate["url"],
        "https://audiobookdb.org/releases/wLfkpFLWFidp"
    );
    assert_eq!(candidate["abridged"], false);
    assert_eq!(
        candidate["cover"],
        "https://cdn.audiobookdb.org/8411269df7555beb13a53e9d4822f424f4f05c32e3ada5b1bc11f7f8fabba992/source.jpg:book"
    );
    assert_eq!(candidate["coverWidth"], 2400);
    assert_eq!(candidate["coverHeight"], 2400);

    assert_eq!(mock.calls("POST", "/api/search"), 0);
    assert_eq!(mock.calls("GET", "/api/releases"), 0);
    assert_eq!(mock.calls("GET", "/api/books/rYHaFMg86Yen"), 0);
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/api/auth/quota");
    let audible_request = &requests[1];
    assert_eq!(audible_request.method, "GET");
    assert_eq!(
        audible_request.path,
        "/api/audiobooks/external/audible/B0ABC123DE"
    );
    assert_eq!(audible_request.header("x-api-key"), Some(KEY));
    assert_eq!(
        audible_request.header("user-agent"),
        Some("bookorbit-audiobookdb-provider/0.1.0 (+https://github.com/bookorbit/bookorbit-metadata-providers)")
    );
    assert_eq!(audible_request.header("accept"), Some("application/json"));
    assert_eq!(mock.audible_calls("B0ABC123DE"), 1);

    let response = get(&app, &search_uri(&[("asin", asin), ("limit", "0")]), None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["matches"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn missing_book_title_is_an_upstream_failure_in_title_and_asin_searches() {
    let mock = MockServer::start().await;
    let book_id = id('b', 1);
    let release_id = id('r', 1);
    {
        let mut state = mock.state();
        let mut missing = adapted_book(&book_id, &[&release_id]);
        missing.as_object_mut().unwrap().remove("title");
        state.search = Some(MockResponse::json(hits(std::slice::from_ref(&book_id))));
        state.books.insert(book_id.clone(), book_response(missing));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);
    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::BAD_GATEWAY);

    let asin = "B0ABC123DE";
    let mut missing = fixture_book();
    missing.as_object_mut().unwrap().remove("title");
    missing["matchedReleaseId"] = json!("wLfkpFLWFidp");
    {
        let mut state = mock.state();
        state
            .audible_external
            .insert(asin.to_string(), MockResponse::json(missing));
    }
    let response = get(&app, &search_uri(&[("asin", asin)]), None).await;
    assert_eq!(response.status, StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn malformed_title_hydration_is_partial_when_another_book_succeeds() {
    let mock = MockServer::start().await;
    let good_id = id('a', 1);
    let bad_id = id('b', 1);
    let release_id = id('r', 1);
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(hits(&[good_id.clone(), bad_id.clone()])));
        state.books.insert(
            good_id.clone(),
            book_response(adapted_book(&good_id, &[&release_id])),
        );
        let mut missing = adapted_book(&bad_id, &[&id('r', 2)]);
        missing.as_object_mut().unwrap().remove("title");
        state.books.insert(bad_id, book_response(missing));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);
    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert_eq!(body["partial"], true);
    assert_eq!(body["matches"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn asin_search_has_no_fallback_and_returns_empty_for_missing_hidden_or_mismatched_release() {
    let mock = MockServer::start().await;
    let asin = "B0ABC123DE";
    let book_id = id('b', 1);
    let release_a = id('r', 1);
    let release_b = id('r', 2);
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(fixture_search()));
        state
            .books
            .insert("rYHaFMg86Yen".to_string(), book_response(fixture_book()));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);
    let uri = search_uri(&[
        ("asin", "b0abc123de"),
        ("query", "Andorra"),
        ("isbn", "9781772307863"),
    ]);

    let response = get(&app, &uri, None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"matches": []}));

    {
        let mut state = mock.state();
        let mut missing_matched = fixture_book();
        missing_matched
            .as_object_mut()
            .unwrap()
            .remove("matchedReleaseId");
        state
            .audible_external
            .insert(asin.to_string(), MockResponse::json(missing_matched));
    }
    let response = get(&app, &uri, None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"matches": []}));

    {
        let mut state = mock.state();
        let mut mismatched = adapted_book(&book_id, &[&release_a]);
        mismatched["matchedReleaseId"] = json!(release_b);
        state
            .audible_external
            .insert(asin.to_string(), MockResponse::json(mismatched));
    }
    let response = get(&app, &uri, None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"matches": []}));

    {
        let mut state = mock.state();
        let mut hidden_release = adapted_book(&book_id, &[&release_a, &release_b]);
        hidden_release["releases"][1]["isHidden"] = json!(true);
        hidden_release["matchedReleaseId"] = json!(release_b);
        state
            .audible_external
            .insert(asin.to_string(), MockResponse::json(hidden_release));
    }
    let response = get(&app, &uri, None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"matches": []}));

    {
        let mut state = mock.state();
        let mut hidden_book = adapted_book(&book_id, &[&release_a]);
        hidden_book["isHidden"] = json!(true);
        hidden_book["matchedReleaseId"] = json!(release_a);
        state
            .audible_external
            .insert(asin.to_string(), MockResponse::json(hidden_book));
    }
    let response = get(&app, &uri, None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"matches": []}));

    assert_eq!(mock.calls("POST", "/api/search"), 0);
    assert_eq!(mock.calls("GET", "/api/releases"), 0);
    assert_eq!(
        mock.requests()
            .iter()
            .filter(|request| request.path.starts_with("/api/books/"))
            .count(),
        0
    );
    assert_eq!(mock.audible_calls(asin), 5);
}

#[tokio::test]
async fn invalid_asin_returns_empty_without_contacting_upstream() {
    let mock = MockServer::start().await;
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(fixture_search()));
        state
            .books
            .insert("rYHaFMg86Yen".to_string(), book_response(fixture_book()));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    for bad in [
        "short",
        "12345678901",
        "123456789!",
        "12345678 9",
        "B0ABC123D",
        "B0ABC123DEF",
    ] {
        let response = get(
            &app,
            &search_uri(&[
                ("asin", bad),
                ("query", "Andorra"),
                ("isbn", "9781772307863"),
            ]),
            None,
        )
        .await;
        assert_eq!(response.status, StatusCode::OK, "bad asin {bad}");
        assert_eq!(response.json(), json!({"matches": []}), "bad asin {bad}");
    }
    let response = get(&app, &search_uri(&[("asin", "short")]), None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"matches": []}));
    assert_eq!(
        get(&app, "/search?asin=%20%20", None).await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(&app, "/search", None).await.status,
        StatusCode::BAD_REQUEST
    );
    assert!(
        mock.requests().is_empty(),
        "invalid asin must not contact upstream or run proof"
    );
}

#[tokio::test]
async fn asin_search_preserves_upstream_error_semantics() {
    let mock = MockServer::start().await;
    let asin = "B0ABC123DE";
    let uri = search_uri(&[("asin", asin)]);
    let (logger, logs) = capture_logger();
    let app = fast_app(&mock.base_url, logger.clone());

    {
        let mut state = mock.state();
        state.audible_external.insert(
            asin.to_string(),
            MockResponse::status(429).header("Retry-After", "7"),
        );
    }
    let response = get(&app, &uri, None).await;
    assert_eq!(response.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers.get(header::RETRY_AFTER).unwrap(), "7");
    let app = fast_app(&mock.base_url, logger.clone());

    for status in [401, 403] {
        {
            let mut state = mock.state();
            state
                .audible_external
                .insert(asin.to_string(), MockResponse::raw(status, "{}"));
        }
        let response = get(&app, &uri, None).await;
        assert_eq!(response.status, StatusCode::BAD_GATEWAY, "status {status}");
    }
    for status in [500, 503] {
        {
            let mut state = mock.state();
            state
                .audible_external
                .insert(asin.to_string(), MockResponse::raw(status, "{}"));
        }
        let response = get(&app, &uri, None).await;
        assert_eq!(response.status, StatusCode::BAD_GATEWAY, "status {status}");
    }
    {
        let mut state = mock.state();
        state
            .audible_external
            .insert(asin.to_string(), MockResponse::raw(200, "not json"));
    }
    let response = get(&app, &uri, None).await;
    assert_eq!(response.status, StatusCode::BAD_GATEWAY);

    let joined = logs.lock().unwrap().join("\n");
    assert!(joined.contains("configured AudiobookDB API key rejected"));
    assert!(!joined.contains(KEY));
    assert!(!joined.contains(asin));
    assert_eq!(mock.audible_calls(asin), 6);
}

#[tokio::test]
async fn lookup_returns_one_candidate_and_404s_for_invalid_missing_or_hidden_records() {
    let mock = MockServer::start().await;
    let release = "wLfkpFLWFidp";
    let book = "rYHaFMg86Yen";
    {
        let mut state = mock.state();
        let mut book_value = fixture_book();
        book_value["releases"][0]
            .as_object_mut()
            .unwrap()
            .remove("abridged");
        state
            .books
            .insert(book.to_string(), book_response(book_value));
        state
            .releases
            .insert(release.to_string(), release_response(fixture_release()));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    let response = get(&app, &format!("/book/{release}"), None).await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert_eq!(body["providerId"], release);
    assert_eq!(body["title"], "Andorra: The Leah Chronicles");
    assert_eq!(body["abridged"], false);
    assert_eq!(body["mediaType"], "audiobook");
    assert_eq!(mock.release_calls(release), 1);
    assert_eq!(mock.book_calls(book), 1);

    let invalid_mock = MockServer::start().await;
    let (logger, _) = capture_logger();
    let invalid_app = fast_app(&invalid_mock.base_url, logger);
    for bad in [
        "short",
        "1234567890123",
        "12345678901!",
        "%20wLfkpFLWFidp%20",
    ] {
        let response = get(&invalid_app, &format!("/book/{bad}"), None).await;
        assert_eq!(response.status, StatusCode::NOT_FOUND, "bad id {bad}");
    }
    assert!(invalid_mock.requests().is_empty());

    {
        let mut state = mock.state();
        state.releases.insert(
            id('r', 1),
            MockResponse::raw(404, r#"{"error":"not found"}"#),
        );
        let mut hidden = adapted_release(&id('r', 2), &id('b', 2));
        hidden["isHidden"] = json!(true);
        state.releases.insert(id('r', 2), release_response(hidden));
        let mut parentless = adapted_release(&id('r', 3), &id('b', 3));
        parentless["book"] = json!({});
        state
            .releases
            .insert(id('r', 3), release_response(parentless));
        let mut hidden_book_ref = adapted_release(&id('r', 4), &id('b', 4));
        hidden_book_ref["book"]["isHidden"] = json!(true);
        state
            .releases
            .insert(id('r', 4), release_response(hidden_book_ref));
        state.releases.insert(
            id('r', 5),
            release_response(adapted_release(&id('r', 5), &id('b', 5))),
        );
        let mut hidden_book = adapted_book(&id('b', 5), &[&id('r', 5)]);
        hidden_book["isHidden"] = json!(true);
        state.books.insert(id('b', 5), book_response(hidden_book));
        state.releases.insert(
            id('r', 6),
            release_response(adapted_release(&id('r', 6), &id('b', 6))),
        );
        state.books.insert(
            id('b', 6),
            book_response(adapted_book(&id('b', 6), &[&id('r', 7)])),
        );
    }
    for (releases, release_id, expected_book_calls) in [
        ("missing", id('r', 1), 0),
        ("hidden", id('r', 2), 0),
        ("parentless", id('r', 3), 0),
        ("hidden book ref", id('r', 4), 0),
        ("hidden book", id('r', 5), 1),
        ("absent release", id('r', 6), 1),
    ] {
        let before = mock.requests().len();
        let response = get(&app, &format!("/book/{release_id}"), None).await;
        assert_eq!(response.status, StatusCode::NOT_FOUND, "{releases}");
        let after = mock.requests();
        let book_calls = after[before..]
            .iter()
            .filter(|request| request.path.starts_with("/api/books/"))
            .count();
        assert_eq!(book_calls, expected_book_calls, "{releases}");
    }
}

#[tokio::test]
async fn lookup_by_release_id_never_falls_back_to_a_sibling_release() {
    let mock = MockServer::start().await;
    let book = id('b', 1);
    let release_a = id('r', 1);
    let release_b = id('r', 2);
    {
        let mut state = mock.state();
        let book_value = adapted_book(&book, &[&release_a, &release_b]);
        state.books.insert(book.clone(), book_response(book_value));
        state.releases.insert(
            release_a.clone(),
            release_response(adapted_release(&release_a, &book)),
        );
        state.releases.insert(
            release_b.clone(),
            release_response(adapted_release(&release_b, &book)),
        );
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    for release in [&release_a, &release_b] {
        let response = get(&app, &format!("/book/{release}"), None).await;
        assert_eq!(response.status, StatusCode::OK);
        assert_eq!(response.json()["providerId"], release.as_str());
    }

    {
        let mut state = mock.state();
        state.releases.insert(
            release_b.clone(),
            MockResponse::raw(404, r#"{"error":"not found"}"#),
        );
    }
    let response = get(&app, &format!("/book/{release_b}"), None).await;
    assert_eq!(response.status, StatusCode::NOT_FOUND);
    assert!(!response.body.contains(&release_a));

    let response = get(&app, &format!("/book/{release_a}"), None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["providerId"], release_a);
}

#[tokio::test]
async fn lookup_uses_book_title_and_does_not_require_release_title() {
    let mock = MockServer::start().await;
    let release = id('r', 1);
    let book = id('b', 1);
    {
        let mut state = mock.state();
        let mut detail = adapted_release(&release, &book);
        detail.as_object_mut().unwrap().remove("title");
        state
            .releases
            .insert(release.clone(), release_response(detail));
        state.books.insert(
            book.clone(),
            book_response(adapted_book(&book, &[&release])),
        );
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);
    let response = get(&app, &format!("/book/{release}"), None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["title"], "Andorra: The Leah Chronicles");

    {
        let mut state = mock.state();
        let mut book_value = adapted_book(&book, &[&release]);
        book_value.as_object_mut().unwrap().remove("title");
        state.books.insert(book.clone(), book_response(book_value));
    }
    let response = get(&app, &format!("/book/{release}"), None).await;
    assert_eq!(response.status, StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn lookup_maps_upstream_failures_to_contract_statuses() {
    let mock = MockServer::start().await;
    let release = id('r', 1);
    {
        let mut state = mock.state();
        state.releases.insert(
            release.clone(),
            MockResponse::raw(500, r#"{"error":"down"}"#),
        );
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger.clone());

    assert_eq!(
        get(&app, &format!("/book/{release}"), None).await.status,
        StatusCode::BAD_GATEWAY
    );

    {
        let mut state = mock.state();
        state
            .releases
            .insert(release.clone(), MockResponse::raw(200, "not json"));
    }
    assert_eq!(
        get(&app, &format!("/book/{release}"), None).await.status,
        StatusCode::BAD_GATEWAY
    );

    {
        let mut state = mock.state();
        state.releases.insert(
            release.clone(),
            MockResponse::status(429).header("Retry-After", "12"),
        );
    }
    let response = get(&app, &format!("/book/{release}"), None).await;
    assert_eq!(response.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers.get(header::RETRY_AFTER).unwrap(), "12");
    let app = fast_app(&mock.base_url, logger.clone());

    {
        let mut state = mock.state();
        let book = id('b', 1);
        state.releases.insert(
            release.clone(),
            release_response(adapted_release(&release, &book)),
        );
        state
            .books
            .insert(book.clone(), MockResponse::raw(500, r#"{"error":"down"}"#));
    }
    assert_eq!(
        get(&app, &format!("/book/{release}"), None).await.status,
        StatusCode::BAD_GATEWAY
    );

    {
        let mut state = mock.state();
        let book = id('b', 1);
        state
            .books
            .insert(book.clone(), MockResponse::raw(200, "not json"));
    }
    assert_eq!(
        get(&app, &format!("/book/{release}"), None).await.status,
        StatusCode::BAD_GATEWAY
    );

    {
        let mut state = mock.state();
        let book = id('b', 1);
        let mut merged = adapted_book(&book, &[&release]);
        merged["mergedInto"] = json!(id('b', 2));
        state.books.insert(book, book_response(merged));
    }
    assert_eq!(
        get(&app, &format!("/book/{release}"), None).await.status,
        StatusCode::BAD_GATEWAY
    );
}

#[tokio::test]
async fn upstream_429_retry_after_401_403_5xx_and_redirects_map_correctly() {
    let mock = MockServer::start().await;
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::status(429).header("Retry-After", "30"));
    }
    let (logger, logs) = capture_logger();
    let app = fast_app(&mock.base_url, logger.clone());
    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers.get(header::RETRY_AFTER).unwrap(), "30");

    let date = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(120));
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::status(429).header("Retry-After", &date));
    }
    let app = fast_app(&mock.base_url, logger.clone());
    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::TOO_MANY_REQUESTS);
    let seconds: u64 = response
        .headers
        .get(header::RETRY_AFTER)
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((90..=125).contains(&seconds), "seconds={seconds}");

    let past = httpdate::fmt_http_date(SystemTime::now() - Duration::from_secs(10));
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::status(429).header("Retry-After", &past));
    }
    let app = fast_app(&mock.base_url, logger.clone());
    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers.get(header::RETRY_AFTER).unwrap(), "0");

    {
        let mut state = mock.state();
        state.search = Some(MockResponse::status(429));
    }
    let app = fast_app(&mock.base_url, logger.clone());
    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(response.headers.get(header::RETRY_AFTER).is_none());

    for status in [401, 403] {
        {
            let mut state = mock.state();
            state.search = Some(MockResponse::raw(status, "{}"));
        }
        let app = fast_app(&mock.base_url, logger.clone());
        let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
        assert_eq!(response.status, StatusCode::BAD_GATEWAY, "status {status}");
        assert_ne!(response.status, StatusCode::from_u16(status).unwrap());
    }
    for status in [500, 503] {
        {
            let mut state = mock.state();
            state.search = Some(MockResponse::raw(status, "{}"));
        }
        let app = fast_app(&mock.base_url, logger.clone());
        assert_eq!(
            get(&app, &search_uri(&[("query", "Andorra")]), None)
                .await
                .status,
            StatusCode::BAD_GATEWAY,
            "status {status}"
        );
    }
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::raw(200, "not json"));
    }
    let app = fast_app(&mock.base_url, logger.clone());
    assert_eq!(
        get(&app, &search_uri(&[("query", "Andorra")]), None)
            .await
            .status,
        StatusCode::BAD_GATEWAY
    );

    let logs = logs.lock().unwrap().join("\n");
    assert!(logs.contains("configured AudiobookDB API key rejected"));
    assert!(!logs.contains(KEY));
}

#[tokio::test]
async fn merged_records_answer_as_the_survivor() {
    let mock = MockServer::start().await;
    let old_release = id('r', 1);
    let new_release = id('r', 2);
    let old_book = id('b', 1);
    let new_book = id('b', 2);
    {
        let mut state = mock.state();
        state.releases.insert(
            old_release.clone(),
            MockResponse::status(301).header("Location", &format!("/api/releases/{new_release}")),
        );
        state.releases.insert(
            new_release.clone(),
            release_response(adapted_release(&new_release, &old_book)),
        );
        state.books.insert(
            old_book.clone(),
            MockResponse::status(301).header("Location", &format!("/api/books/{new_book}")),
        );
        state.books.insert(
            new_book.clone(),
            book_response(adapted_book(&new_book, &[&new_release])),
        );
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    let response = get(&app, &format!("/book/{old_release}"), None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["providerId"], new_release);
    assert_eq!(mock.release_calls(&new_release), 1);
    assert_eq!(mock.book_calls(&new_book), 1);
}

#[tokio::test]
async fn redirects_never_take_the_api_key_off_the_configured_base() {
    let mock = MockServer::start().await;
    let evil = MockServer::start().await;
    let hit = id('s', 1);
    let survivor = id('s', 2);
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(hits(std::slice::from_ref(&hit))));
        state.books.insert(
            hit.clone(),
            MockResponse::status(301)
                .header("Location", &format!("{}/books/{survivor}", evil.base_url)),
        );
        state.books.insert(
            survivor.clone(),
            book_response(adapted_book(&survivor, &[&id('r', 1)])),
        );
    }
    let (logger, logs) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["matches"].as_array().unwrap().len(), 1);
    assert_eq!(mock.book_calls(&survivor), 1);
    assert!(
        evil.requests().is_empty(),
        "a redirect target must never be contacted"
    );
    assert!(!logs.lock().unwrap().join("\n").contains(KEY));
}

#[tokio::test]
async fn redirects_that_name_no_record_or_loop_are_failures() {
    let mock = MockServer::start().await;
    let elsewhere = id('r', 1);
    let looped_a = id('r', 2);
    let looped_b = id('r', 3);
    {
        let mut state = mock.state();
        state.releases.insert(
            elsewhere.clone(),
            MockResponse::status(302).header("Location", "/login"),
        );
        for (from, to) in [(&looped_a, &looped_b), (&looped_b, &looped_a)] {
            state.releases.insert(
                from.clone(),
                MockResponse::status(301).header("Location", &format!("/api/releases/{to}")),
            );
        }
    }
    let (logger, logs) = capture_logger();
    let app = fast_app(&mock.base_url, logger);

    for release in [&elsewhere, &looped_a] {
        let response = get(&app, &format!("/book/{release}"), None).await;
        assert_eq!(response.status, StatusCode::BAD_GATEWAY);
    }
    let logs = logs.lock().unwrap().join("\n");
    assert!(logs.contains("answered 302"));
    assert!(logs.contains("redirected too many times"));
}

#[tokio::test]
async fn credential_proof_failures_fail_closed_without_catalog_calls() {
    let failure_responses = vec![
        ("401", MockResponse::raw(401, "{}")),
        (
            "missing scope",
            MockResponse::json(json!({"grantedScopes": ["catalog:read", "catalog:search"]})),
        ),
        (
            "session scope",
            MockResponse::json(
                json!({"scope": "session", "grantedScopes": ["catalog:read", "catalog:search"]}),
            ),
        ),
        (
            "missing search scope",
            MockResponse::json(json!({"scope": "api_key", "grantedScopes": ["catalog:read"]})),
        ),
        (
            "missing read scope",
            MockResponse::json(json!({"scope": "api_key", "grantedScopes": ["catalog:search"]})),
        ),
        (
            "null grantedScopes",
            MockResponse::json(json!({"scope": "api_key", "grantedScopes": null})),
        ),
        ("500", MockResponse::raw(500, "{}")),
        ("malformed quota", MockResponse::raw(200, "not json")),
        (
            "positional array",
            MockResponse::raw(200, r#"["catalog:read","catalog:search"]"#),
        ),
        (
            "grantedScopes not an array",
            MockResponse::json(json!({"scope": "api_key", "grantedScopes": "catalog:read"})),
        ),
    ];

    for (name, quota) in failure_responses {
        let mock = MockServer::start().await;
        {
            let mut state = mock.state();
            state.quota = Some(quota);
            state.search = Some(MockResponse::json(fixture_search()));
            state
                .books
                .insert("rYHaFMg86Yen".to_string(), book_response(fixture_book()));
        }
        let (logger, logs) = capture_logger();
        let app = fast_app(&mock.base_url, logger);
        let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
        assert_eq!(response.status, StatusCode::BAD_GATEWAY, "{name}");
        assert_eq!(mock.calls("POST", "/api/search"), 0, "{name}");
        assert_eq!(mock.book_calls("rYHaFMg86Yen"), 0, "{name}");
        let logs = logs.lock().unwrap().join("\n");
        assert!(logs.contains("[proof] [fail]"), "{name}: {logs}");
        assert!(!logs.contains(KEY), "{name}");
    }

    let mock = MockServer::start().await;
    let release = id('r', 1);
    {
        let mut state = mock.state();
        state.quota = Some(MockResponse::raw(401, "{}"));
        state.releases.insert(
            release.clone(),
            release_response(adapted_release(&release, &id('b', 1))),
        );
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);
    assert_eq!(
        get(&app, &format!("/book/{release}"), None).await.status,
        StatusCode::BAD_GATEWAY
    );
    assert_eq!(mock.release_calls(&release), 0);

    let invalid_mock = MockServer::start().await;
    {
        let mut state = invalid_mock.state();
        state.quota = Some(MockResponse::raw(401, "{}"));
    }
    let (logger, _) = capture_logger();
    let invalid_app = fast_app(&invalid_mock.base_url, logger);
    assert_eq!(
        get(&invalid_app, "/book/short", None).await.status,
        StatusCode::NOT_FOUND
    );
    assert!(invalid_mock.requests().is_empty());
}

#[tokio::test]
async fn proof_preserves_upstream_throttling() {
    let mock = MockServer::start().await;
    {
        let mut state = mock.state();
        state.quota = Some(MockResponse::status(429).header("Retry-After", "9"));
        state.search = Some(MockResponse::json(fixture_search()));
    }
    let (logger, logs) = capture_logger();
    let app = fast_app(&mock.base_url, logger);
    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers.get(header::RETRY_AFTER).unwrap(), "9");
    assert_eq!(mock.calls("POST", "/api/search"), 0);
    let logs = logs.lock().unwrap().join("\n");
    assert!(logs.contains("[proof] [fail]"));
    assert!(!logs.contains(KEY));
}

#[tokio::test]
async fn shared_limiter_honors_retry_after_without_another_upstream_call() {
    let mock = MockServer::start().await;
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::status(429).header("Retry-After", "30"));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);
    let first = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(first.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(first.headers.get(header::RETRY_AFTER).unwrap(), "30");
    let started = std::time::Instant::now();
    let second = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(second.status, StatusCode::TOO_MANY_REQUESTS);
    let seconds: u64 = second
        .headers
        .get(header::RETRY_AFTER)
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=30).contains(&seconds), "seconds={seconds}");
    assert!(started.elapsed() < Duration::from_millis(500));
    assert_eq!(mock.calls("GET", "/api/auth/quota"), 1);
    assert_eq!(mock.calls("POST", "/api/search"), 1);
}

#[tokio::test]
async fn oversized_retry_after_is_clamped() {
    let mock = MockServer::start().await;
    {
        let mut state = mock.state();
        let huge = u64::MAX.to_string();
        state.search = Some(MockResponse::status(429).header("Retry-After", &huge));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);
    let first = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(first.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(first.headers.get(header::RETRY_AFTER).unwrap(), "86400");
    let second = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(second.status, StatusCode::TOO_MANY_REQUESTS);
    let seconds: u64 = second
        .headers
        .get(header::RETRY_AFTER)
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=86_400).contains(&seconds), "seconds={seconds}");
    assert_eq!(mock.calls("POST", "/api/search"), 1);
}

#[tokio::test]
async fn successful_proof_is_cached_for_the_process() {
    let mock = MockServer::start().await;
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(json!([])));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);
    assert_eq!(
        get(&app, &search_uri(&[("query", "Andorra")]), None)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        get(&app, &search_uri(&[("query", "Andorra")]), None)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(mock.calls("GET", "/api/auth/quota"), 1);
    assert_eq!(mock.calls("POST", "/api/search"), 2);
}

#[tokio::test]
async fn legacy_key_quota_without_granted_scopes_is_accepted() {
    let mock = MockServer::start().await;
    {
        let mut state = mock.state();
        state.quota = Some(MockResponse::json(json!({
            "scope": "api_key",
            "used": 0,
            "limit": 10000,
            "remaining": 10000,
            "resetAt": "2026-12-24T00:00:00Z"
        })));
        state.search = Some(MockResponse::json(json!([])));
    }
    let (logger, _) = capture_logger();
    let app = fast_app(&mock.base_url, logger);
    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json(), json!({"matches": []}));
    assert_eq!(mock.calls("GET", "/api/auth/quota"), 1);
    assert_eq!(mock.calls("POST", "/api/search"), 1);
}

#[tokio::test]
async fn request_timeout_cancels_hydration_and_does_not_start_queued_work() {
    let mock = MockServer::start().await;
    let book_a = id('a', 1);
    let book_b = id('b', 1);
    let release_a = id('r', 1);
    let release_b = id('r', 2);
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(hits(&[book_a.clone(), book_b.clone()])));
        state.books.insert(
            book_a.clone(),
            book_response(adapted_book(&book_a, &[&release_a])).delay(Duration::from_millis(500)),
        );
        state.books.insert(
            book_b.clone(),
            book_response(adapted_book(&book_b, &[&release_b])),
        );
    }
    let (logger, _) = capture_logger();
    let app = provider_app(
        &mock.base_url,
        KEY,
        Duration::from_millis(1),
        Duration::from_millis(120),
        None,
        logger,
    );
    let started = std::time::Instant::now();
    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    let elapsed = started.elapsed();
    assert_eq!(response.status, StatusCode::BAD_GATEWAY);
    assert!(elapsed < Duration::from_millis(400), "elapsed={elapsed:?}");
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(mock.book_calls(&book_a), 1);
    assert_eq!(mock.book_calls(&book_b), 0);
}

#[tokio::test]
async fn request_timeout_preserves_completed_matches_as_partial() {
    let mock = MockServer::start().await;
    let book_a = id('a', 1);
    let book_b = id('b', 1);
    let book_c = id('c', 1);
    let release_a = id('r', 1);
    let release_b = id('r', 2);
    let release_c = id('r', 3);
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(hits(&[
            book_a.clone(),
            book_b.clone(),
            book_c.clone(),
        ])));
        state.books.insert(
            book_a.clone(),
            book_response(adapted_book(&book_a, &[&release_a])),
        );
        state.books.insert(
            book_b.clone(),
            book_response(adapted_book(&book_b, &[&release_b])).delay(Duration::from_millis(500)),
        );
        state.books.insert(
            book_c.clone(),
            book_response(adapted_book(&book_c, &[&release_c])),
        );
    }
    let (logger, _) = capture_logger();
    let app = provider_app(
        &mock.base_url,
        KEY,
        Duration::from_millis(1),
        Duration::from_millis(200),
        None,
        logger,
    );
    let started = std::time::Instant::now();
    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    let elapsed = started.elapsed();
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    assert_eq!(body["partial"], true);
    assert_eq!(body["matches"].as_array().unwrap().len(), 1);
    assert_eq!(body["matches"][0]["providerId"], release_a);
    assert!(elapsed < Duration::from_millis(450), "elapsed={elapsed:?}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(mock.book_calls(&book_c), 0);
}

#[tokio::test]
async fn upstream_calls_are_serial() {
    let mock = MockServer::start().await;
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(json!([])));
    }
    let (logger, _) = capture_logger();
    let interval = Duration::from_millis(80);
    let app = provider_app(
        &mock.base_url,
        KEY,
        interval,
        Duration::from_secs(2),
        None,
        logger,
    );
    let uri = search_uri(&[("query", "Andorra")]);
    let (first, second) = tokio::join!(get(&app, &uri, None), get(&app, &uri, None));
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(second.status, StatusCode::OK);

    let state = mock.state();
    assert_eq!(
        state.max_active, 1,
        "only one upstream call may run at once"
    );
    assert_eq!(state.requests.len(), 3);
    assert_eq!(
        audiobookdb_provider::source::MIN_CALL_INTERVAL,
        Duration::from_millis(300)
    );
}

#[tokio::test]
async fn logs_include_path_status_duration_and_never_secrets_or_queries() {
    let mock = MockServer::start().await;
    let valid_release = id('r', 1);
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::raw(500, "{}"));
        state.release_list.insert(
            String::new(),
            MockResponse::status(429).header("Retry-After", "10"),
        );
        state
            .releases
            .insert(valid_release.clone(), MockResponse::raw(401, "{}"));
    }
    let (logger, logs) = capture_logger();
    let app = provider_app(
        &mock.base_url,
        "super-secret-api-key",
        Duration::from_millis(1),
        Duration::from_secs(2),
        Some("Bearer inbound-secret".to_string()),
        logger,
    );
    let auth = Some("Bearer inbound-secret");
    assert_eq!(
        get(
            &app,
            &search_uri(&[("query", "VerySecretTitle"), ("author", "VerySecretAuthor")]),
            auth
        )
        .await
        .status,
        StatusCode::BAD_GATEWAY
    );
    assert_eq!(
        get(&app, &format!("/book/{valid_release}"), auth)
            .await
            .status,
        StatusCode::BAD_GATEWAY
    );
    assert_eq!(
        get(
            &app,
            &search_uri(&[("isbn", "9780000000000"), ("query", "VerySecretTitle")]),
            auth
        )
        .await
        .status,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        get(&app, &search_uri(&[("query", "VerySecretTitle")]), None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );

    let joined = logs.lock().unwrap().join("\n");
    assert!(joined.contains("[http] method=GET path=/search status=502"));
    assert!(joined.contains("[http] method=GET path=/search status=429"));
    assert!(joined.contains("[http] method=GET path=/book/{id} status=502"));
    assert!(joined.contains("[http] method=GET path=/search status=401"));
    assert!(joined.contains("duration_ms="));
    assert!(joined.contains("configured AudiobookDB API key rejected"));
    for secret in [
        "super-secret-api-key",
        "VerySecretTitle",
        "VerySecretAuthor",
        "9780000000000",
        "Bearer inbound-secret",
        "http://127.0.0.1",
    ] {
        assert!(
            !joined.contains(secret),
            "logs must not contain {secret}: {joined}"
        );
    }
}

#[tokio::test]
async fn json_parse_errors_do_not_log_echoed_upstream_values() {
    let mock = MockServer::start().await;
    let hit = id('s', 1);
    {
        let mut state = mock.state();
        state.search = Some(MockResponse::json(hits(std::slice::from_ref(&hit))));
        state.books.insert(
            hit.clone(),
            MockResponse::json(json!({
                "id": hit,
                "title": "Book",
                "images": "VerySecretEchoedValue"
            })),
        );
    }
    let (logger, logs) = capture_logger();
    let app = fast_app(&mock.base_url, logger);
    let response = get(&app, &search_uri(&[("query", "Andorra")]), None).await;
    assert_eq!(response.status, StatusCode::BAD_GATEWAY);
    let joined = logs.lock().unwrap().join("\n");
    assert!(joined.contains("data error"));
    assert!(!joined.contains("VerySecretEchoedValue"));
    assert!(!joined.contains(KEY));
}
