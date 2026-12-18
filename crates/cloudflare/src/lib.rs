//! Read-only Cloudflare: list resources over the REST API. It only reads: GET requests, plus GraphQL analytics queries (POST, never mutations).
mod cli;
mod client;
mod stats;
pub use stats::{Day, Metric, Series, Stats, Usage, Workers, DAYS};
mod token;

pub use cli::*;
pub use client::*;
pub use token::*;
