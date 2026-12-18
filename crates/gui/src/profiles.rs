//! Add / rename AWS profile dialogs: connects `ProfileForm` (Slint global) to the Controller.
use crate::{AppWindow, ProfileForm};
use ops_app::Controller;
use slint::ComponentHandle;

fn clear_add(g: &ProfileForm<'_>) {
    g.set_name("".into());
    g.set_start_url("".into());
    g.set_sso_region("".into());
    g.set_account_id("".into());
    g.set_role_name("".into());
    g.set_region("".into());
    g.set_key_id("".into());
    g.set_secret("".into()); // do not keep the secret in the UI
    g.set_error("".into());
}

pub fn wire(ui: &AppWindow, ctl: &Controller) {
    let g = ui.global::<ProfileForm>();
    {
        let w = ui.as_weak();
        g.on_new_profile(move || {
            if let Some(ui) = w.upgrade() {
                let g = ui.global::<ProfileForm>();
                clear_add(&g);
                g.set_type_index(0);
                g.set_add_open(true);
            }
        });
    }
    {
        let w = ui.as_weak();
        g.on_cancel_add(move || {
            if let Some(ui) = w.upgrade() {
                let g = ui.global::<ProfileForm>();
                clear_add(&g);
                g.set_add_open(false);
            }
        });
    }
    {
        let (c, w) = (ctl.clone(), ui.as_weak());
        g.on_save_add(move || {
            let Some(ui) = w.upgrade() else { return };
            let g = ui.global::<ProfileForm>();
            let (name, region) = (g.get_name().trim().to_string(), g.get_region().trim().to_string());
            let result = if g.get_type_index() == 1 {
                c.add_static_profile(&name, &g.get_key_id(), &g.get_secret(), &region)
            } else {
                let (url, sso_region, account, role) = (
                    g.get_start_url().trim().to_string(),
                    g.get_sso_region().trim().to_string(),
                    g.get_account_id().trim().to_string(),
                    g.get_role_name().trim().to_string(),
                );
                c.add_sso_profile(&ops_aws::SsoSpec {
                    name: &name,
                    start_url: &url,
                    sso_region: &sso_region,
                    account_id: &account,
                    role_name: &role,
                    region: &region,
                })
            };
            match result {
                Ok(()) => {
                    clear_add(&g);
                    g.set_add_open(false);
                }
                Err(e) => g.set_error(e.into()),
            }
        });
    }
    {
        let (c, w) = (ctl.clone(), ui.as_weak());
        g.on_request_rename(move |old| {
            if let Some(ui) = w.upgrade() {
                let g = ui.global::<ProfileForm>();
                g.set_rename_warning(c.rename_warning(&old).into());
                g.set_rename_new(old.clone());
                g.set_rename_error("".into());
                g.set_rename_old(old);
            }
        });
    }
    {
        let (c, w) = (ctl.clone(), ui.as_weak());
        g.on_confirm_rename(move || {
            let Some(ui) = w.upgrade() else { return };
            let g = ui.global::<ProfileForm>();
            let (old, new) = (g.get_rename_old().to_string(), g.get_rename_new().trim().to_string());
            if old == new {
                g.set_rename_old("".into());
                return;
            }
            match c.rename_profile(&old, &new) {
                Ok(()) => g.set_rename_old("".into()),
                Err(e) => g.set_rename_error(e.into()),
            }
        });
    }
}
