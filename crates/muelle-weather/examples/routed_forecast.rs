//! Explicit end-to-end diagnostic using public city coordinates supplied by the
//! caller. One primary request and at most one fallback; no files or OS location.
use muelle_weather::{Coordinates, Router};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let [latitude, longitude, zone] = arguments.as_slice() else {
        return Err("usage: cargo run -p muelle-weather --example routed_forecast -- <latitude> <longitude> <IANA-zone>".into());
    };
    let mut router = Router::new(None);
    let forecast = router.fetch(
        Coordinates::new(latitude.parse()?, longitude.parse()?)?,
        Some(zone),
        |d| {
            println!(
                "provider={} state={} http={:?}",
                d.provider, d.code, d.status
            );
        },
    )?;
    println!(
        "{:.1} °C · {:?} · {} hours · {} days · zone {}",
        forecast.current.temperature_c,
        forecast.current.condition,
        forecast.hours.len(),
        forecast.days.len(),
        forecast.timezone
    );
    Ok(())
}
