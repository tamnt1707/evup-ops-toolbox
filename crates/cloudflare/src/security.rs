//! Requests Cloudflare's security rules acted on: blocked, challenged or logged.
use crate::client::{check_id, text};
use crate::logs::redact;
use crate::stats::count;
use crate::{Cf, Client};
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityEvent {
    pub zone: String,
    /// The chart label it falls on.
    pub date: String,
    /// block, managed_challenge, log, ...
    pub action: String,
    pub path: String,
    pub requests: u64,
}

const SQL: &str = "SELECT zoneTag, toDate(timestamp) AS day, securityAction AS action, clientRequestPath AS path, count() AS n \
     FROM events.httpRequests WHERE requestSource = 'eyeball' AND securityAction != '' AND securityAction != 'unknown' \
     GROUP BY zoneTag, day, action, path ORDER BY n DESC LIMIT 10000";

fn event(zone: &str, date: String, action: String, path: &str, requests: u64) -> SecurityEvent {
    SecurityEvent { zone: zone.to_string(), date, action, path: redact(path), requests }
}

impl Client {
    pub fn security(&self, zones: &[String]) -> Result<Vec<SecurityEvent>, String> {
        zones.iter().try_for_each(|z| check_id(z))?;
        let (from, to) = self.span.range();
        let query = "query($zones: [string!], $from: Time!, $to: Time!) { viewer { zones(filter: {zoneTag_in: $zones}) { zoneTag rows: firewallEventsAdaptive(limit: 10000, filter: {datetime_geq: $from, datetime_leq: $to}, orderBy: [datetime_DESC]) { action clientRequestPath datetime } } } }";
        let mut out = Vec::new();
        for chunk in zones.chunks(10) {
            let v = self.post_query("/graphql", &json!({ "query": query, "variables": { "zones": chunk, "from": from, "to": to } }))?;
            if let Some(m) = v["errors"][0]["message"].as_str() {
                return Err(m.to_string());
            }
            for zone in v["data"]["viewer"]["zones"].as_array().into_iter().flatten() {
                let tag = text(zone, "zoneTag");
                out.extend(zone["rows"].as_array().into_iter().flatten().map(|r: &Value| {
                    event(&tag, self.span.bucket(&text(r, "datetime")), text(r, "action"), &text(r, "clientRequestPath"), 1)
                }));
            }
        }
        Ok(out)
    }
}

impl Cf {
    pub fn security(&self, account: &str) -> Result<Vec<SecurityEvent>, String> {
        check_id(account)?;
        let (from, to) = self.span.range();
        let rows = self.query(account, None, SQL, &from, &to)?;
        Ok(rows.iter().map(|r| event(&text(r, "zoneTag"), text(r, "day"), text(r, "action"), &text(r, "path"), count(r, "n"))).collect())
    }
}
