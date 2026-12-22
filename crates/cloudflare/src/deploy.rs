//! The latest deployments of a Worker: what went live, when and from where.
use crate::client::{check_id, checked, text};
use crate::logs::redact;
use crate::{Cf, Client};
use ops_core::tr;
use serde_json::Value;

const SHOWN: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deployment {
    /// When, as Cloudflare writes it.
    pub at: String,
    /// wrangler, dash, api, ...
    pub source: String,
    /// The note given with the deploy.
    pub message: String,
    /// (first characters of the version id, share of the traffic in percent)
    pub versions: Vec<(String, u64)>,
    pub author: String,
}

fn deployment(v: &Value) -> Deployment {
    let note = |key: &str| text(&v["annotations"], key);
    let message = Some(note("workers/message")).filter(|m| !m.is_empty()).unwrap_or_else(|| note("workers/triggered_by"));
    let versions = v["versions"].as_array().into_iter().flatten();
    Deployment {
        at: text(v, "created_on"),
        source: text(v, "source"),
        message: redact(&message),
        versions: versions.map(|x| (text(x, "version_id").chars().take(8).collect(), x["percentage"].as_f64().unwrap_or(0.0).round() as u64)).collect(),
        author: text(v, "author_email"),
    }
}

/// Newest first.
fn latest(answer: &Value) -> Vec<Deployment> {
    let list = answer.as_array().or_else(|| answer["deployments"].as_array());
    let mut out: Vec<Deployment> = list.into_iter().flatten().map(deployment).collect();
    out.sort_by(|a, b| b.at.cmp(&a.at));
    out.truncate(SHOWN);
    out
}

impl Client {
    pub fn deployments(&self, account: &str, script: &str) -> Result<Vec<Deployment>, String> {
        check_id(account)?;
        let path = format!("/accounts/{account}/workers/scripts/{}/deployments", checked(script)?);
        let v = self.get(&path).map_err(|(status, m)| match status {
            401 | 403 => tr!("The token lacks the permission Account → Workers Scripts → Read", "Token thiếu quyền Account → Workers Scripts → Read"),
            _ => m,
        })?;
        Ok(latest(&v["result"]))
    }
}

impl Cf {
    pub fn deployments(&self, account: &str, script: &str) -> Result<Vec<Deployment>, String> {
        check_id(account)?;
        Ok(latest(&self.json(account, &["workers", "deployments", "list", "--script-name", checked(script)?])?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn newest_first_with_note_and_shares_and_no_secret_in_the_note() {
        let v = json!({"deployments": [
            {"created_on": "2026-12-01T00:00:00Z", "source": "dash", "versions": []},
            {"created_on": "2026-12-20T10:00:00Z", "source": "wrangler", "author_email": "a@b.co",
             "annotations": {"workers/message": "fix token=abc123"},
             "versions": [{"version_id": "0123456789abcdef", "percentage": 90}, {"version_id": "ffff", "percentage": 10}]}
        ]});
        let d = latest(&v);
        assert_eq!((d[0].source.as_str(), d[0].message.as_str()), ("wrangler", "fix token=[hidden]"));
        assert_eq!(d[0].versions, [("01234567".to_string(), 90), ("ffff".to_string(), 10)]);
        assert_eq!(d[1].at, "2026-12-01T00:00:00Z");
    }
}
