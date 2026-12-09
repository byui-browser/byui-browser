//! Public Fetch API types and service boundary.

pub(crate) mod body;
pub(crate) mod cancellation;
pub(crate) mod client_hints;
#[cfg(test)]
mod client_hints_coverage_tests;
pub(crate) mod config;
pub(crate) mod diagnostics;
pub(crate) mod diagnostics_redaction;
pub(crate) mod error;
pub mod fetch_metadata;
pub(crate) mod headers;
pub mod html_encoding;
pub(crate) mod media_type;
pub mod providers;
pub(crate) mod request;
pub(crate) mod response;
pub(crate) mod services;

pub use headers::{HeaderGuard, Headers};
