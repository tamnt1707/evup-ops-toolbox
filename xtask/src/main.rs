//! `cargo xtask bundle` — release build packaged into "Ops Toolbox.app" (unsigned).
use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// Create `<out>/Ops Toolbox.app/Contents/{Info.plist,MacOS/ops-toolbox}`.
fn bundle(release_bin: &Path, plist: &Path, icon: &Path, out: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let app = out.join("Ops Toolbox.app");
    let _ = std::fs::remove_dir_all(&app);
    let macos = app.join("Contents/MacOS");
    std::fs::create_dir_all(&macos)?;
    std::fs::copy(plist, app.join("Contents/Info.plist"))?;
    let res = app.join("Contents/Resources");
    std::fs::create_dir_all(&res)?;
    std::fs::copy(icon, res.join("AppIcon.icns"))?;
    let dst = macos.join("ops-toolbox");
    std::fs::copy(release_bin, &dst)?;
    std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755))?;
    Ok(app)
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("bundle") => {
            let root = workspace_root();
            let st = Command::new("cargo")
                .args(["build", "--release", "-p", "ops-gui"])
                .current_dir(&root)
                .status()
                .expect("cargo");
            assert!(st.success(), "build release thất bại");
            let app = bundle(
                &root.join("target/release/ops-gui"),
                &root.join("assets/Info.plist"),
                &root.join("assets/AppIcon.icns"),
                &root.join("target/bundle"),
            )
            .expect("bundle");
            println!("{}", app.display());
        }
        _ => eprintln!("dùng: cargo xtask bundle"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_layout_is_correct() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin");
        std::fs::write(&bin, "x").unwrap();
        let plist = workspace_root().join("assets/Info.plist");
        let icon = workspace_root().join("assets/AppIcon.icns");
        let app = bundle(&bin, &plist, &icon, &d.path().join("out")).unwrap();
        assert!(app.join("Contents/Resources/AppIcon.icns").is_file());
        let exe = app.join("Contents/MacOS/ops-toolbox");
        assert!(exe.is_file());
        assert_ne!(std::fs::metadata(&exe).unwrap().permissions().mode() & 0o111, 0);
        let p = std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap();
        assert!(p.contains("<key>CFBundleIconFile</key><string>AppIcon</string>"));
        assert!(p.contains("<key>CFBundleExecutable</key><string>ops-toolbox</string>"));
    }
}
