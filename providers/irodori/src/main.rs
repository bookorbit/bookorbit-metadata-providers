mod irodori;
mod mapping;
mod server;

use std::sync::Arc;
use std::time::Duration;

pub const VERSION: &str = "0.1.0";

/// Where record links point, whatever `IRODORI_SITE` the requests go to.
pub const PUBLIC_SITE: &str = "https://irodoricomics.com";

/// A product page is about 750 KB, so the provider never goes faster than this, whatever it is
/// configured to do.
const MIN_REQUEST_INTERVAL_MS: u64 = 500;
const DEFAULT_REQUEST_INTERVAL_MS: u64 = 1000;
const MAX_IN_FLIGHT: usize = 2;

pub struct Config {
    pub auth_token: Option<String>,
    pub request_interval: Duration,
    /// False when the operator asked for all-ages works only.
    pub include_adult: bool,
}

#[tokio::main]
async fn main() {
    let port = env("PORT", "8080");
    let site = env("IRODORI_SITE", PUBLIC_SITE);
    // Not configurable: the provider always says what it is, and is never dressed up as a browser.
    let user_agent = format!("bookorbit-irodori-provider/{VERSION}");
    let interval_ms = std::env::var("REQUEST_INTERVAL_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_REQUEST_INTERVAL_MS)
        .max(MIN_REQUEST_INTERVAL_MS);
    let include_adult = std::env::var("INCLUDE_ADULT")
        .map(|value| !is_false(&value))
        .unwrap_or(true);
    let cfg = Config {
        auth_token: std::env::var("AUTH_TOKEN")
            .ok()
            .filter(|token| !token.is_empty()),
        request_interval: Duration::from_millis(interval_ms),
        include_adult,
    };
    let client = irodori::Client::new(&site, &user_agent, MAX_IN_FLIGHT, cfg.request_interval);
    let app = server::routes(Arc::new(cfg), Arc::new(client));

    let port_number = port.parse::<u16>().expect("PORT must be a port number");
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port_number))
        .await
        .expect("could not bind the port");
    eprintln!(
        "[provider] [start] port={port} site={site} version={VERSION} intervalMs={interval_ms} includeAdult={include_adult} - listening"
    );
    axum::serve(listener, app).await.expect("server stopped");
}

fn env(key: &str, fallback: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

fn is_false(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "false" | "0" | "no" | "off"
    )
}
