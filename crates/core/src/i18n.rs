//! UI language for strings built in Rust. English is the default; Vietnamese is optional.
use std::sync::atomic::{AtomicBool, Ordering};

static VIETNAMESE: AtomicBool = AtomicBool::new(false);

/// `code` is "vi" or "en"; anything else means English.
pub fn set_lang(code: &str) {
    VIETNAMESE.store(code == "vi", Ordering::Relaxed);
}

pub fn is_vi() -> bool {
    VIETNAMESE.load(Ordering::Relaxed)
}

/// `tr!("English {x}", "Tiếng Việt {x}")`, with the same arguments as `format!`.
#[macro_export]
macro_rules! tr {
    ($en:literal, $vi:literal $(, $arg:expr)* $(,)?) => {
        if $crate::i18n::is_vi() { format!($vi $(, $arg)*) } else { format!($en $(, $arg)*) }
    };
}
