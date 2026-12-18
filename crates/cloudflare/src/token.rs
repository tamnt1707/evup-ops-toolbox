//! API token stored in the macOS Keychain; never written to a file.
use ops_core::tr;
use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};

const SERVICE: &str = "app.opstoolbox.cloudflare";
const ACCOUNT: &str = "api-token";
const NOT_FOUND: i32 = -25300;

pub trait TokenStore: Send + Sync {
    fn load(&self) -> Result<Option<String>, String>;
    fn save(&self, token: &str) -> Result<(), String>;
    fn delete(&self) -> Result<(), String>;
}

pub struct Keychain;

impl TokenStore for Keychain {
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

/// Cloudflare tokens contain only letters, digits, '_' and '-'.
pub fn valid_token(token: &str) -> bool {
    (20..=200).contains(&token.len()) && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}
