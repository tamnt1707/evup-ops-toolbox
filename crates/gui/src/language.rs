//! Language switch: Slint bundled translations for `@tr`, `ops_core::i18n` for strings built in Rust.
use crate::{push_state, AppLang, AppWindow, CloudForm};
use ops_app::{lang, Controller};
use slint::ComponentHandle;

fn apply(code: &str) {
    ops_core::i18n::set_lang(code);
    // "en" selects the source strings.
    let _ = slint::select_bundled_translation(code);
}

/// Must run after the window exists (the bundled translations are registered by then).
pub fn wire(ui: &AppWindow, ctl: &Controller, hint: String) {
    let path = lang::default_path();
    let code = lang::load(&path);
    apply(code);
    ui.global::<AppLang>().set_code(code.into());

    let (c, w) = (ctl.clone(), ui.as_weak());
    ui.global::<AppLang>().on_choose(move |code| {
        let Some(ui) = w.upgrade() else { return };
        apply(&code);
        ui.global::<AppLang>().set_code(code.clone());
        if let Err(e) = lang::save(&path, &code) {
            eprintln!("could not save the language: {e}");
        }
        // Rows and placeholders built in Rust have to be rebuilt.
        push_state(&ui, &c.snapshot(), &hint);
        let cloud = ui.global::<CloudForm>();
        if cloud.get_connected() {
            cloud.invoke_reload();
        }
    });
}
