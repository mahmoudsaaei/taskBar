//! Weather foundation, not a background service. This crate starts no threads,
//! timers or requests by itself. Blocking HTTP belongs on an opted-in worker;
//! location permission belongs to the foreground Settings UI, not this client.

mod client;
mod met;
mod model;
mod policy;
mod routing;

pub use client::{Client, Error};
pub use model::{Condition, Coordinates, Current, Day, Forecast, Hour, decode};
pub use policy::{Cached, Demand, Refresh, Ticket};
pub use routing::{Diagnostic, Router};

pub const ATTRIBUTION: &str = "Weather data by Open-Meteo (CC BY 4.0)";
pub const ATTRIBUTION_URL: &str = "https://open-meteo.com/";
pub const MET_ATTRIBUTION: &str = "Based on data from MET Norway (CC BY 4.0)";
pub const MET_ATTRIBUTION_URL: &str = "https://docs.api.met.no/doc/License";

#[cfg(test)]
mod tests;
