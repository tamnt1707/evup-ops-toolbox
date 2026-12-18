//! AWS: read profiles, check login status, log in again.
mod discover;
mod edit;
mod login;
mod profile;
mod remove;

pub use discover::*;
pub use edit::*;
pub use login::*;
pub use profile::*;
pub use remove::*;
