mod mangapassion;
mod mapping;
mod server;

use std::sync::Arc;
use std::time::Duration;

pub const VERSION: &str = "0.1.0";

pub struct Config {
    pub auth_token: Option<String>,
    /// Leave works Manga-Passion tags as erotic out of search answers.
    pub exclude_adult: bool,
}

#[tokio::main]
async fn main() {
    let port = env("PORT", "8080");
    let api = env("MANGAPASSION_API", "https://api.manga-passion.de");
    let user_agent = env(
        "USER_AGENT",
        &format!("bookorbit-mangapassion-provider/{VERSION}"),
    );
    let cfg = Config {
        auth_token: std::env::var("AUTH_TOKEN")
            .ok()
            .filter(|token| !token.is_empty()),
        exclude_adult: matches!(
            env("EXCLUDE_ADULT", "false").to_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
    };
    // Manga-Passion publishes no limit and its own pages fire a dozen API calls each. Two requests
    // in flight and 250 ms between starts keep a volume search (up to eight calls) near two
    // seconds while staying far below what one person browsing the site sends.
    let client = mangapassion::Client::new(
        &api,
        &user_agent,
        env_number("MAX_CONCURRENCY", 2) as usize,
        Duration::from_millis(env_number("REQUEST_INTERVAL_MS", 250)),
    );
    let app = server::routes(Arc::new(cfg), Arc::new(client));

    let listener = tokio::net::TcpListener::bind((
        "0.0.0.0",
        port.parse::<u16>().expect("PORT must be a port number"),
    ))
    .await
    .expect("could not bind the port");
    eprintln!("[provider] [start] port={port} api={api} version={VERSION} - listening");
    axum::serve(listener, app).await.expect("server stopped");
}

fn env(key: &str, fallback: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

fn env_number(key: &str, fallback: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(fallback)
}
