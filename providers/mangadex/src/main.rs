mod mangadex;
mod mapping;
mod server;

use std::sync::Arc;
use std::time::Duration;

pub const VERSION: &str = "0.1.0";

/// MangaDex's content ratings, mildest first.
pub const CONTENT_RATINGS: [&str; 4] = ["safe", "suggestive", "erotica", "pornographic"];

pub struct Config {
    pub auth_token: Option<String>,
    /// Where record links point.
    pub site: String,
    /// Where cover images are served from.
    pub uploads: String,
    /// The language preferred for titles, descriptions and covers when the client asks for none.
    pub language: String,
    /// Which of MangaDex's content ratings are searched and looked up.
    pub content_ratings: Vec<String>,
    /// The gap between upstream request starts, which `/provider/info` also derives its pacing
    /// hint from.
    pub min_interval: Duration,
}

#[tokio::main]
async fn main() {
    let port = env("PORT", "8080");
    let api = env("MANGADEX_API", "https://api.mangadex.org");
    // MangaDex refuses spoofed browser User-Agents; this one says who is asking.
    let user_agent = env(
        "USER_AGENT",
        &format!("bookorbit-mangadex-provider/{VERSION}"),
    );
    let content_ratings =
        content_ratings(&env("MANGADEX_CONTENT_RATINGS", &CONTENT_RATINGS.join(",")));
    // MangaDex allows about 5 requests a second per IP; 2 in flight and 300 ms between starts
    // stay well inside that, shared with anything else on the same address.
    let concurrency = env("MAX_CONCURRENCY", "2")
        .parse::<usize>()
        .expect("MAX_CONCURRENCY must be a number");
    let min_interval = Duration::from_millis(
        env("MIN_INTERVAL_MS", "300")
            .parse()
            .expect("MIN_INTERVAL_MS must be a number of milliseconds"),
    );
    let cfg = Config {
        auth_token: std::env::var("AUTH_TOKEN")
            .ok()
            .filter(|token| !token.is_empty()),
        site: env("MANGADEX_SITE", "https://mangadex.org"),
        uploads: env("MANGADEX_UPLOADS", "https://uploads.mangadex.org"),
        language: env("MANGADEX_LANGUAGE", "en").to_lowercase(),
        content_ratings,
        min_interval,
    };
    let client = mangadex::Client::new(&api, &user_agent, concurrency, min_interval);
    let ratings = cfg.content_ratings.join(",");
    let app = server::routes(Arc::new(cfg), Arc::new(client));

    let listener = tokio::net::TcpListener::bind((
        "0.0.0.0",
        port.parse::<u16>().expect("PORT must be a port number"),
    ))
    .await
    .expect("could not bind the port");
    eprintln!(
        "[provider] [start] port={port} api={api} contentRatings={ratings} version={VERSION} - listening"
    );
    axum::serve(listener, app).await.expect("server stopped");
}

/// The known ratings named in a comma-separated list; an unknown one stops the start, so a typo
/// never quietly hides or shows a rating.
fn content_ratings(list: &str) -> Vec<String> {
    let ratings: Vec<String> = list
        .split(',')
        .map(|rating| rating.trim().to_lowercase())
        .filter(|rating| !rating.is_empty())
        .collect();
    for rating in &ratings {
        assert!(
            CONTENT_RATINGS.contains(&rating.as_str()),
            "MANGADEX_CONTENT_RATINGS: unknown rating {rating:?}; use {}",
            CONTENT_RATINGS.join(", ")
        );
    }
    assert!(
        !ratings.is_empty(),
        "MANGADEX_CONTENT_RATINGS must name at least one rating"
    );
    ratings
}

fn env(key: &str, fallback: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}
