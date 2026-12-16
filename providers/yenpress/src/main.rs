mod mapping;
mod server;
mod yenpress;

use std::sync::Arc;
use std::time::Duration;

pub const VERSION: &str = "0.1.0";

/// The key Yen Press's own search page hands every visitor. When it changes, the provider reads
/// the new one off that page.
const SEARCH_KEY: &str = "search-vhfh3tijxttuxhjjmzgajcd4";

pub struct Config {
    pub auth_token: Option<String>,
    /// Leave 18+ (rated M) books out: searches skip them and a lookup answers `404`.
    pub exclude_adult: bool,
}

#[tokio::main]
async fn main() {
    let port = env("PORT", "8080");
    let site = env("YENPRESS_URL", "https://yenpress.com");
    let search = yenpress::SearchEngine {
        api: env(
            "YENPRESS_SEARCH_API",
            "https://enterprise-search.yenpress.com",
        ),
        engine: env("YENPRESS_SEARCH_ENGINE", "yenpress"),
        key: env("YENPRESS_SEARCH_KEY", SEARCH_KEY),
    };
    let user_agent = env(
        "USER_AGENT",
        &format!("bookorbit-yenpress-provider/{VERSION}"),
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
    // Yen Press publishes no rate limit. Two requests in flight, half a second apart, is less
    // than one visitor clicking through the site.
    let gate = yenpress::Gate::new(
        env("MAX_CONCURRENT_REQUESTS", "2").parse().unwrap_or(2),
        Duration::from_millis(env("REQUEST_INTERVAL_MS", "500").parse().unwrap_or(500)),
    );
    let page_ttl = Duration::from_secs(
        60 * env("PAGE_CACHE_MINUTES", "60")
            .parse::<u64>()
            .ok()
            .filter(|minutes| *minutes > 0)
            .unwrap_or(60),
    );
    let client = yenpress::Client::new(&site, search, &user_agent, gate, page_ttl);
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
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}
