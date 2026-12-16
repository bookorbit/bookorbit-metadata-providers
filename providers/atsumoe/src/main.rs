mod atsumoe;
mod mapping;
mod server;

use std::sync::Arc;
use std::time::Duration;

pub const VERSION: &str = "0.1.0";

pub struct Config {
    pub auth_token: Option<String>,
    /// The request gate: at most this many requests to the site at once, their starts at least
    /// this far apart. The site publishes no limits, so the defaults are a reader's pace.
    pub min_interval: Duration,
    pub max_concurrency: usize,
    /// Leave out works the site flags as 18+.
    pub exclude_adult: bool,
}

#[tokio::main]
async fn main() {
    let port = env("PORT", "8080");
    let site = env("ATSUMOE_SITE", "https://atsu.moe");
    let user_agent = env(
        "USER_AGENT",
        &format!("bookorbit-atsumoe-provider/{VERSION}"),
    );
    let cfg = Config {
        auth_token: std::env::var("AUTH_TOKEN")
            .ok()
            .filter(|token| !token.is_empty()),
        min_interval: Duration::from_millis(env_number("MIN_INTERVAL_MS", 500)),
        max_concurrency: env_number("MAX_CONCURRENCY", 2).max(1) as usize,
        exclude_adult: matches!(
            env("EXCLUDE_ADULT", "false").to_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
    };
    let client = atsumoe::Client::new(&site, &user_agent, cfg.min_interval, cfg.max_concurrency);
    eprintln!(
        "[provider] [start] port={port} site={site} min_interval_ms={} max_concurrency={} exclude_adult={} version={VERSION} - listening",
        cfg.min_interval.as_millis(),
        cfg.max_concurrency,
        cfg.exclude_adult
    );
    let app = server::routes(Arc::new(cfg), Arc::new(client));

    let listener = tokio::net::TcpListener::bind((
        "0.0.0.0",
        port.parse::<u16>().expect("PORT must be a port number"),
    ))
    .await
    .expect("could not bind the port");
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
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(fallback)
}
