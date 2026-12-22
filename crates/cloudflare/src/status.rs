//! Which response codes each domain sent, per day.
use crate::client::{check_id, text};
use crate::stats::{count, window};
use crate::{Cf, Client};
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusDay {
    pub zone: String,
    pub date: String,
    /// The first digit of the code: 2 for 2xx.
    pub class: u8,
    pub requests: u64,
}

const SQL: &str = "SELECT zoneTag, toDate(timestamp) AS day, intDiv(edgeResponseStatus, 100) AS class, count() AS n \
     FROM events.httpRequests WHERE requestSource = 'eyeball' GROUP BY zoneTag, day, class ORDER BY day LIMIT 10000";

fn day(zone: &str, date: String, class: u64, requests: u64) -> StatusDay {
    StatusDay { zone: zone.to_string(), date, class: u8::try_from(class).unwrap_or(0), requests }
}

impl Client {
    pub fn status_days(&self, zones: &[String]) -> Result<Vec<StatusDay>, String> {
        zones.iter().try_for_each(|z| check_id(z))?;
        let dates = window();
        let query = "query($zones: [string!], $from: Date!, $to: Date!) { viewer { zones(filter: {zoneTag_in: $zones}) { zoneTag rows: httpRequests1dGroups(limit: 100, filter: {date_geq: $from, date_leq: $to}) { sum { responseStatusMap { edgeResponseStatus requests } } dimensions { date } } } } }";
        let mut out = Vec::new();
        for chunk in zones.chunks(10) {
            let v = self.post_query("/graphql", &json!({ "query": query, "variables": { "zones": chunk, "from": dates.first(), "to": dates.last() } }))?;
            if let Some(m) = v["errors"][0]["message"].as_str() {
                return Err(m.to_string());
            }
            for zone in v["data"]["viewer"]["zones"].as_array().into_iter().flatten() {
                out.extend(days(&text(zone, "zoneTag"), zone["rows"].as_array().map_or(&[], Vec::as_slice)));
            }
        }
        Ok(out)
    }
}

/// Adds the codes of one zone's GraphQL rows up by class.
fn days(zone: &str, rows: &[Value]) -> Vec<StatusDay> {
    let mut totals = std::collections::BTreeMap::<(String, u64), u64>::new();
    for row in rows {
        let date = text(&row["dimensions"], "date");
        for code in row["sum"]["responseStatusMap"].as_array().into_iter().flatten() {
            *totals.entry((date.clone(), count(code, "edgeResponseStatus") / 100)).or_default() += count(code, "requests");
        }
    }
    totals.into_iter().map(|((date, class), n)| day(zone, date, class, n)).collect()
}

impl Cf {
    pub fn status_days(&self, account: &str) -> Result<Vec<StatusDay>, String> {
        check_id(account)?;
        let dates = window();
        let from = format!("{}T00:00:00Z", dates.first().map_or("", String::as_str));
        let to = format!("{}T23:59:59Z", dates.last().map_or("", String::as_str));
        let rows = self.query(account, None, SQL, &from, &to)?;
        Ok(rows.iter().map(|r| day(&text(r, "zoneTag"), text(r, "day"), count(r, "class"), count(r, "n"))).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_added_up_by_class() {
        let rows = [json!({"dimensions": {"date": "2026-12-20"}, "sum": {"responseStatusMap": [
            {"edgeResponseStatus": 200, "requests": 5}, {"edgeResponseStatus": 204, "requests": 2}, {"edgeResponseStatus": 502, "requests": 1}
        ]}})];
        let d = days("z1", &rows);
        assert_eq!(d.iter().map(|d| (d.class, d.requests)).collect::<Vec<_>>(), [(2, 7), (5, 1)]);
        assert!(!SQL.contains("sampleInterval"));
    }
}
