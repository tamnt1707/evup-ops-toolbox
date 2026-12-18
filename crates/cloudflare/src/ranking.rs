//! The last days' totals of every resource of one service, so a tab can compare them.
use crate::client::{check_id, text};
use crate::stats::{count, window};
use crate::{Cf, Client, Kind, Metric};
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ranking {
    pub metric: Metric,
    /// (resource id or name, total), largest first, without zeros.
    pub items: Vec<(String, u64)>,
}

/// How one service is grouped, and its figures as (metric, SQL aggregate, GraphQL `sum` field).
struct Source {
    table: &'static str,
    node: &'static str,
    key: &'static str,
    figures: &'static [(Metric, &'static str, &'static str)],
}

/// Read from the status of each group instead of a `sum` field: Durable Objects' `errors` also
/// counts clients that hung up, which `cf` does not.
const BY_STATUS: &str = "";

pub(crate) fn failed(status: &str) -> bool {
    !matches!(status, "success" | "clientDisconnected" | "responseStreamDisconnected")
}

const FAILED: &str = "countIf(status != 'success' AND status != 'clientDisconnected' AND status != 'responseStreamDisconnected')";

fn source(kind: Kind) -> Option<Source> {
    let s = |table, node, key, figures| Some(Source { table, node, key, figures });
    match kind {
        Kind::Workers => s(
            "events.workersInvocations",
            "workersInvocationsAdaptive",
            "scriptName",
            &[(Metric::CpuMs, "sum(cpuTimeUs)", "cpuTimeUs"), (Metric::Errors, FAILED, "errors")],
        ),
        Kind::Zones => s(
            "events.httpRequests",
            "httpRequests1dGroups",
            "zoneTag",
            &[(Metric::Requests, "count()", "requests"), (Metric::Bytes, "sum(edgeResponseBytes)", "bytes")],
        ),
        Kind::D1 => s(
            "events.d1Queries",
            "d1AnalyticsAdaptiveGroups",
            "databaseId",
            &[(Metric::RowsRead, "sum(rowsRead)", "rowsRead"), (Metric::RowsWritten, "sum(rowsWritten)", "rowsWritten")],
        ),
        Kind::R2 => s("events.r2CombinedOperations", "r2OperationsAdaptiveGroups", "bucketName", &[(Metric::Operations, "count()", "requests")]),
        Kind::Kv => s("events.kvRequests", "kvOperationsAdaptiveGroups", "namespaceId", &[(Metric::Operations, "count()", "requests")]),
        Kind::DurableObjects => s(
            "events.durableObjectsInvocations",
            "durableObjectsInvocationsAdaptiveGroups",
            "namespaceId",
            &[(Metric::Requests, "count()", "requests"), (Metric::Errors, FAILED, BY_STATUS)],
        ),
        Kind::Queues => s("events.queuesMessages", "queueMessageOperationsAdaptiveGroups", "queueId", &[(Metric::Operations, "sum(numBillableOperations)", "billableOperations")]),
        Kind::Pages | Kind::Tunnels => None,
    }
}

/// `rows` are (key, the values in the order of `figures`); several rows of one key are added up.
fn rank(figures: &[(Metric, &str, &str)], rows: Vec<(String, Vec<u64>)>) -> Vec<Ranking> {
    figures
        .iter()
        .enumerate()
        .map(|(i, (metric, ..))| {
            let mut totals = std::collections::BTreeMap::<&str, u64>::new();
            // An empty key is work on no particular resource, such as listing the buckets.
            for (key, values) in rows.iter().filter(|r| !r.0.is_empty()) {
                *totals.entry(key).or_default() += values[i];
            }
            let mut items: Vec<(String, u64)> = totals.into_iter().filter(|t| t.1 > 0).map(|(k, n)| (k.to_string(), n)).collect();
            items.sort_by(|a, b| b.1.cmp(&a.1));
            // CPU time is asked in microseconds.
            if *metric == Metric::CpuMs {
                items.iter_mut().for_each(|t| t.1 /= 1000);
            }
            Ranking { metric: *metric, items }
        })
        .collect()
}

impl Client {
    /// `zones` is only read for domains, which GraphQL can only ask for by id.
    pub fn rankings(&self, account: &str, kind: Kind, zones: &[String]) -> Result<Vec<Ranking>, String> {
        check_id(account)?;
        let Some(s) = source(kind) else { return Ok(Vec::new()) };
        let dates = window();
        let by_status = s.figures.iter().any(|f| f.2 == BY_STATUS);
        let fields = s.figures.iter().map(|f| f.2).collect::<Vec<_>>().join(" ");
        let status = if by_status { " status" } else { "" };
        let values = |r: &Value| {
            s.figures
                .iter()
                .map(|f| match f.2 {
                    BY_STATUS if failed(&text(&r["dimensions"], "status")) => count(&r["sum"], "requests"),
                    BY_STATUS => 0,
                    field => count(&r["sum"], field),
                })
                .collect::<Vec<_>>()
        };
        let mut rows = Vec::new();
        if kind == Kind::Zones {
            zones.iter().try_for_each(|z| check_id(z))?;
            let query = format!(
                "query($zones: [string!], $from: Date!, $to: Date!) {{ viewer {{ zones(filter: {{zoneTag_in: $zones}}) {{ zoneTag rows: {}(limit: 100, filter: {{date_geq: $from, date_leq: $to}}) {{ sum {{ {fields} }} }} }} }} }}",
                s.node
            );
            for chunk in zones.chunks(10) {
                let v = self.post_query("/graphql", &json!({ "query": query, "variables": { "zones": chunk, "from": dates.first(), "to": dates.last() } }))?;
                if let Some(m) = v["errors"][0]["message"].as_str() {
                    return Err(m.to_string());
                }
                for zone in v["data"]["viewer"]["zones"].as_array().into_iter().flatten() {
                    rows.extend(zone["rows"].as_array().into_iter().flatten().map(|r| (text(zone, "zoneTag"), values(r))));
                }
            }
        } else {
            let node = format!("{}(limit: 10000, filter: {{date_geq: $from, date_leq: $to}}) {{ sum {{ {fields} }} dimensions {{ {}{status} }} }}", s.node, s.key);
            rows = self.account_rows(account, &node, &dates)?.iter().map(|r| (text(&r["dimensions"], s.key), values(r))).collect();
        }
        Ok(rank(s.figures, rows))
    }
}

impl Cf {
    pub fn rankings(&self, account: &str, kind: Kind) -> Result<Vec<Ranking>, String> {
        check_id(account)?;
        let Some(s) = source(kind) else { return Ok(Vec::new()) };
        let dates = window();
        let from = format!("{}T00:00:00Z", dates.first().map_or("", String::as_str));
        let to = format!("{}T23:59:59Z", dates.last().map_or("", String::as_str));
        let columns: Vec<String> = s.figures.iter().enumerate().map(|(i, f)| format!("{} AS v{i}", f.1)).collect();
        let only = if kind == Kind::Zones { " WHERE requestSource = 'eyeball'" } else { "" };
        let sql = format!("SELECT {} AS k, {} FROM {}{only} GROUP BY k ORDER BY v0 DESC LIMIT 1000", s.key, columns.join(", "), s.table);
        let rows = self
            .query(account, None, &sql, &from, &to)?
            .iter()
            .map(|r| (text(r, "k"), (0..s.figures.len()).map(|i| count(r, &format!("v{i}"))).collect()))
            .collect();
        Ok(rank(s.figures, rows))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_each_figure_per_resource_largest_first_without_zeros() {
        let figures = source(Kind::Workers).unwrap().figures;
        let rows = vec![("a".to_string(), vec![2000, 0]), ("b".to_string(), vec![5000, 1]), ("a".to_string(), vec![4000, 0]), (String::new(), vec![9000, 9])];
        let r = rank(figures, rows);
        assert_eq!(r[0], Ranking { metric: Metric::CpuMs, items: vec![("a".into(), 6), ("b".into(), 5)] });
        assert_eq!(r[1], Ranking { metric: Metric::Errors, items: vec![("b".into(), 1)] });
        assert!(source(Kind::Pages).is_none() && source(Kind::Tunnels).is_none());
    }
}
