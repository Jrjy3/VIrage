// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared, platform-independent BenchFlight model used by the `.asi` core and
//! the companion runner: route files, `BenchFlight.ini`, frame statistics,
//! multi-run series aggregation and the versioned result schema.
//!
//! Nothing in this crate touches the game or Windows APIs, so all of it is
//! covered by offline unit tests.

// The run document is one large `json!` literal.
#![recursion_limit = "256"]

pub mod analysis;
pub mod background;
pub mod config;
pub mod framegen;
pub mod html;
pub mod math;
pub mod privacy;
pub mod report;
pub mod route;
pub mod series;
pub mod settings;
pub mod stats;
pub mod verify;

/// Mod version written into every result file.
pub const MOD_VERSION: &str = env!("CARGO_PKG_VERSION");
