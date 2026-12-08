//! Native Rust ZCode proxy engine (replaces the embedded Bun sidecar).

pub mod config;
pub mod highspeed;
pub mod identity;
pub mod oauth;
pub mod plan_auto;
pub mod quota;
pub mod routing;
pub mod server;
pub mod signing;
pub mod transform;

pub use server::ZCodeEngine;
