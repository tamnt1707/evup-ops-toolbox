//! Theme choice: the UI applies it, this restores and saves it.
use crate::{AppTheme, AppWindow};
use ops_app::theme;
use slint::ComponentHandle;

pub fn wire(ui: &AppWindow) {
    let path = theme::default_path();
    let global = ui.global::<AppTheme>();
    global.set_mode(theme::load(&path));
    global.invoke_apply();
    global.on_choose(move |mode| {
        if let Err(e) = theme::save(&path, mode) {
            eprintln!("could not save the theme: {e}");
        }
    });
}
