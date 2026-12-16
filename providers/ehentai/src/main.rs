mod ehentai;
mod mapping;
mod server;

use std::sync::Arc;
use std::time::Duration;

pub const VERSION: &str = "0.1.0";

pub struct Config {
    pub site_base: String,
    pub auth_token: Option<String>,
    /// Leaves adult galleries out: searches cover only Non-H, and an adult id is not found.
    pub exclude_adult: bool,
    /// Gap between upstream requests, reported in `rateLimit`.
    pub interval: Duration,
}

#[tokio::main]
async fn main() {
    let port = env("PORT", "8080");
    let api = env("EHENTAI_API", "https://api.e-hentai.org/api.php");
    let user_agent = env(
        "USER_AGENT",
        &format!("bookorbit-ehentai-provider/{VERSION}"),
    );
    let cfg = Config {
        site_base: env("EHENTAI_SITE", "https://e-hentai.org")
            .trim_end_matches('/')
            .to_string(),
        auth_token: std::env::var("AUTH_TOKEN")
            .ok()
            .filter(|token| !token.is_empty()),
        exclude_adult: matches!(
            env("EHENTAI_EXCLUDE_ADULT", "false")
                .to_lowercase()
                .as_str(),
            "1" | "true" | "yes" | "on"
        ),
        // E-Hentai bans an IP that loads pages too fast, and its API asks for a pause of about 5
        // seconds after 4-5 requests in a row. One request at a time, 1.5 seconds apart, stays
        // below that however many clients ask at once.
        interval: Duration::from_millis(
            std::env::var("EHENTAI_INTERVAL_MS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(1500),
        ),
    };
    let client = ehentai::Client::new(&cfg.site_base, &api, &user_agent, cfg.interval);
    let site = cfg.site_base.clone();
    let exclude_adult = cfg.exclude_adult;
    let app = server::routes(Arc::new(cfg), Arc::new(client));

    let port_number = port.parse::<u16>().expect("PORT must be a port number");
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port_number))
        .await
        .expect("could not bind the port");
    eprintln!(
        "[provider] [start] port={port} site={site} api={api} excludeAdult={exclude_adult} version={VERSION} - listening"
    );
    axum::serve(listener, app).await.expect("server stopped");
}

fn env(key: &str, fallback: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}
