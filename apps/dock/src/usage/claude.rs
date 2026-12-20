//! Claude Code's quota, with Claude Desktop's local reading as fallback.

use chrono::{DateTime, Utc};
use reqwest::blocking::Client;
use serde_json::Value;
use std::{
    env,
    path::{Path, PathBuf},
    time::SystemTime,
};

use super::{
    Provider, ProviderUsage, Window, auth, desktop, home, percent, ready, sign_in, unavailable,
};

pub(super) fn fetch_claude(client: &Client, desktop_active: bool) -> ProviderUsage {
    let config = env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
    let home = home();
    let Some(path) = auth::claude_path(config.as_deref(), home.as_deref()) else {
        return unavailable();
    };
    let fetched = fetch_claude_at(client, &path, "https://api.anthropic.com/api/oauth/usage");
    desktop::fallback(fetched, desktop_active, config.as_deref(), || {
        let roaming = env::var_os("APPDATA").map(PathBuf::from);
        let local = env::var_os("LOCALAPPDATA").map(PathBuf::from);
        desktop::read(
            &path,
            home.as_deref(),
            roaming.as_deref(),
            local.as_deref(),
            SystemTime::now(),
        )
    })
}

pub(super) fn fetch_claude_at(client: &Client, path: &Path, endpoint: &str) -> ProviderUsage {
    let credentials = match auth::read_credentials(path, Provider::Claude) {
        Ok(value) => value,
        Err(state) => {
            return ProviderUsage {
                state,
                ..Default::default()
            };
        }
    };
    let Some(token) = credentials
        .pointer("/claudeAiOauth/accessToken")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
    else {
        return sign_in();
    };
    let Ok(response) = client
        .get(endpoint)
        .bearer_auth(token)
        .header("anthropic-beta", "oauth-2025-04-20")
        .send()
    else {
        return unavailable();
    };
    let value = match auth::response_json(response, Provider::Claude) {
        Ok(value) => value,
        Err(state) => {
            return ProviderUsage {
                state,
                ..Default::default()
            };
        }
    };
    let windows = parse_claude(&value);
    if windows.is_empty() {
        unavailable()
    } else {
        ready(windows)
    }
}

pub(super) fn parse_claude(value: &Value) -> Vec<Window> {
    [("five_hour", 300), ("seven_day", 10_080)]
        .into_iter()
        .filter_map(|(key, minutes)| {
            let entry = value.get(key)?;
            let used_percent = percent(entry.get("utilization")?)?;
            let resets_at = entry
                .get("resets_at")
                .and_then(Value::as_str)
                .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
                .map(|time| time.with_timezone(&Utc));
            Some(Window {
                label: None,
                minutes,
                used_percent,
                resets_at,
            })
        })
        .collect()
}
