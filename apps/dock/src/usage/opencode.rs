//! OpenCode Go quota from its saved, non-OAuth credentials.

use chrono::{DateTime, Utc};
use reqwest::blocking::Client;
use serde_json::Value;
use std::{
    env, fs,
    io::Read,
    path::{Path, PathBuf},
};

use super::{ProviderUsage, Window, home, percent, ready, sign_in, unavailable};

pub(super) fn fetch_opencode(client: &Client) -> ProviderUsage {
    let api_key = env::var("OPENCODE_API_KEY").ok();
    let data_home = env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let home = home();
    opencode_token(api_key.as_deref(), data_home.as_deref(), home.as_deref())
        .as_deref()
        .map_or_else(sign_in, |token| fetch_opencode_go(client, token))
}

pub(super) fn fetch_opencode_go(client: &Client, token: &str) -> ProviderUsage {
    let Ok(response) = client
        .get("https://opencode.ai/zen/go/v1/usage")
        .bearer_auth(token)
        .header("Accept", "application/json")
        .send()
    else {
        return unavailable();
    };
    if response.status().as_u16() == 401 {
        return sign_in();
    }
    let Ok(body) = response
        .error_for_status()
        .and_then(|response| response.text())
    else {
        return unavailable();
    };
    let Ok(value) = serde_json::from_str::<Value>(&body) else {
        return unavailable();
    };
    let windows = parse_opencode(&value);
    if windows.is_empty() {
        unavailable()
    } else {
        ready(windows)
    }
}

pub(super) fn opencode_auth_path(data_home: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    // OpenCode follows XDG on native Windows too. An explicit data directory
    // is authoritative: never silently reuse a different account from HOME.
    let data = match data_home.filter(|path| !path.as_os_str().is_empty()) {
        Some(path) => {
            if !path.is_absolute() {
                return None;
            }
            path.to_path_buf()
        }
        None => home?.join(".local/share"),
    };
    Some(data.join("opencode/auth.json"))
}

pub(super) fn opencode_key<'a>(
    api_key: Option<&'a str>,
    auth: Option<&'a Value>,
) -> Option<&'a str> {
    api_key.and_then(opencode_usable_key).or_else(|| {
        // Zen keys do not establish a Go subscription. Never probe a saved
        // Zen-only connection or forward another provider's credentials.
        opencode_entry(auth?, "opencode-go")
    })
}

pub(super) fn opencode_usable_key(key: &str) -> Option<&str> {
    let key = key.trim();
    (!key.is_empty()
        && key != "opencode-oauth-dummy-key"
        && !key
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control()))
    .then_some(key)
}

pub(super) fn opencode_entry<'a>(auth: &'a Value, id: &str) -> Option<&'a str> {
    let entry = auth.get(id)?;
    (entry.get("type")?.as_str()? == "api")
        .then(|| entry.get("key")?.as_str().and_then(opencode_usable_key))?
}

pub(super) fn read_opencode_auth(path: &Path) -> Option<Value> {
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(256 * 1024).read_to_end(&mut bytes).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(super) fn opencode_token(
    api_key: Option<&str>,
    data_home: Option<&Path>,
    home: Option<&Path>,
) -> Option<String> {
    if let Some(key) = opencode_key(api_key, None) {
        return Some(key.to_owned());
    }
    let path = opencode_auth_path(data_home, home)?;
    let auth = read_opencode_auth(&path)?;
    opencode_key(None, Some(&auth)).map(str::to_owned)
}

pub(super) fn parse_opencode(value: &Value) -> Vec<Window> {
    let Some(usage) = value.get("usage") else {
        return Vec::new();
    };
    [
        ("rolling", 300),
        ("weekly", 10_080),
        ("monthly", 30 * 24 * 60),
    ]
    .into_iter()
    .filter_map(|(name, minutes)| {
        let lane = usage.get(name)?;
        let used_percent = lane.get("percent").and_then(percent).or_else(|| {
            let used = lane.get("used")?.as_f64()?;
            let limit = lane.get("limit")?.as_f64()?;
            (limit > 0.0).then(|| (used * 100.0 / limit).clamp(0.0, 100.0).round() as u8)
        })?;
        let resets_at = lane
            .get("resetsAt")
            .or_else(|| lane.get("resets_at"))
            .and_then(Value::as_str)
            .and_then(|time| DateTime::parse_from_rfc3339(time).ok())
            .map(|time| time.with_timezone(&Utc))
            .or_else(|| {
                lane.get("resetInSec")
                    .or_else(|| lane.get("reset_in_sec"))
                    .and_then(Value::as_i64)
                    .filter(|seconds| *seconds >= 0)
                    .and_then(|seconds| Utc::now().timestamp().checked_add(seconds))
                    .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
            });
        Some(Window {
            label: None,
            minutes,
            used_percent,
            resets_at,
        })
    })
    .collect()
}
