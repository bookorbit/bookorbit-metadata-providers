mod mapping;
mod ndl;
mod openbd;
mod server;
mod upstream;

use std::sync::Arc;
use std::time::Duration;

use upstream::Gate;

pub const VERSION: &str = "0.1.0";

pub struct Config {
    pub auth_token: Option<String>,
    /// The gap between requests to NDL Search, which every search waits on; announced in
    /// `/provider/info`.
    pub ndl_interval: Duration,
}

#[tokio::main]
async fn main() {
    let port = env("PORT", "8080");
    let openbd_api = env("OPENBD_API", "https://api.openbd.jp");
    let ndl_api = env("NDL_API", "https://ndlsearch.ndl.go.jp");
    let user_agent = env(
        "USER_AGENT",
        &format!("bookorbit-openbd-provider/{VERSION}"),
    );
    // NDL Search asks API users not to send requests in parallel and answers 429 when too many
    // are in flight, so one at a time, a second apart. openBD is built for bulk use.
    let ndl_interval = env_millis("NDL_INTERVAL_MS", 1000);
    let ndl_gate = Gate::new(env_count("NDL_MAX_CONCURRENCY", 1), ndl_interval);
    let openbd_gate = Gate::new(
        env_count("OPENBD_MAX_CONCURRENCY", 2),
        env_millis("OPENBD_INTERVAL_MS", 100),
    );
    let cfg = Config {
        auth_token: std::env::var("AUTH_TOKEN")
            .ok()
            .filter(|token| !token.is_empty()),
        ndl_interval,
    };
    let ndl = ndl::Client::new(&ndl_api, &user_agent, ndl_gate);
    let openbd = openbd::Client::new(&openbd_api, &user_agent, openbd_gate);
    let app = server::routes(Arc::new(cfg), Arc::new(ndl), Arc::new(openbd));

    let port_number = port.parse::<u16>().expect("PORT must be a port number");
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port_number))
        .await
        .expect("could not bind the port");
    eprintln!(
        "[provider] [start] port={port} openbd={openbd_api} ndl={ndl_api} version={VERSION} - listening"
    );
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

fn env_count(key: &str, fallback: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|count| *count > 0)
        .unwrap_or(fallback)
}
