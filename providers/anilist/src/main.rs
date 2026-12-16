mod anilist;
mod mapping;
mod server;

use std::sync::Arc;
use std::time::Duration;

pub const VERSION: &str = "0.1.0";

pub struct Config {
    pub auth_token: Option<String>,
    /// Gap between requests sent to AniList. AniList documents 90 requests a minute, at times
    /// lowered to 30; the default keeps inside the lower one.
    pub interval: Duration,
    /// Leave out works AniList marks as adult (18+). They are offered by default.
    pub exclude_adult: bool,
    /// A tag becomes a genre from this rank (0-100, how well it fits the work) on.
    pub tag_min_rank: u32,
}

#[tokio::main]
async fn main() {
    let port = env("PORT", "8080");
    let api = env("ANILIST_API", "https://graphql.anilist.co");
    let user_agent = env(
        "USER_AGENT",
        &format!("bookorbit-anilist-provider/{VERSION}"),
    );
    let cfg = Config {
        auth_token: std::env::var("AUTH_TOKEN")
            .ok()
            .filter(|token| !token.is_empty()),
        interval: Duration::from_millis(env_number("REQUEST_INTERVAL_MS", 2000)),
        exclude_adult: env_flag("EXCLUDE_ADULT"),
        tag_min_rank: env_number("TAG_MIN_RANK", 60) as u32,
    };
    let client = anilist::Client::new(&api, &user_agent, cfg.interval);
    eprintln!(
        "[provider] [start] port={port} api={api} version={VERSION} exclude_adult={} - listening",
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

fn env_flag(key: &str) -> bool {
    matches!(
        std::env::var(key)
            .unwrap_or_default()
            .trim()
            .to_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
}
