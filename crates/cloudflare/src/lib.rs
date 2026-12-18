//! Read-only Cloudflare: list resources over the REST API. It only reads: GET requests, plus GraphQL analytics queries (POST, never mutations).
mod client;
mod stats;
pub use stats::{Day, Stats, Workers, DAYS};
mod token;

pub use client::*;
pub use token::*;
