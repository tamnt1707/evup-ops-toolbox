//! What a deployed Worker is connected to. Only names and targets are kept: the API also
//! returns the values of plain variables, and those never leave this file.
use crate::client::{check_id, checked, text};
use crate::{Cf, Client};
use ops_core::tr;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    /// Cloudflare's binding type, such as `d1` or `secret_text`.
    pub kind: String,
    /// The name the Worker's code uses.
    pub name: String,
    /// Id or name of the resource behind it; empty when there is none.
    pub target: String,
    /// The class of a Durable Object.
    pub class: String,
}

fn binding(v: &Value) -> Binding {
    let kind = text(v, "type");
    let key: &[&str] = match kind.as_str() {
        "d1" => &["database_id", "id"],
        "kv_namespace" | "durable_object_namespace" => &["namespace_id"],
        "r2_bucket" => &["bucket_name"],
        "queue" => &["queue_name"],
        "service" => &["service"],
        _ => &[],
    };
    let target = key.iter().map(|k| text(v, k)).find(|t| !t.is_empty()).unwrap_or_default();
    Binding { name: text(v, "name"), class: text(v, "class_name"), target, kind }
}

/// The version taking the most traffic in the newest deployment.
fn live_version(deployments: &Value) -> Option<String> {
    let list = deployments.as_array().or_else(|| deployments["deployments"].as_array())?;
    let newest = list.iter().max_by_key(|d| text(d, "created_on"))?;
    let share = |v: &Value| v["percentage"].as_f64().unwrap_or(0.0);
    let version = newest["versions"].as_array()?.iter().max_by(|a, b| share(a).total_cmp(&share(b)))?;
    Some(text(version, "version_id"))
}

fn bindings_of(version: &Value) -> Vec<Binding> {
    let list = version["bindings"].as_array().or_else(|| version["resources"]["bindings"].as_array());
    list.into_iter().flatten().map(binding).collect()
}

impl Client {
    pub fn bindings(&self, account: &str, script: &str) -> Result<Vec<Binding>, String> {
        check_id(account)?;
        let base = format!("/accounts/{account}/workers/scripts/{}", checked(script)?);
        let get = |path: String| {
            self.get(&path).map_err(|(status, m)| match status {
                401 | 403 => tr!("The token lacks the permission Account → Workers Scripts → Read", "Token thiếu quyền Account → Workers Scripts → Read"),
                _ => m,
            })
        };
        let deployed = get(format!("{base}/deployments"))?;
        let Some(id) = live_version(&deployed["result"]) else { return Ok(Vec::new()) };
        Ok(bindings_of(&get(format!("{base}/versions/{}", checked(&id)?))?["result"]))
    }
}

impl Cf {
    pub fn bindings(&self, account: &str, script: &str) -> Result<Vec<Binding>, String> {
        check_id(account)?;
        let script = checked(script)?;
        let deployed = self.json(account, &["workers", "deployments", "list", "--script-name", script])?;
        let Some(id) = live_version(&deployed) else { return Ok(Vec::new()) };
        Ok(bindings_of(&self.json(account, &["workers", "versions", "get", checked(&id)?, "--worker-id", script])?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keeps_names_and_targets_and_never_a_value() {
        let version = json!({"resources": {"bindings": [
            {"type": "plain_text", "name": "API_URL", "text": "do-not-keep"},
            {"type": "d1", "name": "DB", "id": "d-1"},
            {"type": "durable_object_namespace", "name": "ROOM", "namespace_id": "n1", "class_name": "Room"},
            {"type": "service", "name": "AUTH", "service": "auth-worker"}
        ]}});
        let b = bindings_of(&version);
        assert!(!format!("{b:?}").contains("do-not-keep"));
        assert_eq!(b.iter().map(|b| b.target.as_str()).collect::<Vec<_>>(), ["", "d-1", "n1", "auth-worker"]);
        assert_eq!(b[2].class, "Room");
    }

    #[test]
    fn reads_the_version_that_is_live() {
        let d = json!({"deployments": [
            {"created_on": "2026-12-01", "versions": [{"version_id": "old", "percentage": 100}]},
            {"created_on": "2026-12-20", "versions": [{"version_id": "canary", "percentage": 10}, {"version_id": "main", "percentage": 90}]}
        ]});
        assert_eq!(live_version(&d).as_deref(), Some("main"));
        assert_eq!(live_version(&json!([])), None);
    }
}
