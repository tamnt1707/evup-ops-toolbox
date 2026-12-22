//! The edge certificates of a domain and how long they still have.
use crate::client::{check_id, text};
use crate::{Cf, Client};
use ops_core::tr;
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Certificate {
    /// universal, advanced, custom, ...
    pub kind: String,
    pub status: String,
    pub hosts: Vec<String>,
    /// "2026-03-01"
    pub expires: String,
    pub days_left: i64,
}

/// Days from 1970-01-01 to "YYYY-MM-DD…" (days-from-civil algorithm).
fn day_number(date: &str) -> Option<i64> {
    let part = |from: usize, to: usize| date.get(from..to)?.parse::<i64>().ok();
    let (y, m, d) = (part(0, 4)?, part(5, 7)?, part(8, 10)?);
    let y = y - i64::from(m <= 2);
    let era = y / 400;
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    Some(era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468)
}

/// One pack; it holds one certificate per key type and ends when the first of them does.
fn pack(v: &Value, today: i64) -> Option<Certificate> {
    let expires = v["certificates"].as_array()?.iter().filter_map(|c| c["expires_on"].as_str()).min()?;
    let hosts = v["hosts"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    Some(Certificate {
        kind: text(v, "type"),
        status: text(v, "status"),
        hosts,
        expires: expires.chars().take(10).collect(),
        days_left: day_number(expires)? - today,
    })
}

/// Soonest to expire first.
fn packs(list: &Value) -> Vec<Certificate> {
    let today = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| (d.as_secs() / 86_400) as i64).unwrap_or(0);
    let mut out: Vec<Certificate> = list.as_array().into_iter().flatten().filter_map(|v| pack(v, today)).collect();
    out.sort_by_key(|c| c.days_left);
    out
}

impl Client {
    pub fn certificates(&self, zone: &str) -> Result<Vec<Certificate>, String> {
        check_id(zone)?;
        let v = self.get(&format!("/zones/{zone}/ssl/certificate_packs?status=all&per_page=50")).map_err(|(status, m)| match status {
            401 | 403 => tr!("The token lacks the permission Zone → SSL and Certificates → Read", "Token thiếu quyền Zone → SSL and Certificates → Read"),
            _ => m,
        })?;
        Ok(packs(&v["result"]))
    }
}

impl Cf {
    pub fn certificates(&self, account: &str, zone: &str) -> Result<Vec<Certificate>, String> {
        check_id(zone)?;
        Ok(packs(&self.json(account, &["ssl", "certificate-packs", "list", "--zone", zone])?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_pack_ends_with_its_first_certificate() {
        assert_eq!((day_number("1970-01-01"), day_number("2024-02-29T12:00:00Z")), (Some(0), Some(19_782)));
        let v = json!({"type": "universal", "status": "active", "hosts": ["a.dev", "*.a.dev"],
            "certificates": [{"expires_on": "2026-03-05T00:00:00Z"}, {"expires_on": "2026-03-01T00:00:00Z"}]});
        let today = day_number("2026-02-19").unwrap();
        let c = pack(&v, today).unwrap();
        assert_eq!((c.expires.as_str(), c.days_left, c.hosts.len()), ("2026-03-01", 10, 2));
        assert_eq!(pack(&json!({"certificates": []}), today), None);
    }
}
