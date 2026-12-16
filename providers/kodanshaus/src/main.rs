mod kodansha;
mod mapping;
mod server;

use std::sync::Arc;
use std::time::Duration;

pub const VERSION: &str = "0.1.0";

pub struct Config {
    pub auth_token: Option<String>,
    /// Gap between requests sent to kodansha.us. The site publishes no limit; its pages sit behind
    /// Cloudflare's cache, and the default stays well under what a person browsing it sends.
    pub request_interval: Duration,
    /// Leaves out what Kodansha rates 18+ ("Mature"): searches skip it, a lookup is not found.
    pub exclude_adult: bool,
}

#[tokio::main]
async fn main() {
    let port = env("PORT", "8080");
    let site = env("KODANSHA_URL", "https://kodansha.us");
    let user_agent = env(
        "USER_AGENT",
        &format!("bookorbit-kodanshaus-provider/{VERSION}"),
    );
    let cfg = Config {
        auth_token: std::env::var("AUTH_TOKEN")
            .ok()
            .filter(|token| !token.is_empty()),
        request_interval: env_millis("REQUEST_INTERVAL_MS", 500),
        exclude_adult: env_bool("EXCLUDE_ADULT", false),
    };
    let client = kodansha::Client::new(
        &site,
        &user_agent,
        cfg.request_interval,
        env_minutes("VOLUME_CACHE_MINUTES", 60),
    );
    let app = server::routes(Arc::new(cfg), Arc::new(client));

    let listener = tokio::net::TcpListener::bind((
        "0.0.0.0",
        port.parse::<u16>().expect("PORT must be a port number"),
    ))
    .await
    .expect("could not bind the port");
    eprintln!("[provider] [start] port={port} site={site} version={VERSION} - listening");
    axum::serve(listener, app).await.expect("server stopped");
}

fn env(key: &str, fallback: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

fn env_millis(key: &str, fallback: u64) -> Duration {
    Duration::from_millis(
        std::env::var(key)
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(fallback),
    )
}

fn env_minutes(key: &str, fallback: u64) -> Duration {
    Duration::from_secs(
        60 * std::env::var(key)
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|minutes| *minutes > 0)
            .unwrap_or(fallback),
    )
}

fn env_bool(key: &str, fallback: bool) -> bool {
    match std::env::var(key)
        .unwrap_or_default()
        .trim()
        .to_lowercase()
        .as_str()
    {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => fallback,
    }
}
