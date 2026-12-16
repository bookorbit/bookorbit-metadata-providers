mod mapping;
mod nhentai;
mod server;

use std::sync::Arc;
use std::time::Duration;

use nhentai::Limits;

pub const VERSION: &str = "0.1.0";

pub struct Config {
    pub auth_token: Option<String>,
    pub limits: Limits,
}

#[tokio::main]
async fn main() {
    let port = env("PORT", "8080");
    let api = env("NHENTAI_API", "https://nhentai.net");
    let user_agent = env(
        "USER_AGENT",
        &format!("bookorbit-nhentai-provider/{VERSION}"),
    );
    let api_key = std::env::var("NHENTAI_API_KEY")
        .ok()
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty());
    // Anonymous callers get 10 searches, 20 gallery reads and 15 tag lookups a minute per IP
    // (nhentai's 429 answers say so). The defaults stay below that, leaving room for a browser
    // on the same address.
    let limits = Limits {
        search_per_minute: env_number("SEARCH_PER_MINUTE", 8),
        gallery_per_minute: env_number("GALLERY_PER_MINUTE", 16),
        tags_per_minute: env_number("TAGS_PER_MINUTE", 12),
        min_interval: Duration::from_millis(env_number("MIN_INTERVAL_MS", 1000) as u64),
    };
    let cfg = Config {
        auth_token: std::env::var("AUTH_TOKEN")
            .ok()
            .filter(|token| !token.is_empty()),
        limits,
    };
    let keyed = if api_key.is_some() { "yes" } else { "no" };
    let client = nhentai::Client::new(&api, &user_agent, api_key, limits);
    let app = server::routes(Arc::new(cfg), Arc::new(client));

    let port_number = port.parse::<u16>().expect("PORT must be a port number");
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port_number))
        .await
        .expect("could not bind the port");
    eprintln!(
        "[provider] [start] port={port} api={api} apiKey={keyed} version={VERSION} - listening"
    );
    axum::serve(listener, app).await.expect("server stopped");
}

fn env(key: &str, fallback: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

fn env_number(key: &str, fallback: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(fallback)
}
