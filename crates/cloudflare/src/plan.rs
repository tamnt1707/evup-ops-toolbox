//! The Workers plan of an account and how much of what it includes has been used. `cf` only.
//! Cloudflare's billing usage API refuses the `cf` login, so usage is summed from analytics
//! and the included amounts come from the published price list.
use crate::client::{check_id, text};
use crate::{cli::json_in, cli::last_line, cli::LIST_TIMEOUT, Cf};
use ops_core::tr;
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    Free,
    Paid,
    /// A Workers plan whose included amounts are not published, e.g. Enterprise.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    WorkerRequests,
    WorkerCpuMs,
    D1RowsRead,
    D1RowsWritten,
    DurableObjectRequests,
    KvReads,
    KvWrites,
    KvDeletes,
    KvLists,
}

impl Limit {
    /// Per billing period on the paid plan, per day on the free plan. https://developers.cloudflare.com/workers/platform/pricing/
    fn included(self, plan: Plan) -> Option<u64> {
        let (free, paid) = match self {
            Limit::WorkerRequests => (Some(100_000), 10_000_000),
            // Free has a CPU limit per request, not a total.
            Limit::WorkerCpuMs => (None, 30_000_000),
            Limit::D1RowsRead => (Some(5_000_000), 25_000_000_000),
            Limit::D1RowsWritten => (Some(100_000), 50_000_000),
            Limit::DurableObjectRequests => (Some(100_000), 1_000_000),
            Limit::KvReads => (Some(100_000), 10_000_000),
            Limit::KvWrites | Limit::KvDeletes | Limit::KvLists => (Some(1_000), 1_000_000),
        };
        match plan {
            Plan::Free => free,
            Plan::Paid => Some(paid),
            Plan::Other => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscription {
    pub name: String,
    pub price: String,
    pub currency: String,
    pub frequency: String,
    /// Dates of the current billing period.
    pub start: String,
    pub end: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quota {
    pub limit: Limit,
    pub used: u64,
    pub included: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanUsage {
    pub plan: Plan,
    pub subscriptions: Vec<Subscription>,
    /// First day counted in `quotas`: the start of the period, or today on the free plan.
    pub since: String,
    pub quotas: Vec<Quota>,
    /// Figures that could not be read; their quotas are left out.
    pub errors: Vec<String>,
}

fn subscription(v: &Value) -> Subscription {
    let day = |key: &str| text(v, key).chars().take(10).collect();
    let plan = v.get("rate_plan").cloned().unwrap_or(Value::Null);
    let name = Some(text(&plan, "public_name")).filter(|n| !n.is_empty()).unwrap_or_else(|| text(&plan, "id"));
    Subscription {
        name,
        price: v.get("price").and_then(Value::as_f64).map(|p| p.to_string()).unwrap_or_default(),
        currency: text(v, "currency"),
        frequency: text(v, "frequency"),
        start: day("current_period_start"),
        end: day("current_period_end"),
    }
}

fn plan_of(subscriptions: &[Subscription]) -> Plan {
    match subscriptions.iter().find(|s| s.name.starts_with("Workers")) {
        Some(s) if s.name == "Workers Paid" => Plan::Paid,
        Some(s) if s.name != "Workers Free" => Plan::Other,
        _ => Plan::Free,
    }
}

impl Cf {
    pub fn plan_usage(&self, account: &str) -> Result<PlanUsage, String> {
        check_id(account)?;
        let out = self.shell.run(&self.bin, &["accounts", "subscriptions", "get"], LIST_TIMEOUT, Some(account), None)?;
        if !out.status_ok {
            return Err(last_line(&out.stderr));
        }
        // Without this answer the plan is unknown; guessing "free" would show the wrong limits.
        let list = json_in(&out.stdout).and_then(|v| v.as_array().cloned());
        let subscriptions: Vec<Subscription> = list.ok_or_else(|| tr!("cf did not return JSON", "cf không trả về JSON"))?.iter().map(subscription).collect();

        let plan = plan_of(&subscriptions);
        let today = crate::stats::date(SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() / 86_400).unwrap_or(0));
        let paid_since = subscriptions.iter().find(|s| s.name == "Workers Paid").map(|s| s.start.clone()).filter(|d| !d.is_empty());
        let since = paid_since.unwrap_or_else(|| today.clone());
        let mut usage = PlanUsage { plan, subscriptions, since, quotas: Vec::new(), errors: Vec::new() };
        if plan == Plan::Other {
            return Ok(usage);
        }

        let (from, to) = (format!("{}T00:00:00Z", usage.since), format!("{today}T23:59:59Z"));
        let run = |sql: &str| self.query(account, None, sql, &from, &to);
        let (workers, d1, objects, kv) = std::thread::scope(|s| {
            let w = s.spawn(|| run("SELECT sum(sampleInterval) AS requests, sum(cpuTimeUs * sampleInterval) AS cpu_us FROM events.workersInvocations"));
            let d = s.spawn(|| run("SELECT sum(rowsRead * sampleInterval) AS rows_read, sum(rowsWritten * sampleInterval) AS rows_written FROM events.d1Queries"));
            let o = s.spawn(|| run("SELECT sum(sampleInterval) AS requests FROM events.durableObjectsInvocations"));
            let k = run("SELECT actionType, sum(sampleInterval) AS n FROM events.kvRequests GROUP BY actionType");
            let lost = |_| Err(tr!("internal error", "lỗi nội bộ"));
            (w.join().unwrap_or_else(lost), d.join().unwrap_or_else(lost), o.join().unwrap_or_else(lost), k)
        });

        let mut add = |limit: Limit, used: u64| {
            if let Some(included) = limit.included(plan) {
                usage.quotas.push(Quota { limit, used, included });
            }
        };
        let total = |rows: &[Value], key: &str| rows.iter().map(|r| crate::stats::count(r, key)).sum::<u64>();
        let mut errors = Vec::new();
        match workers {
            Ok(r) => {
                add(Limit::WorkerRequests, total(&r, "requests"));
                add(Limit::WorkerCpuMs, total(&r, "cpu_us") / 1000);
            }
            Err(e) => errors.push(format!("Workers: {e}")),
        }
        match d1 {
            Ok(r) => {
                add(Limit::D1RowsRead, total(&r, "rows_read"));
                add(Limit::D1RowsWritten, total(&r, "rows_written"));
            }
            Err(e) => errors.push(format!("D1: {e}")),
        }
        match objects {
            Ok(r) => add(Limit::DurableObjectRequests, total(&r, "requests")),
            Err(e) => errors.push(format!("Durable Objects: {e}")),
        }
        match kv {
            Ok(r) => {
                for (limit, action) in [(Limit::KvReads, "read"), (Limit::KvWrites, "write"), (Limit::KvDeletes, "delete"), (Limit::KvLists, "list")] {
                    let used = r.iter().filter(|x| text(x, "actionType") == action).map(|x| crate::stats::count(x, "n")).sum();
                    add(limit, used);
                }
            }
            Err(e) => errors.push(format!("KV: {e}")),
        }
        usage.errors = errors;
        Ok(usage)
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

    fn used(u: &PlanUsage, limit: Limit) -> Option<(u64, u64)> {
        u.quotas.iter().find(|q| q.limit == limit).map(|q| (q.used, q.included))
    }

    #[test]
    fn paid_plan_counts_from_the_start_of_its_period() {
        let (d, cf) = cf(r#"
case "$*" in
  "accounts subscriptions get") echo '[{"rate_plan":{"public_name":"Workers Paid"},"price":5,"currency":"USD","frequency":"monthly","current_period_start":"2026-11-18T00:00:00Z","current_period_end":"2026-12-18T00:00:00Z"}]';;
  *workersInvocations*) echo "$*" > args; echo '{"data":[{"requests":"1200","cpu_us":5000000}]}';;
  *d1Queries*) echo '{"data":[{"rows_read":7,"rows_written":3}]}';;
  *durableObjects*) echo '│ 503 Service Unavailable' >&2; exit 1;;
  *kvRequests*) echo '{"data":[{"actionType":"read","n":9},{"actionType":"write","n":2}]}';;
esac"#);
        let u = cf.plan_usage("a1").unwrap();
        assert_eq!((u.plan, u.since.as_str()), (Plan::Paid, "2026-11-18"));
        assert_eq!((u.subscriptions[0].price.as_str(), u.subscriptions[0].end.as_str()), ("5", "2026-12-18"));
        assert!(std::fs::read_to_string(d.path().join("args")).unwrap().contains("--time-range-start 2026-11-18T00:00:00Z"));
        assert_eq!(used(&u, Limit::WorkerRequests), Some((1200, 10_000_000)));
        assert_eq!(used(&u, Limit::WorkerCpuMs), Some((5000, 30_000_000)));
        assert_eq!(used(&u, Limit::KvReads), Some((9, 10_000_000)));
        assert_eq!(used(&u, Limit::KvDeletes), Some((0, 1_000_000)));
        assert_eq!(used(&u, Limit::DurableObjectRequests), None, "a failed read is not shown as 0");
        assert!(u.errors[0].starts_with("Durable Objects: ") && u.errors[0].contains("503"), "{:?}", u.errors);
    }

    #[test]
    fn free_plan_has_daily_limits_and_an_unknown_plan_has_none() {
        let (_d, free) = cf("case \"$*\" in accounts*) echo '[]';; *) echo '{\"data\":[]}';; esac");
        let u = free.plan_usage("a1").unwrap();
        assert_eq!(u.plan, Plan::Free);
        assert_eq!(used(&u, Limit::WorkerRequests), Some((0, 100_000)));
        assert_eq!(used(&u, Limit::WorkerCpuMs), None);

        let (_d, other) = cf("echo '[{\"rate_plan\":{\"public_name\":\"Workers Enterprise\"}}]'");
        let u = other.plan_usage("a1").unwrap();
        assert_eq!((u.plan, u.quotas.len()), (Plan::Other, 0));

        let (_d, denied) = cf("echo '│ Authentication error' >&2; exit 1");
        assert!(denied.plan_usage("a1").unwrap_err().contains("Authentication"));
    }
}
