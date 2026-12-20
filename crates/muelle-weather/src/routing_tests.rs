use super::*;
use serde_json::json;

fn met_body(now: i64) -> Vec<u8> {
    let start = now.div_euclid(3600) * 3600;
    let samples: Vec<_> = (0..121).map(|i| json!({
        "time": chrono::DateTime::from_timestamp(start+i*3600,0).map(|d| d.to_rfc3339()),
        "data": {
            "instant":{"details":{"air_temperature": 10.0 + (i%10) as f32, "wind_speed":2.5}},
            "next_1_hours":{"summary":{"symbol_code":if i%24<12 {"partlycloudy_day"} else {"clearsky_night"}}}
        }
    })).collect();
    json!({"properties":{"meta":{"units":{"air_temperature":"celsius","wind_speed":"m/s"}},"timeseries":samples}}).to_string().into_bytes()
}
fn primary() -> Result<Forecast, Error> {
    crate::decode(include_bytes!("../tests/forecast.json"))
}
fn coordinates() -> Result<Coordinates, Error> {
    Coordinates::new(-13.64, -72.88)
}

#[test]
fn healthy_primary_never_calls_backup() -> Result<(), Error> {
    let mut router = Router::new(None);
    let mut calls = Vec::new();
    router.fetch_with(
        coordinates()?,
        Some("America/Lima"),
        1_800_000_000,
        Instant::now(),
        |_| {},
        |provider, _| {
            calls.push(provider);
            primary().map(Reply::Primary)
        },
    )?;
    assert_eq!(calls, [Provider::OpenMeteo]);
    Ok(())
}

#[test]
fn outage_fails_over_once_then_reuses_cache_and_recovers_primary() -> Result<(), Error> {
    let now = 1_800_000_000;
    let clock = Instant::now();
    let mut router = Router::new(None);
    let mut calls = Vec::new();
    let forecast = router.fetch_with(
        coordinates()?,
        Some("America/Lima"),
        now,
        clock,
        |_| {},
        |provider, _| {
            calls.push(provider);
            match provider {
                Provider::OpenMeteo => Err(Error::Http(503)),
                Provider::Met => Ok(Reply::Met {
                    status: 200,
                    body: Some(met_body(now)),
                    last_modified: Some("Wed, 21 Oct 2015 07:28:00 GMT".into()),
                    not_before: now + 10800,
                }),
            }
        },
    )?;
    assert_eq!(calls, [Provider::OpenMeteo, Provider::Met]);
    assert_eq!(forecast.timezone, "America/Lima");
    assert_eq!(forecast.current.wind_kmh, Some(9.0));
    assert!(
        forecast
            .hours
            .iter()
            .all(|h| h.precipitation_percent.is_none() && h.feels_like_c.is_none())
    );
    assert!(
        forecast
            .days
            .iter()
            .all(|d| d.sunrise.is_none() && d.sunset.is_none())
    );
    router.fetch_with(
        coordinates()?,
        None,
        now + 60,
        clock + Duration::from_secs(60),
        |_| {},
        |_, _| Err(Error::Payload("cache must not make requests")),
    )?;
    let mut recovery = Vec::new();
    router.fetch_with(
        coordinates()?,
        None,
        now + 1800,
        clock + Duration::from_secs(1800),
        |_| {},
        |p, _| {
            recovery.push(p);
            primary().map(Reply::Primary)
        },
    )?;
    assert_eq!(recovery, [Provider::OpenMeteo]);
    Ok(())
}

#[test]
fn primary_rate_limit_survives_location_changes_without_rate_limiting_backup() -> Result<(), Error>
{
    let now = 1_800_000_000;
    let clock = Instant::now();
    let mut router = Router::new(None);
    let mut primary_calls = 0;
    for coords in [
        coordinates()?,
        Coordinates::new(38.72, -9.14)?,
        coordinates()?,
    ] {
        router.fetch_with(
            coords,
            Some("UTC"),
            now,
            clock,
            |_| {},
            |provider, _| match provider {
                Provider::OpenMeteo => {
                    primary_calls += 1;
                    Err(Error::RateLimited {
                        retry_after: Duration::from_secs(3600),
                    })
                }
                Provider::Met => Ok(Reply::Met {
                    status: 200,
                    body: Some(met_body(now)),
                    last_modified: None,
                    not_before: now + 10800,
                }),
            },
        )?;
    }
    assert_eq!(primary_calls, 1);
    assert_eq!(router.entries.len(), 2);
    Ok(())
}

#[test]
fn missing_manual_zone_never_uses_the_pcs_timezone_or_calls_backup() -> Result<(), Error> {
    let mut router = Router::new(None);
    let mut calls = Vec::new();
    let result = router.fetch_with(
        coordinates()?,
        None,
        1_800_000_000,
        Instant::now(),
        |_| {},
        |p, _| {
            calls.push(p);
            Err(Error::Http(503))
        },
    );
    assert!(matches!(result, Err(Error::Payload(_))));
    assert_eq!(calls, [Provider::OpenMeteo]);
    Ok(())
}

#[test]
fn both_failed_circuits_do_not_repeat_requests_or_spawn_a_retry_loop() -> Result<(), Error> {
    let mut router = Router::new(None);
    let clock = Instant::now();
    let mut calls = 0;
    for _ in 0..20 {
        let _ = router.fetch_with(
            coordinates()?,
            Some("America/Lima"),
            1_800_000_000,
            clock,
            |_| {},
            |_, _| {
                calls += 1;
                Err(Error::Http(503))
            },
        );
    }
    assert_eq!(calls, 2);
    Ok(())
}

#[test]
fn incompatible_backup_payload_still_respects_the_providers_expiry() -> Result<(), Error> {
    let mut router = Router::new(None);
    let now = 1_800_000_000;
    let clock = Instant::now();
    let mut backup_calls = 0;
    for elapsed in [0, 600, 1800] {
        let _ = router.fetch_with(
            coordinates()?,
            Some("America/Lima"),
            now + elapsed,
            clock + Duration::from_secs(elapsed as u64),
            |_| {},
            |p, _| match p {
                Provider::OpenMeteo => Err(Error::Http(503)),
                Provider::Met => {
                    backup_calls += 1;
                    Ok(Reply::Met {
                        status: 200,
                        body: Some(b"{}".to_vec()),
                        last_modified: None,
                        not_before: now + 10800,
                    })
                }
            },
        );
    }
    assert_eq!(backup_calls, 1);
    Ok(())
}

#[test]
fn conditional_not_modified_reuses_the_exact_response_without_zeroing_data() -> Result<(), Error> {
    let now = 1_800_000_000;
    let clock = Instant::now();
    let mut router = Router::new(None);
    router.fetch_with(
        coordinates()?,
        Some("America/Lima"),
        now,
        clock,
        |_| {},
        |p, _| match p {
            Provider::OpenMeteo => Err(Error::Http(503)),
            Provider::Met => Ok(Reply::Met {
                status: 200,
                body: Some(met_body(now)),
                last_modified: Some("Wed, 21 Oct 2015 07:28:00 GMT".into()),
                not_before: now + 300,
            }),
        },
    )?;
    router.fetch_with(
        coordinates()?,
        None,
        now + 360,
        clock + Duration::from_secs(360),
        |_| {},
        |p, modified| match p {
            Provider::OpenMeteo => Err(Error::Http(503)),
            Provider::Met => {
                assert_eq!(modified, Some("Wed, 21 Oct 2015 07:28:00 GMT"));
                Ok(Reply::Met {
                    status: 304,
                    body: None,
                    last_modified: None,
                    not_before: now + 10800,
                })
            }
        },
    )?;
    Ok(())
}

#[test]
fn met_decoder_bounds_units_symbols_times_and_real_sampling() -> Result<(), Error> {
    let now = 1_800_000_000;
    let body = met_body(now);
    let result = met::decode(&body, "America/Lima", now)?;
    assert_eq!(result.utc_offset_seconds, -18000);
    assert!(!result.days.is_empty());
    assert!(result.hours.windows(2).all(|w| w[1].time > w[0].time));
    assert!(met::decode(&body, "invalid", now).is_err());
    assert!(met::decode(&vec![0; met::MAX_BODY + 1], "UTC", now).is_err());
    let mut raw: serde_json::Value = serde_json::from_slice(&body)?;
    raw["properties"]["meta"]["units"]["wind_speed"] = json!("kmh");
    assert!(met::decode(&serde_json::to_vec(&raw)?, "UTC", now).is_err());
    Ok(())
}

#[test]
fn persistent_cache_survives_restart_and_respects_expiry_and_conditionals()
-> Result<(), Box<dyn std::error::Error>> {
    struct Folder(PathBuf);
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let folder = Folder(std::env::temp_dir().join(format!(
        "muelle-weather-cache-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    )));
    let path = folder.0.join("providers.json");
    let now = 1_800_000_000;
    let clock = Instant::now();
    let mut router = Router::new(Some(path.clone()));
    router.fetch_with(
        coordinates()?,
        Some("America/Lima"),
        now,
        clock,
        |_| {},
        |p, _| match p {
            Provider::OpenMeteo => Err(Error::Http(503)),
            Provider::Met => Ok(Reply::Met {
                status: 200,
                body: Some(met_body(now)),
                last_modified: Some("Wed, 21 Oct 2015 07:28:00 GMT".into()),
                not_before: now + 10800,
            }),
        },
    )?;
    drop(router);
    let mut router = Router::new(Some(path.clone()));
    let mut calls = Vec::new();
    router.fetch_with(
        coordinates()?,
        None,
        now + 1800,
        clock,
        |_| {},
        |p, _| {
            calls.push(p);
            Err(Error::Http(503))
        },
    )?;
    assert_eq!(
        calls,
        [Provider::OpenMeteo],
        "restart must retain the MET waiting period"
    );
    std::fs::write(&path, b"corrupt")?;
    assert!(Router::new(Some(path)).entries.is_empty());
    Ok(())
}

#[test]
fn met_calendar_uses_city_dst_and_retains_sparse_samples() -> Result<(), Error> {
    let now = chrono::DateTime::parse_from_rfc3339("2026-03-07T18:00:00Z")
        .map_err(|_| Error::Payload("test time"))?
        .timestamp();
    let body = met_body(now);
    let forecast = met::decode(&body, "America/New_York", now)?;
    assert_eq!(forecast.days[1].time - forecast.days[0].time, 23 * 3600);
    assert_eq!(
        forecast.calendar_day(forecast.days[1].time) - forecast.calendar_day(forecast.days[0].time),
        1
    );
    let mut raw: serde_json::Value = serde_json::from_slice(&body)?;
    if let Some(samples) = raw["properties"]["timeseries"].as_array_mut() {
        samples.retain(|s| {
            s["time"].as_str().is_some_and(|t| {
                chrono::DateTime::parse_from_rfc3339(t).is_ok_and(|d| d.timestamp() % 21600 == 0)
            })
        });
    }
    let sparse = met::decode(&serde_json::to_vec(&raw)?, "UTC", now)?;
    assert!(
        sparse
            .hours
            .windows(2)
            .all(|h| h[1].time - h[0].time == 21600)
    );
    Ok(())
}

#[test]
#[ignore = "One explicit MET request for the public documentation's Oslo coordinates; no files, location access or app changes"]
fn live_met_contract_matches_the_bounded_adapter() -> Result<(), Error> {
    let now = unix_now();
    let reply = fetch_met(&Client::new()?, Coordinates::new(60.0, 11.0)?, None, now)?;
    let Reply::Met {
        body: Some(body),
        not_before,
        ..
    } = reply
    else {
        return Err(Error::Payload("expected MET body"));
    };
    let forecast = met::decode(&body, "Europe/Oslo", now)?;
    assert!(not_before >= now + 10800);
    assert!(!forecast.hours.is_empty());
    assert!(forecast.days.len() >= 3);
    println!(
        "MET contract valid: {} bytes, {} samples, {} days",
        body.len(),
        forecast.hours.len(),
        forecast.days.len()
    );
    Ok(())
}
