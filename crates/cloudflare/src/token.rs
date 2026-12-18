//! Where the API token is kept: the Keychain on macOS; elsewhere a file only its owner can read.
use ops_core::tr;

pub trait TokenStore: Send + Sync {
    fn load(&self) -> Result<Option<String>, String>;
    fn save(&self, token: &str) -> Result<(), String>;
    fn delete(&self) -> Result<(), String>;
}

#[cfg(target_os = "macos")]
mod system {
    use super::TokenStore;
    use ops_core::tr;
    use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};

    const SERVICE: &str = "app.opstoolbox.cloudflare";
    const ACCOUNT: &str = "api-token";
    const NOT_FOUND: i32 = -25300;

    pub struct SystemStore;

    impl TokenStore for SystemStore {
        fn load(&self) -> Result<Option<String>, String> {
            match get_generic_password(SERVICE, ACCOUNT) {
                Ok(v) => Ok(Some(String::from_utf8_lossy(&v).into_owned())),
                Err(e) if e.code() == NOT_FOUND => Ok(None),
                Err(e) => Err(tr!("could not read the Keychain: {e}", "không đọc được Keychain: {e}")),
            }
        }
        fn save(&self, token: &str) -> Result<(), String> {
            set_generic_password(SERVICE, ACCOUNT, token.as_bytes()).map_err(|e| tr!("could not save to the Keychain: {e}", "không lưu được vào Keychain: {e}"))
        }
        fn delete(&self) -> Result<(), String> {
            match delete_generic_password(SERVICE, ACCOUNT) {
                Ok(()) => Ok(()),
                Err(e) if e.code() == NOT_FOUND => Ok(()),
                Err(e) => Err(tr!("could not remove from the Keychain: {e}", "không xoá được khỏi Keychain: {e}")),
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub use system::SystemStore;

#[cfg(not(target_os = "macos"))]
pub struct SystemStore;

#[cfg(not(target_os = "macos"))]
impl SystemStore {
    fn file() -> FileStore {
        let home = std::env::var("HOME").unwrap_or_default();
        FileStore(std::path::Path::new(&home).join(".config/ops-toolbox/cloudflare-token"))
    }
}

#[cfg(not(target_os = "macos"))]
impl TokenStore for SystemStore {
    fn load(&self) -> Result<Option<String>, String> {
        Self::file().load()
    }
    fn save(&self, token: &str) -> Result<(), String> {
        Self::file().save(token)
    }
    fn delete(&self) -> Result<(), String> {
        Self::file().delete()
    }
}

/// The token in a file with mode 0600.
pub struct FileStore(pub std::path::PathBuf);

impl TokenStore for FileStore {
    fn load(&self) -> Result<Option<String>, String> {
        match std::fs::read_to_string(&self.0) {
            Ok(t) => Ok(Some(t.trim().to_string()).filter(|t| !t.is_empty())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(tr!("could not read the token file: {e}", "không đọc được file token: {e}")),
        }
    }
    fn save(&self, token: &str) -> Result<(), String> {
        // atomic_write creates new files with mode 0600.
        ops_core::atomic_write(&self.0, token).map_err(|e| tr!("could not save the token file: {e}", "không lưu được file token: {e}"))
    }
    fn delete(&self) -> Result<(), String> {
        match std::fs::remove_file(&self.0) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(tr!("could not remove the token file: {e}", "không xoá được file token: {e}")),
            _ => Ok(()),
        }
    }
}

/// Cloudflare tokens contain only letters, digits, '_' and '-'.
pub fn valid_token(token: &str) -> bool {
    (20..=200).contains(&token.len()) && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

#[cfg(test)]
mod file_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn file_store_is_private_and_round_trips() {
        let d = tempfile::tempdir().unwrap();
        let s = FileStore(d.path().join("a/token"));
        assert_eq!(s.load().unwrap(), None);
        s.save("tok_123").unwrap();
        assert_eq!(s.load().unwrap().as_deref(), Some("tok_123"));
        assert_eq!(std::fs::metadata(&s.0).unwrap().permissions().mode() & 0o777, 0o600);
        s.delete().unwrap();
        s.delete().unwrap();
        assert_eq!(s.load().unwrap(), None);
    }
}
