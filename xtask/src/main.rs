//! `cargo xtask bundle` — build release và đóng gói "EvUp DevOps.app" (không ký).
use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// Tạo `<out>/EvUp DevOps.app/Contents/{Info.plist,MacOS/evup-devops}`.
fn bundle(release_bin: &Path, plist: &Path, out: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let app = out.join("EvUp DevOps.app");
    let _ = std::fs::remove_dir_all(&app);
    let macos = app.join("Contents/MacOS");
    std::fs::create_dir_all(&macos)?;
    std::fs::copy(plist, app.join("Contents/Info.plist"))?;
    let dst = macos.join("evup-devops");
    std::fs::copy(release_bin, &dst)?;
    std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755))?;
    Ok(app)
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("bundle") => {
            let root = workspace_root();
            let st = Command::new("cargo")
                .args(["build", "--release", "-p", "evup-gui"])
                .current_dir(&root)
                .status()
                .expect("cargo");
            assert!(st.success(), "build release thất bại");
            let app = bundle(
                &root.join("target/release/evup-gui"),
                &root.join("assets/Info.plist"),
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
        let app = bundle(&bin, &plist, &d.path().join("out")).unwrap();
        let exe = app.join("Contents/MacOS/evup-devops");
        assert!(exe.is_file());
        assert_ne!(std::fs::metadata(&exe).unwrap().permissions().mode() & 0o111, 0);
        let p = std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap();
        assert!(p.contains("<key>CFBundleExecutable</key><string>evup-devops</string>"));
    }
}
