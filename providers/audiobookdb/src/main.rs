use std::ffi::OsString;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::HeaderValue;

use audiobookdb_provider::logging::Logger;
use audiobookdb_provider::server::{self, Config};
use audiobookdb_provider::source::{AudioBookDb, MIN_CALL_INTERVAL};
use audiobookdb_provider::VERSION;

const DEFAULT_BASE_URL: &str = "https://api.audiobookdb.org/api";
const HTTP_TIMEOUT: Duration = Duration::from_secs(8);
const PROOF_STARTUP_TIMEOUT: Duration = Duration::from_secs(5);

#[tokio::main]
async fn main() {
    let logger = Logger::stderr();

    let port = match std::env::var("PORT")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "8080".to_string())
        .trim()
        .parse::<u16>()
    {
        Ok(port) => port,
        Err(_) => fail(&logger, "PORT must be a port number between 0 and 65535"),
    };

    let api_key = match validate_api_key(std::env::var("AUDIOBOOKDB_API_KEY").unwrap_or_default()) {
        Ok(key) => key,
        Err(message) => fail(&logger, &message),
    };
    let base_url = match normalize_base_url(std::env::var("AUDIOBOOKDB_BASE_URL").ok()) {
        Ok(url) => url,
        Err(message) => fail(&logger, &message),
    };
    let auth_token = match parse_auth_token(std::env::var_os("AUTH_TOKEN")) {
        Ok(token) => token,
        Err(message) => fail(&logger, &message),
    };
    let auth_enabled = auth_token.is_some();

    let source = Arc::new(AudioBookDb::new(
        &base_url,
        &api_key,
        MIN_CALL_INTERVAL,
        HTTP_TIMEOUT,
        logger.clone(),
    ));

    // Verify the outbound key once at startup when the source is reachable.
    // A failure is cached by nothing: requests retry the proof and fail closed.
    match tokio::time::timeout(PROOF_STARTUP_TIMEOUT, source.ensure_proof()).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => {
            logger.line(
                "[provider] [start] credential proof failed; catalog requests fail closed until it succeeds",
            );
        }
        Err(_) => {
            logger.line(
                "[provider] [start] credential proof timed out; catalog requests fail closed until it succeeds",
            );
        }
    }

    let app = server::routes(
        source,
        Config {
            auth_token,
            request_timeout: server::REQUEST_TIMEOUT,
        },
        logger.clone(),
    );
    let listener = match tokio::net::TcpListener::bind(("0.0.0.0", port)).await {
        Ok(listener) => listener,
        Err(error) => fail(&logger, &format!("could not bind port {port}: {error}")),
    };
    logger.line(&format!(
        "[provider] [start] port={port} api={base_url} version={VERSION} auth={auth_enabled} - listening"
    ));
    if let Err(error) = axum::serve(listener, app).await {
        fail(&logger, &format!("server stopped: {error}"));
    }
}

fn fail(logger: &Logger, message: &str) -> ! {
    logger.line(&format!("[provider] [config] [fail] {message}"));
    std::process::exit(1);
}

fn validate_api_key(raw: String) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("AUDIOBOOKDB_API_KEY is required".to_string());
    }
    if trimmed
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(
            "AUDIOBOOKDB_API_KEY must not contain whitespace or control characters".to_string(),
        );
    }
    HeaderValue::from_str(trimmed)
        .map_err(|_| "AUDIOBOOKDB_API_KEY is not a valid HTTP header value".to_string())?;
    Ok(trimmed.to_string())
}

fn normalize_base_url(raw: Option<String>) -> Result<String, String> {
    let raw = raw
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
    let trimmed = raw.trim_end_matches('/').to_string();
    let parsed = reqwest::Url::parse(&trimmed)
        .map_err(|_| "AUDIOBOOKDB_BASE_URL must be a valid URL".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("AUDIOBOOKDB_BASE_URL must use http or https".to_string());
    }
    if parsed.host_str().is_none() {
        return Err("AUDIOBOOKDB_BASE_URL must include a host".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("AUDIOBOOKDB_BASE_URL must not contain credentials".to_string());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("AUDIOBOOKDB_BASE_URL must not contain a query or fragment".to_string());
    }
    Ok(trimmed)
}

fn parse_auth_token(raw: Option<OsString>) -> Result<Option<String>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let token = raw
        .into_string()
        .map_err(|_| "AUTH_TOKEN must be valid UTF-8".to_string())?;
    if token.is_empty() {
        Ok(None)
    } else {
        Ok(Some(token))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_key_is_trimmed_and_rejects_missing_or_bad_values() {
        assert_eq!(validate_api_key("  key-123\n".into()).unwrap(), "key-123");
        assert!(validate_api_key("   ".into()).is_err());
        assert!(validate_api_key("key with space".into()).is_err());
        assert!(validate_api_key("key\twith-tab".into()).is_err());
        assert!(validate_api_key("key\nwith-newline".into()).is_err());
        assert!(validate_api_key("key\u{0007}".into()).is_err());
        let error = validate_api_key("secret key".into()).unwrap_err();
        assert!(!error.contains("secret"));
    }

    #[test]
    fn base_url_defaults_and_trims_trailing_slashes() {
        assert_eq!(
            normalize_base_url(None).unwrap(),
            "https://api.audiobookdb.org/api"
        );
        assert_eq!(
            normalize_base_url(Some(" http://172.17.0.1:8099/api/ ".into())).unwrap(),
            "http://172.17.0.1:8099/api"
        );
        assert!(normalize_base_url(Some("ftp://example.org/api".into())).is_err());
        assert!(normalize_base_url(Some("not a url".into())).is_err());
    }

    #[test]
    fn auth_token_is_optional_and_rejects_invalid_utf8() {
        assert_eq!(parse_auth_token(None).unwrap(), None);
        assert_eq!(parse_auth_token(Some(OsString::from(""))).unwrap(), None);
        assert_eq!(
            parse_auth_token(Some(OsString::from("Bearer s3cret"))).unwrap(),
            Some("Bearer s3cret".to_string())
        );
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let bad = OsString::from_vec(vec![0xff, 0xfe]);
            assert!(parse_auth_token(Some(bad)).is_err());
        }
    }
}
