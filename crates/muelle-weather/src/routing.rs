//! Ordered failover, not parallel racing or key rotation. A provider's circuit
//! survives city/toggle changes; only one opted-in worker owns this router.
use crate::{Client, Coordinates, Error, Forecast, met};
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Provider {
    OpenMeteo,
    Met,
}
impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::OpenMeteo => "open_meteo",
            Self::Met => "met_norway",
        }
    }
}

/// Safe diagnostics: never include response bodies, locations, URLs or keys.
pub struct Diagnostic {
    pub provider: &'static str,
    pub code: &'static str,
    pub status: Option<u16>,
}
impl Diagnostic {
    fn error(provider: Provider, error: &Error) -> Self {
        Self {
            provider: provider.name(),
            code: error.diagnostic_code(),
            status: match error {
                Error::Http(status) => Some(*status),
                Error::RateLimited { .. } => Some(429),
                _ => None,
            },
        }
    }
}

#[derive(Default)]
struct Circuit {
    until: Option<Instant>,
    failures: u8,
}
impl Circuit {
    fn ready(&self, now: Instant) -> bool {
        self.until.is_none_or(|until| until <= now)
    }
    fn failure(&mut self, now: Instant, error: &Error) {
        self.failures = self.failures.saturating_add(1);
        let backoff =
            Duration::from_secs((300_u64 << self.failures.min(5).saturating_sub(1)).min(3600));
        let delay = match error {
            Error::RateLimited { retry_after } => backoff.max(*retry_after),
            Error::Http(401 | 403) => Duration::from_secs(24 * 3600),
            _ => backoff,
        };
        self.until = Some(now + delay);
    }
}

#[derive(Serialize, Deserialize)]
struct Entry {
    latitude: f64,
    longitude: f64,
    timezone: String,
    met: Option<MetCache>,
}
#[derive(Serialize, Deserialize)]
struct MetCache {
    body: String,
    last_modified: Option<String>,
    not_before: i64,
}
impl Entry {
    fn matches(&self, coordinates: Coordinates) -> bool {
        self.latitude == coordinates.latitude() && self.longitude == coordinates.longitude()
    }
}
enum Reply {
    Primary(Forecast),
    Met {
        status: u16,
        body: Option<Vec<u8>>,
        last_modified: Option<String>,
        not_before: i64,
    },
}

const MAX_CACHE: u64 = 2 * 1024 * 1024;
const MAX_ENTRIES: usize = 4;

/// Bounded routing state/cache. Construction and fetch belong on
/// the existing weather worker; idle/off users start no worker or extra timer.
pub struct Router {
    primary: Circuit,
    backup: Circuit,
    entries: Vec<Entry>,
    cache_path: Option<PathBuf>,
}
impl Router {
    pub fn new(cache_path: Option<PathBuf>) -> Self {
        let entries = cache_path
            .as_ref()
            .and_then(|path| {
                let file = std::fs::File::open(path).ok()?;
                let mut bytes = Vec::new();
                file.take(MAX_CACHE + 1).read_to_end(&mut bytes).ok()?;
                if bytes.len() as u64 > MAX_CACHE {
                    return None;
                }
                let entries: Vec<Entry> = serde_json::from_slice(&bytes).ok()?;
                (entries.len() <= MAX_ENTRIES
                    && entries.iter().all(|e| {
                        Coordinates::new(e.latitude, e.longitude).is_ok()
                            && e.timezone.len() <= 100
                            && e.timezone.parse::<chrono_tz::Tz>().is_ok()
                            && e.met.as_ref().is_none_or(|m| {
                                m.body.len() <= met::MAX_BODY
                                    && m.last_modified.as_ref().is_none_or(|h| {
                                        h.len() <= 128
                                            && chrono::DateTime::parse_from_rfc2822(h).is_ok()
                                    })
                            })
                    }))
                .then_some(entries)
            })
            .unwrap_or_default();
        Self {
            primary: Circuit::default(),
            backup: Circuit::default(),
            entries,
            cache_path,
        }
    }

    pub fn fetch(
        &mut self,
        coordinates: Coordinates,
        timezone: Option<&str>,
        report: impl FnMut(Diagnostic),
    ) -> Result<Forecast, Error> {
        // Reuse one transport for this attempt's providers, then drop it on
        // the worker. Keeping a blocking client between refreshes would retain
        // its runtime thread even after the user disables weather.
        let mut client = None;
        let now = unix_now();
        let result = self.fetch_with(
            coordinates,
            timezone,
            now,
            Instant::now(),
            report,
            |provider, modified| {
                if client.is_none() {
                    client = Some(Client::new()?);
                }
                let client = client
                    .as_ref()
                    .ok_or(Error::Payload("weather transport unavailable"))?;
                match provider {
                    Provider::OpenMeteo => client.fetch(coordinates).map(Reply::Primary),
                    Provider::Met => fetch_met(client, coordinates, modified, now),
                }
            },
        );
        result.map_err(|_| {
            let now = Instant::now();
            // An individual provider's 429 must not freeze a different healthy
            // provider. The router, not Refresh, owns each circuit separately.
            let retry_after = [&self.primary, &self.backup]
                .into_iter()
                .filter_map(|c| c.until)
                .map(|due| due.saturating_duration_since(now))
                .min()
                .unwrap_or(Duration::from_secs(300));
            Error::Unavailable { retry_after }
        })
    }

    fn save(&self) {
        let Some(path) = &self.cache_path else { return };
        // The same serialized worker owns writes. Disk failures never discard
        // valid forecasts; the in-memory cache remains authoritative.
        let result = (|| -> Option<()> {
            let bytes = serde_json::to_vec(&self.entries).ok()?;
            if bytes.len() as u64 > MAX_CACHE {
                return None;
            }
            std::fs::create_dir_all(path.parent()?).ok()?;
            let temporary = path.with_extension("pending");
            std::fs::write(&temporary, bytes).ok()?;
            std::fs::rename(temporary, path).ok()?;
            Some(())
        })();
        let _ = result;
    }

    fn remember(&mut self, coordinates: Coordinates, timezone: &str) -> usize {
        if let Some(index) = self.entries.iter().position(|e| e.matches(coordinates)) {
            if self.entries[index].timezone != timezone {
                self.entries[index].timezone = timezone.into();
                self.save();
            }
            return index;
        }
        if self.entries.len() == MAX_ENTRIES {
            self.entries.remove(0);
        }
        self.entries.push(Entry {
            latitude: coordinates.latitude(),
            longitude: coordinates.longitude(),
            timezone: timezone.into(),
            met: None,
        });
        self.save();
        self.entries.len() - 1
    }

    fn fetch_with(
        &mut self,
        coordinates: Coordinates,
        timezone: Option<&str>,
        unix: i64,
        now: Instant,
        mut report: impl FnMut(Diagnostic),
        mut fetch: impl FnMut(Provider, Option<&str>) -> Result<Reply, Error>,
    ) -> Result<Forecast, Error> {
        let mut primary_error = None;
        if self.primary.ready(now) {
            match fetch(Provider::OpenMeteo, None) {
                Ok(Reply::Primary(forecast)) => {
                    self.primary = Circuit::default();
                    self.remember(coordinates, &forecast.timezone);
                    report(Diagnostic {
                        provider: Provider::OpenMeteo.name(),
                        code: "ready",
                        status: Some(200),
                    });
                    return Ok(forecast);
                }
                Err(error) => {
                    report(Diagnostic::error(Provider::OpenMeteo, &error));
                    self.primary.failure(now, &error);
                    // Invalid input/authentication is not a transient outage.
                    if matches!(
                        error,
                        Error::Coordinates | Error::Http(400 | 401 | 403 | 404)
                    ) {
                        return Err(error);
                    }
                    primary_error = Some(error);
                }
                _ => return Err(Error::Payload("unexpected primary reply")),
            }
        }
        let zone = timezone
            .filter(|zone| zone.parse::<chrono_tz::Tz>().is_ok())
            .map(str::to_owned)
            .or_else(|| {
                self.entries
                    .iter()
                    .find(|e| e.matches(coordinates))
                    .map(|e| e.timezone.clone())
            })
            .ok_or(Error::Payload(
                "fallback timezone unavailable; select the city again",
            ))?;
        let index = self.remember(coordinates, &zone);
        if let Some(cache) = &self.entries[index].met
            && unix < cache.not_before
        {
            let forecast = met::decode(cache.body.as_bytes(), &zone, unix)?;
            report(Diagnostic {
                provider: Provider::Met.name(),
                code: "cache",
                status: None,
            });
            return Ok(forecast);
        }
        if !self.backup.ready(now) {
            return Err(primary_error.unwrap_or(Error::Payload("weather providers cooling down")));
        }
        let modified = self.entries[index]
            .met
            .as_ref()
            .and_then(|m| m.last_modified.as_deref());
        let result = fetch(Provider::Met, modified);
        let response_status = match &result {
            Ok(Reply::Met { status, .. }) => *status,
            _ => 0,
        };
        let response_not_before = match &result {
            Ok(Reply::Met { not_before, .. }) => Some(*not_before),
            _ => None,
        };
        let outcome = (|| match result? {
            Reply::Met {
                body,
                last_modified,
                not_before,
                ..
            } => {
                let body = match body {
                    Some(body) => String::from_utf8(body)
                        .map_err(|_| Error::Payload("MET response is not UTF-8"))?,
                    None => self.entries[index]
                        .met
                        .as_ref()
                        .map(|m| m.body.clone())
                        .ok_or(Error::Payload("MET 304 without cached response"))?,
                };
                let forecast = met::decode(body.as_bytes(), &zone, unix)?;
                let last_modified = last_modified.or_else(|| {
                    self.entries[index]
                        .met
                        .as_ref()
                        .and_then(|m| m.last_modified.clone())
                });
                self.entries[index].met = Some(MetCache {
                    body,
                    last_modified,
                    not_before,
                });
                self.backup = Circuit::default();
                self.save();
                Ok(forecast)
            }
            _ => Err(Error::Payload("unexpected backup reply")),
        })();
        match &outcome {
            Ok(_) => report(Diagnostic {
                provider: Provider::Met.name(),
                code: if response_status == 203 {
                    "deprecated"
                } else if response_status == 304 {
                    "not_modified"
                } else {
                    "ready"
                },
                status: Some(response_status),
            }),
            Err(error) => {
                self.backup.failure(now, error);
                // A successful HTTP response with an incompatible payload
                // still carries a cache contract; don't hammer it every 5 min.
                if let Some(until) = response_not_before {
                    let delay =
                        Duration::from_secs(until.saturating_sub(unix).clamp(0, 7 * 86400) as u64);
                    self.backup.until = Some(self.backup.until.unwrap_or(now).max(now + delay));
                }
                report(Diagnostic::error(Provider::Met, error));
            }
        }
        outcome
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn fetch_met(
    client: &Client,
    coordinates: Coordinates,
    modified: Option<&str>,
    now: i64,
) -> Result<Reply, Error> {
    let mut url = reqwest::Url::parse("https://api.met.no/weatherapi/locationforecast/2.0/compact")
        .map_err(|_| Error::Payload("invalid fixed MET URL"))?;
    url.query_pairs_mut().extend_pairs([
        ("lat", coordinates.latitude().to_string()),
        ("lon", coordinates.longitude().to_string()),
    ]);
    let mut request = client.0.get(url);
    if let Some(modified) = modified {
        request = request.header(reqwest::header::IF_MODIFIED_SINCE, modified);
    }
    let response = request
        .send()
        .map_err(|e| Error::Network(e.without_url()))?;
    let status = response.status().as_u16();
    if status == 429 {
        return Err(Error::RateLimited {
            retry_after: crate::client::retry_delay(
                response
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|h| h.to_str().ok()),
                now,
            ),
        });
    }
    if status != 200 && status != 203 && status != 304 {
        return Err(Error::Http(status));
    }
    let last_modified = response
        .headers()
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|h| h.to_str().ok())
        .filter(|h| h.len() <= 128 && chrono::DateTime::parse_from_rfc2822(h).is_ok())
        .map(str::to_owned);
    let expires = response
        .headers()
        .get(reqwest::header::EXPIRES)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| chrono::DateTime::parse_from_rfc2822(h).ok())
        .map_or(now, |d| d.timestamp());
    // Three hours globally is conservative for both MET regions. Positive
    // jitter spreads clients; it never shortens Expires or the minimum interval.
    let jitter = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::from(d.subsec_nanos() % 300));
    let not_before = expires.max(now + 3 * 3600) + jitter;
    if status == 304 {
        return Ok(Reply::Met {
            status,
            body: None,
            last_modified,
            not_before,
        });
    }
    if response
        .content_length()
        .is_some_and(|n| n > met::MAX_BODY as u64)
    {
        return Err(Error::TooLarge);
    }
    let mut bytes = Vec::with_capacity(32 * 1024);
    response
        .take(met::MAX_BODY as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > met::MAX_BODY {
        return Err(Error::TooLarge);
    }
    Ok(Reply::Met {
        status,
        body: Some(bytes),
        last_modified,
        not_before,
    })
}

#[cfg(test)]
#[path = "routing_tests.rs"]
mod tests;
