//! Logic ứng dụng, không phụ thuộc UI: state, file env, controller.
pub mod cloud;
pub mod controller;
pub mod discover;
pub mod envfile;
pub mod state;

pub use controller::Controller;
pub use state::{AppState, Paths};
