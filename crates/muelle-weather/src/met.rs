//! MET Locationforecast adapter. No interpolation, invented probabilities or
//! extra astronomy requests; longer-range six-hour samples retain their times.
use crate::{Condition, Current, Day, Error, Forecast, Hour};
use chrono::{DateTime, NaiveDate, Offset, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use serde::Deserialize;
use std::collections::BTreeMap;

pub(crate) const MAX_BODY: usize = 256 * 1024;

#[derive(Deserialize)]
struct Document {
    properties: Properties,
}
#[derive(Deserialize)]
struct Properties {
    meta: Meta,
    timeseries: Vec<Sample>,
}
#[derive(Deserialize)]
struct Meta {
    units: Units,
}
#[derive(Deserialize)]
struct Units {
    air_temperature: String,
    wind_speed: String,
}
#[derive(Deserialize)]
struct Sample {
    time: String,
    data: Data,
}
#[derive(Deserialize)]
struct Data {
    instant: Instant,
    next_1_hours: Option<Period>,
    next_6_hours: Option<Period>,
    next_12_hours: Option<Period>,
}
#[derive(Deserialize)]
struct Instant {
    details: Details,
}
#[derive(Deserialize)]
struct Details {
    air_temperature: Option<f32>,
    wind_speed: Option<f32>,
}
#[derive(Deserialize)]
struct Period {
    summary: Summary,
}
#[derive(Deserialize)]
struct Summary {
    symbol_code: String,
}

fn symbol(code: &str) -> (Condition, Option<bool>) {
    let (code, day) = code
        .rsplit_once('_')
        .map_or((code, None), |(code, suffix)| {
            (
                code,
                match suffix {
                    "day" => Some(true),
                    "night" => Some(false),
                    _ => None,
                },
            )
        });
    let condition = match code {
        "clearsky" | "fair" => Condition::Clear,
        "partlycloudy" => Condition::PartlyCloudy,
        "cloudy" => Condition::Overcast,
        "fog" => Condition::Fog,
        code if code.contains("thunder") => Condition::Thunderstorm,
        code if code.contains("snow") || code.contains("sleet") => Condition::Snow,
        code if code.contains("rainshowers") => Condition::Showers,
        "lightrain" => Condition::Drizzle,
        "rain" | "heavyrain" => Condition::Rain,
        _ => Condition::Unknown,
    };
    (condition, day)
}

pub(crate) fn decode(bytes: &[u8], timezone: &str, now: i64) -> Result<Forecast, Error> {
    if bytes.len() > MAX_BODY {
        return Err(Error::TooLarge);
    }
    let zone: Tz = timezone
        .parse()
        .map_err(|_| Error::Payload("fallback timezone unavailable"))?;
    let now_date = DateTime::from_timestamp(now, 0)
        .ok_or(Error::Payload("invalid clock"))?
        .with_timezone(&zone);
    let document: Document = serde_json::from_slice(bytes)?;
    if document.properties.meta.units.air_temperature != "celsius"
        || document.properties.meta.units.wind_speed != "m/s"
        || document.properties.timeseries.len() > 256
    {
        return Err(Error::Payload("invalid MET units or timeline"));
    }
    let mut all = Vec::with_capacity(128);
    let mut previous = 0;
    for sample in document.properties.timeseries {
        let timestamp = DateTime::parse_from_rfc3339(&sample.time)
            .map_err(|_| Error::Payload("invalid MET timestamp"))?
            .timestamp();
        if timestamp <= previous {
            return Err(Error::Payload("unordered MET timeline"));
        }
        previous = timestamp;
        let Some(temperature) = sample
            .data
            .instant
            .details
            .air_temperature
            .filter(|t| t.is_finite() && (-100.0..=70.0).contains(t))
        else {
            continue;
        };
        let period = sample
            .data
            .next_1_hours
            .as_ref()
            .or(sample.data.next_6_hours.as_ref())
            .or(sample.data.next_12_hours.as_ref());
        let (condition, is_day) = period.map_or((Condition::Unknown, None), |p| {
            symbol(&p.summary.symbol_code)
        });
        all.push(Hour {
            time: timestamp,
            temperature_c: temperature,
            feels_like_c: None,
            wind_kmh: sample
                .data
                .instant
                .details
                .wind_speed
                .filter(|v| v.is_finite() && (0.0..=138.0).contains(v))
                .map(|v| v * 3.6),
            condition,
            precipitation_percent: None,
            is_day,
        });
    }
    let current = all
        .iter()
        .rfind(|h| h.time <= now)
        .filter(|h| h.time >= now - 3 * 3600)
        .ok_or(Error::Payload("MET current forecast unavailable"))?;
    let current = Current {
        time: current.time,
        temperature_c: current.temperature_c,
        feels_like_c: None,
        wind_kmh: current.wind_kmh,
        condition: current.condition,
        is_day: current.is_day,
    };
    let mut grouped: BTreeMap<NaiveDate, Vec<&Hour>> = BTreeMap::new();
    for hour in &all {
        let date = Utc
            .timestamp_opt(hour.time, 0)
            .single()
            .ok_or(Error::Payload("invalid MET date"))?
            .with_timezone(&zone)
            .date_naive();
        if date >= now_date.date_naive() {
            grouped.entry(date).or_default().push(hour);
        }
    }
    let mut days = Vec::with_capacity(5);
    for (date, samples) in grouped {
        if days.len() == 5 {
            break;
        }
        let Some(midnight) = date
            .and_hms_opt(0, 0, 0)
            .and_then(|d| zone.from_local_datetime(&d).earliest())
        else {
            continue;
        };
        // A current-day range would cover only the remaining hours. Omit it
        // rather than present a partial range as the whole day's extrema.
        let first_hour = Utc
            .timestamp_opt(samples[0].time, 0)
            .single()
            .map(|d| d.with_timezone(&zone).hour());
        let last_hour = samples
            .last()
            .and_then(|h| Utc.timestamp_opt(h.time, 0).single())
            .map(|d| d.with_timezone(&zone).hour());
        if first_hour.is_none_or(|h| h > 3) || last_hour.is_none_or(|h| h < 18) {
            continue;
        }
        let representative = samples
            .iter()
            .min_by_key(|h| {
                Utc.timestamp_opt(h.time, 0)
                    .single()
                    .map_or(24, |d| d.with_timezone(&zone).hour().abs_diff(12))
            })
            .ok_or(Error::Payload("empty MET day"))?;
        days.push(Day {
            time: midnight.timestamp(),
            low_c: samples
                .iter()
                .map(|h| h.temperature_c)
                .fold(f32::INFINITY, f32::min),
            high_c: samples
                .iter()
                .map(|h| h.temperature_c)
                .fold(f32::NEG_INFINITY, f32::max),
            condition: representative.condition,
            wind_max_kmh: samples.iter().filter_map(|h| h.wind_kmh).reduce(f32::max),
            precipitation_percent: None,
            sunrise: None,
            sunset: None,
        });
    }
    let hours = all
        .into_iter()
        .filter(|h| h.time >= current.time && h.time <= now + 5 * 86400)
        .take(120)
        .collect();
    Ok(Forecast {
        timezone: zone.name().into(),
        utc_offset_seconds: now_date.offset().fix().local_minus_utc(),
        current,
        hours,
        days,
    })
}
