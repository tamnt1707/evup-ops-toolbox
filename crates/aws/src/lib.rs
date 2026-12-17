//! AWS: đọc profile, kiểm tra đăng nhập, đăng nhập lại.
mod discover;
mod login;
mod profile;
mod remove;

pub use discover::*;
pub use login::*;
pub use profile::*;
pub use remove::*;
