//! Z.ai coding plan quota.

use chrono::DateTime;
use reqwest::blocking::Client;
use serde_json::Value;
use std::{
    env,
    path::{Path, PathBuf},
};

use super::{
    ProviderUsage, Window, home, opencode::read_opencode_auth, percent, ready, sign_in, unavailable,
};

pub(super) fn fetch_zai(client: &Client) -> ProviderUsage {
    let api_key = env::var("ZAI_API_KEY")
        .ok()
        .or_else(|| env::var("ZHIPU_API_KEY").ok());
    let data_home = env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let home = home();
    zai_token(api_key.as_deref(), data_home.as_deref(), home.as_deref())
        .as_deref()
        .map_or_else(sign_in, |token| fetch_zai_quota(client, token))
}

pub(super) fn fetch_zai_quota(client: &Client, token: &str) -> ProviderUsage {
    for endpoint in [
        "https://api.z.ai/api/monitor/usage/quota/limit",
        "https://open.bigmodel.cn/api/monitor/usage/quota/limit",
    ] {
        let Ok(response) = client
            .get(endpoint)
            .header("Authorization", token)
            .header("Accept", "application/json")
            .send()
        else {
            continue;
        };
        let status = response.status().as_u16();
        if status == 401 || status == 403 {
            return sign_in();
        }
        let Ok(body) = response.error_for_status().and_then(|resp| resp.text()) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&body) else {
            continue;
        };
        let windows = parse_zai(&value);
        if !windows.is_empty() {
            return ready(windows);
        }
    }
    unavailable()
}

pub(super) fn zai_auth_paths(data_home: Option<&Path>, home: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(path) = data_home.filter(|p| !p.as_os_str().is_empty()) {
        if path.is_absolute() {
            paths.push(path.join("opencode/auth.json"));
        }
    } else if let Some(home) = home {
        paths.push(home.join(".local/share/opencode/auth.json"));
    }
    if let Some(local_app_data) = env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        let p = local_app_data.join("opencode/auth.json");
        if !paths.contains(&p) {
            paths.push(p);
        }
    }
    if let Some(app_data) = env::var_os("APPDATA").map(PathBuf::from) {
        let p = app_data.join("opencode/auth.json");
        if !paths.contains(&p) {
            paths.push(p);
        }
    }
    paths
}

pub(super) fn zai_usable_key(key: &str) -> Option<&str> {
    let key = key.trim();
    (!key.is_empty()
        && key != "opencode-oauth-dummy-key"
        && !key
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control()))
    .then_some(key)
}

pub(super) fn zai_entry<'a>(auth: &'a Value, id: &str) -> Option<&'a str> {
    let entry = auth.get(id)?;
    if entry
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t != "api")
    {
        return None;
    }
    entry.get("key")?.as_str().and_then(zai_usable_key)
}

pub(super) fn zai_key<'a>(api_key: Option<&'a str>, auth: Option<&'a Value>) -> Option<&'a str> {
    api_key.and_then(zai_usable_key).or_else(|| {
        let auth = auth?;
        zai_entry(auth, "zai-coding-plan").or_else(|| zai_entry(auth, "zai"))
    })
}

pub(super) fn zai_token(
    api_key: Option<&str>,
    data_home: Option<&Path>,
    home: Option<&Path>,
) -> Option<String> {
    if let Some(key) = zai_key(api_key, None) {
        return Some(key.to_owned());
    }
    for path in zai_auth_paths(data_home, home) {
        if let Some(auth) = read_opencode_auth(&path)
            && let Some(key) = zai_key(None, Some(&auth))
        {
            return Some(key.to_owned());
        }
    }
    None
}

pub(super) fn parse_zai(value: &Value) -> Vec<Window> {
    if value.get("success").and_then(Value::as_bool) != Some(true) {
        return Vec::new();
    }
    let code = value.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code != 200 {
        return Vec::new();
    }
    let Some(limits) = value.pointer("/data/limits").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut windows = Vec::new();
    for entry in limits {
        let limit_type = entry.get("type").and_then(Value::as_str).unwrap_or("");
        if limit_type != "TOKENS_LIMIT" {
            continue;
        }
        let unit = entry.get("unit").and_then(Value::as_i64);
        let number = entry.get("number").and_then(Value::as_i64);
        let minutes = match (unit, number) {
            (Some(3), Some(5)) => 300,
            (Some(6), Some(1)) => 10_080,
            _ => continue,
        };
        let used_percent = entry.get("percentage").and_then(percent).or_else(|| {
            let current = entry
                .get("currentValue")
                .and_then(Value::as_f64)
                .or_else(|| entry.get("usage").and_then(Value::as_f64))?;
            let remaining = entry.get("remaining").and_then(Value::as_f64)?;
            let total = current + remaining;
            (total > 0.0).then(|| (current * 100.0 / total).clamp(0.0, 100.0).round() as u8)
        });
        let Some(used_percent) = used_percent else {
            continue;
        };
        let resets_at = entry
            .get("nextResetTime")
            .and_then(Value::as_i64)
            .and_then(DateTime::from_timestamp_millis);
        windows.push(Window {
            label: None,
            minutes,
            used_percent,
            resets_at,
        });
    }
    windows.sort_unstable_by_key(|window| window.minutes);
    windows
}
