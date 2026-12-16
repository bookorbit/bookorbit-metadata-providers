mod mapping;
mod server;
mod sevenseas;

use std::sync::Arc;
use std::time::Duration;

pub const VERSION: &str = "0.1.0";

pub struct Config {
    pub auth_token: Option<String>,
    /// Leaves out Ghost Ship, Seven Seas' 18+ imprint: search skips it, a lookup is not found.
    pub exclude_adult: bool,
    pub max_concurrency: usize,
    pub min_interval: Duration,
}

#[tokio::main]
async fn main() {
    let port = env("PORT", "8080");
    let site = env("SEVENSEAS_SITE", sevenseas::SITE);
    let user_agent = env(
        "USER_AGENT",
        &format!("bookorbit-sevenseas-provider/{VERSION}"),
    );
    // Seven Seas publishes no limit. Its site is a WordPress install behind Cloudflare, so one
    // request at a time, half a second apart, whatever the clients ask for.
    let cfg = Config {
        auth_token: std::env::var("AUTH_TOKEN")
            .ok()
            .filter(|token| !token.is_empty()),
        exclude_adult: matches!(
            env("EXCLUDE_ADULT", "false").to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        max_concurrency: env("MAX_CONCURRENCY", "1").parse().unwrap_or(1).max(1),
        min_interval: Duration::from_millis(env("MIN_INTERVAL_MS", "500").parse().unwrap_or(500)),
    };
    let client = sevenseas::Client::new(&site, &user_agent, cfg.max_concurrency, cfg.min_interval);
    eprintln!(
        "[provider] [start] port={port} site={site} exclude_adult={} version={VERSION} - listening",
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
