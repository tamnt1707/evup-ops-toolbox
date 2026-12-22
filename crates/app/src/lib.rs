//! UI-independent application logic: state, env file, controller.
pub mod cloud;
pub mod dashboard;
pub mod controller;
pub mod discover;
pub mod lang;
pub mod records;
pub mod envfile;
pub mod state;
pub mod theme;

pub use controller::Controller;
pub use state::{AppState, Paths};
