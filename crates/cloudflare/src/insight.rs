//! What is slow or failing: a database's heaviest queries and a Worker's outcomes and CPU time.
use crate::client::{check_id, checked, text};
use crate::stats::{count, window};
use crate::{Cf, Client};
use serde_json::Value;

const TOP: usize = 10;

#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub sql: String,
    pub calls: u64,
    pub rows_read: u64,
    pub rows_written: u64,
    /// Average duration of one call.
    pub ms: f64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Health {
    /// (invocation status, requests), including `success`.
    pub outcomes: Vec<(String, u64)>,
    /// CPU time per request in microseconds, (median, 99th percentile). `None` without traffic.
    pub cpu_us: Option<(u64, u64)>,
}

fn query(v: &Value, sql: &Value, calls: &str, read: (&Value, &str), written: (&Value, &str), ms: &Value) -> Query {
    Query {
        sql: sql.as_str().unwrap_or("").to_string(),
        calls: count(v, calls),
        rows_read: count(read.0, read.1),
        rows_written: count(written.0, written.1),
        ms: ms.as_f64().unwrap_or(0.0),
    }
}

fn cpu(rows: &[Value], at: &str, p50: &str, p99: &str) -> Option<(u64, u64)> {
    let row = rows.first()?;
    let row = if at.is_empty() { row } else { &row[at] };
    Some((count(row, p50), count(row, p99))).filter(|c| c.1 > 0)
}

impl Client {
    /// The queries of one database that read the most rows.
    pub fn d1_queries(&self, account: &str, id: &str) -> Result<Vec<Query>, String> {
        let id = checked(id)?;
        let node = format!(
            "d1QueriesAdaptiveGroups(limit: {TOP}, filter: {{date_geq: $from, date_leq: $to, databaseId: \"{id}\"}}, orderBy: [sum_rowsRead_DESC]) \
             {{ count sum {{ rowsRead rowsWritten }} avg {{ queryDurationMs }} dimensions {{ query }} }}"
        );
        let rows = self.account_rows(account, &node, &window())?;
        Ok(rows.iter().map(|r| query(r, &r["dimensions"]["query"], "count", (&r["sum"], "rowsRead"), (&r["sum"], "rowsWritten"), &r["avg"]["queryDurationMs"])).collect())
    }

    pub fn worker_health(&self, account: &str, script: &str) -> Result<Health, String> {
        let script = checked(script)?;
        let dates = window();
        let run = |fields: &str| {
            let node = format!("workersInvocationsAdaptive(limit: 100, filter: {{date_geq: $from, date_leq: $to, scriptName: \"{script}\"}}) {{ {fields} }}");
            self.account_rows(account, &node, &dates)
        };
        let outcomes = run("sum { requests } dimensions { status }")?;
        let times = run("quantiles { cpuTimeP50 cpuTimeP99 }")?;
        Ok(Health {
            outcomes: outcomes.iter().map(|r| (text(&r["dimensions"], "status"), count(&r["sum"], "requests"))).collect(),
            cpu_us: cpu(&times, "quantiles", "cpuTimeP50", "cpuTimeP99"),
        })
    }
}

impl Cf {
    fn last_days(&self, account: &str, sql: &str) -> Result<Vec<Value>, String> {
        check_id(account)?;
        let dates = window();
        let from = format!("{}T00:00:00Z", dates.first().map_or("", String::as_str));
        let to = format!("{}T23:59:59Z", dates.last().map_or("", String::as_str));
        self.query(account, None, sql, &from, &to)
    }

    pub fn d1_queries(&self, account: &str, id: &str) -> Result<Vec<Query>, String> {
        let id = checked(id)?;
        let rows = self.last_days(
            account,
            &format!(
                "SELECT query, count() AS calls, sum(rowsRead) AS rows_read, sum(rowsWritten) AS rows_written, avg(queryDurationMs) AS ms \
                 FROM events.d1Queries WHERE databaseId = '{id}' GROUP BY query ORDER BY rows_read DESC LIMIT {TOP}"
            ),
        )?;
        Ok(rows.iter().map(|r| query(r, &r["query"], "calls", (r, "rows_read"), (r, "rows_written"), &r["ms"])).collect())
    }

    pub fn worker_health(&self, account: &str, script: &str) -> Result<Health, String> {
        let script = checked(script)?;
        let from = format!("FROM events.workersInvocations WHERE scriptName = '{script}'");
        let outcomes = self.last_days(account, &format!("SELECT status, count() AS n {from} GROUP BY status ORDER BY n DESC LIMIT 100"))?;
        // Quantiles are not weighted by the API, unlike count and sum.
        let times = self.last_days(
            account,
            &format!("SELECT quantileExactWeighted(0.5)(cpuTimeUs, sampleInterval) AS p50, quantileExactWeighted(0.99)(cpuTimeUs, sampleInterval) AS p99 {from}"),
        )?;
        Ok(Health { outcomes: outcomes.iter().map(|r| (text(r, "status"), count(r, "n"))).collect(), cpu_us: cpu(&times, "", "p50", "p99") })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Shell;
    use std::os::unix::fs::PermissionsExt;

    fn cf(script: &str) -> (tempfile::TempDir, Cf) {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("cf");
        std::fs::write(&bin, format!("#!/bin/sh\n{script}")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let shell = Shell { path: format!("{}:/usr/bin:/bin", d.path().display()), cwd: d.path().into() };
        let found = shell.find("cf").unwrap();
        (d, Cf { shell, bin: found })
    }

    #[test]
    fn reads_top_queries_and_worker_health_and_refuses_bad_names() {
        let (_d, cf) = cf(r#"
case "$*" in
  *d1Queries*) echo '{"data":[{"query":"SELECT 1","calls":4,"rows_read":200,"rows_written":0,"ms":0.5}]}';;
  *quantileExactWeighted*) echo '{"data":[{"p50":2000,"p99":11000}]}';;
  *"GROUP BY status"*) echo '{"data":[{"status":"success","n":9},{"status":"exceededResources","n":1}]}';;
esac"#);
        let q = cf.d1_queries("a1", "db-1").unwrap();
        assert_eq!(q, [Query { sql: "SELECT 1".into(), calls: 4, rows_read: 200, rows_written: 0, ms: 0.5 }]);
        let h = cf.worker_health("a1", "api").unwrap();
        assert_eq!(h.cpu_us, Some((2000, 11000)));
        assert_eq!(h.outcomes[1], ("exceededResources".to_string(), 1));
        for bad in ["x' OR '1", "a\"}", ""] {
            assert!(cf.d1_queries("a1", bad).is_err() && cf.worker_health("a1", bad).is_err(), "{bad:?}");
            let api = Client::with_base("http://127.0.0.1:1", "t");
            assert!(api.d1_queries("a1", bad).unwrap_err().contains("ID") && api.worker_health("a1", bad).unwrap_err().contains("ID"), "{bad:?}");
        }
    }
}
