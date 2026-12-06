//! SteamDB's public browser-extension API.
//!
//! Steam store pages cannot call `extension.steamdb.info` through their CSP,
//! so the injected content script queues requests and the CDP pump answers them
//! here. This is the same official endpoint the SteamDB browser extension uses.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const EXTENSION_API: &str = "https://extension.steamdb.info/api";
const CACHE_FOR: Duration = Duration::from_secs(10 * 60);
const MIN_INTERVAL: Duration = Duration::from_secs(1);

static CACHE: std::sync::LazyLock<Mutex<HashMap<String, (Instant, Value)>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
static LAST_REQUEST: std::sync::LazyLock<Mutex<Option<Instant>>> =
    std::sync::LazyLock::new(|| Mutex::new(None));

fn endpoint(query: &str) -> Option<&'static str> {
    match query {
        "GetApp" => Some("ExtensionApp"),
        "GetAppPrice" => Some("ExtensionAppPrice"),
        _ => None,
    }
}

fn valid_digits(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.chars().all(|ch| ch.is_ascii_digit())
}

fn valid_currency(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 12
        && value
            .chars()
            .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '-')
}

fn throttle() {
    let delay = {
        let mut last = match LAST_REQUEST.lock() {
            Ok(last) => last,
            Err(_) => return,
        };
        let now = Instant::now();
        let delay = last
            .map(|then| MIN_INTERVAL.saturating_sub(now.duration_since(then)))
            .unwrap_or(Duration::ZERO);
        *last = Some(now + delay);
        delay
    };
    if !delay.is_zero() {
        std::thread::sleep(delay);
    }
}

/// Fetch one browser-extension API request. Unknown or malformed requests are
/// answered in the same shape as a failed extension message, never panicked.
pub fn fetch(query: &str, appid: &str, currency: &str) -> Value {
    let Some(endpoint) = endpoint(query) else {
        return json!({ "success": false, "error": "unknown SteamDB query" });
    };
    if !valid_digits(appid, 10) {
        return json!({ "success": false, "error": "bad app id" });
    }
    if query == "GetAppPrice" && !valid_currency(currency) {
        return json!({ "success": false, "error": "bad currency" });
    }
    let key = format!("{query}:{appid}:{currency}");
    if let Ok(cache) = CACHE.lock() {
        if let Some((seen, value)) = cache.get(&key) {
            if seen.elapsed() < CACHE_FOR {
                return value.clone();
            }
        }
    }
    let mut url = format!(
        "{EXTENSION_API}/{endpoint}/?appid={}",
        crate::http::quote(appid)
    );
    if query == "GetAppPrice" {
        url.push_str("&currency=");
        url.push_str(&crate::http::quote(currency));
    }
    throttle();
    let result = crate::http::get_with_headers(
        &url,
        &[
            ("Accept", "application/json"),
            ("X-Requested-With", "SteamDB"),
            (
                "Origin",
                "chrome-extension://kdbmhfkmnlmbkgbabkdealhhbfhlmmon",
            ),
            (
                "User-Agent",
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/142.0.0.0 Safari/537.36",
            ),
            ("Sec-Fetch-Site", "cross-site"),
            ("Sec-Fetch-Mode", "cors"),
            ("Sec-Fetch-Dest", "empty"),
        ],
    )
    .and_then(|body| {
        serde_json::from_slice::<Value>(&body).map_err(|error| crate::http::HttpError {
            message: format!("SteamDB returned non-JSON payload: {error}"),
            status: None,
        })
    });
    let value = match result {
        Ok(value) if value.is_object() => value,
        Ok(_) => json!({ "success": false, "error": "SteamDB returned a malformed response" }),
        Err(error) => json!({ "success": false, "error": error.to_string() }),
    };
    if value.get("success").and_then(Value::as_bool) == Some(true) {
        if let Ok(mut cache) = CACHE.lock() {
            cache.insert(key, (Instant::now(), value.clone()));
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_input_before_the_network() {
        assert_eq!(fetch("wat", "730", "")["success"], false);
        assert_eq!(fetch("GetApp", "abc", "")["success"], false);
        assert_eq!(fetch("GetAppPrice", "730", "usd")["success"], false);
    }

    #[test]
    fn endpoint_allowlist_is_exact() {
        assert_eq!(endpoint("GetApp"), Some("ExtensionApp"));
        assert_eq!(endpoint("GetAppPrice"), Some("ExtensionAppPrice"));
        assert_eq!(endpoint("ExtensionApp"), None);
    }

    #[test]
    #[ignore = "network: hits SteamDB's extension API"]
    fn extension_api_accepts_the_browser_extension_contract() {
        let app = fetch("GetApp", "730", "");
        assert_eq!(app["success"], true, "{app}");
        assert!(app["data"]["cp"].is_number(), "{app}");

        let price = fetch("GetAppPrice", "1158310", "USD");
        assert_eq!(price["success"], true, "{price}");
        assert!(price["data"]["p"].is_string(), "{price}");
    }
}
