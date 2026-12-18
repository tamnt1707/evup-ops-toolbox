//! Cloudflare page: token in the Keychain + API reads. Every function blocks; call from a background thread.
use ops_core::tr;
use ops_cloudflare::{valid_token, Account, Client, Keychain, Kind, Row, Section, Stats, TokenStore, API_BASE};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overview {
    pub accounts: Vec<Account>,
    pub account_id: String,
    pub sections: Vec<Section>,
    pub stats: Stats,
}

#[derive(Clone)]
pub struct Cloud {
    store: Arc<dyn TokenStore>,
    base: String,
}

impl Default for Cloud {
    fn default() -> Self {
        Cloud { store: Arc::new(Keychain), base: API_BASE.into() }
    }
}

impl Cloud {
    pub fn with_parts(store: Arc<dyn TokenStore>, base: &str) -> Cloud {
        Cloud { store, base: base.into() }
    }

    fn client(&self) -> Result<Option<Client>, String> {
        Ok(self.store.load()?.map(|t| Client::with_base(&self.base, &t)))
    }

    /// Verify the token first; store it only if Cloudflare accepts it and it can see at least one account.
    pub fn save_token(&self, token: &str) -> Result<(), String> {
        let token = token.trim();
        if !valid_token(token) {
            return Err(tr!("That does not look like a token (paste the whole API token)", "Token không đúng dạng (hãy dán nguyên chuỗi API token)"));
        }
        if Client::with_base(&self.base, token).accounts()?.is_empty() {
            return Err(tr!("The token sees no account. Add Account → Account Settings → Read", "Token không thấy account nào. Thêm quyền Account → Account Settings → Read"));
        }
        self.store.save(token)
    }

    pub fn forget_token(&self) -> Result<(), String> {
        self.store.delete()
    }

    /// `None` = no token yet. An empty or unknown `account` falls back to the first one.
    pub fn overview(&self, account: &str) -> Result<Option<Overview>, String> {
        let Some(client) = self.client()? else { return Ok(None) };
        let accounts = client.accounts()?;
        let id = accounts
            .iter()
            .find(|a| a.id == account)
            .or_else(|| accounts.first())
            .map(|a| a.id.clone())
            .ok_or_else(|| tr!("The token sees no account", "Token không thấy account nào"))?;
        let sections: Vec<Section> = std::thread::scope(|s| {
            let jobs: Vec<_> = Kind::ALL.iter().map(|&k| (k, s.spawn({ let (c, id) = (&client, &id); move || c.section(id, k) }))).collect();
            jobs.into_iter()
                .map(|(kind, j)| j.join().unwrap_or(Section { kind, rows: Err(tr!("internal error", "lỗi nội bộ")) }))
                .collect()
        });
        let zones: Vec<String> = sections
            .iter()
            .filter(|s: &&Section| s.kind == Kind::Zones)
            .flat_map(|s| s.rows.iter().flatten().map(|r| r.id.clone()))
            .collect();
        let stats = client.stats(&id, &zones);
        Ok(Some(Overview { accounts, account_id: id, sections, stats }))
    }

    pub fn dns(&self, zone: &str) -> Result<Vec<Row>, String> {
        self.client()?.ok_or_else(|| tr!("No token yet", "Chưa có token"))?.dns_records(zone)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Mem(Mutex<Option<String>>);
    impl TokenStore for Mem {
        fn load(&self) -> Result<Option<String>, String> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn save(&self, t: &str) -> Result<(), String> {
            *self.0.lock().unwrap() = Some(t.into());
            Ok(())
        }
        fn delete(&self) -> Result<(), String> {
            *self.0.lock().unwrap() = None;
            Ok(())
        }
    }

    #[test]
    fn without_token_nothing_is_called_and_bad_tokens_are_not_saved() {
        let mem = Arc::new(Mem::default());
        // Nothing listens on port 1: a network call would surface as an error instead of None.
        let c = Cloud::with_parts(mem.clone(), "http://127.0.0.1:1");
        assert_eq!(c.overview("").unwrap(), None);
        assert!(c.dns("z").unwrap_err().contains("No token"));
        assert!(c.save_token("short").unwrap_err().contains("look like"));
        assert!(c.save_token(&"a".repeat(40)).unwrap_err().contains("could not reach"));
        assert_eq!(mem.load().unwrap(), None, "token chưa được xác nhận thì không lưu");
    }
}
