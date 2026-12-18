//! Read-only AWS scans used to pick the bastion and database for SSM tunnels.
use ops_core::tr;
use ops_core::{run_cmd, Error, Result};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    pub id: String,
    pub name: String,
    pub private_ip: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbEndpoint {
    pub id: String,
    pub host: String,
    pub port: u16,
}

/// User filter: with `=` it is a tag (key=value), otherwise a substring of the name or ID.
pub fn parse_filter(filter: &str) -> (Option<(String, String)>, Option<String>) {
    let f = filter.trim();
    if f.is_empty() {
        return (None, None);
    }
    match f.split_once('=') {
        Some((k, v)) if !k.trim().is_empty() && !v.trim().is_empty() => {
            (Some((k.trim().to_string(), v.trim().to_string())), None)
        }
        _ => (None, Some(f.to_string())),
    }
}

pub fn filter_instances(list: Vec<Instance>, needle: Option<&str>) -> Vec<Instance> {
    let Some(n) = needle.map(str::to_lowercase) else { return list };
    list.into_iter()
        .filter(|i| i.name.to_lowercase().contains(&n) || i.id.to_lowercase().contains(&n))
        .collect()
}

fn arg_ok(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || " ._:/@+-".contains(c))
}

fn region_ok(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

pub fn parse_instances(json: &str) -> Result<Vec<Instance>> {
    let rows: Vec<Vec<Option<String>>> =
        serde_json::from_str(json).map_err(|e| Error::Parse(format!("ec2: {e}")))?;
    let mut out: Vec<Instance> = rows
        .into_iter()
        .filter_map(|r| {
            Some(Instance {
                id: r.first()?.clone()?,
                private_ip: r.get(1).cloned().flatten().unwrap_or_default(),
                name: r.get(2).cloned().flatten().unwrap_or_default(),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    Ok(out)
}

fn run_json(aws_bin: &str, args: &[&str]) -> Result<String> {
    let o = run_cmd(aws_bin, args, Duration::from_secs(25))?;
    if o.status_ok {
        Ok(o.stdout)
    } else {
        Err(Error::Command(o.stderr.lines().find(|l| !l.trim().is_empty()).map(|l| l.trim().to_string()).unwrap_or_else(|| tr!("aws failed", "aws lỗi"))))
    }
}

/// Running EC2 instances; `tag` is a (key, value) filter applied by AWS.
pub fn list_instances_with(
    aws_bin: &str,
    profile: &str,
    region: &str,
    tag: Option<(&str, &str)>,
) -> Result<Vec<Instance>> {
    if !arg_ok(profile) || !region_ok(region) {
        return Err(Error::Command(tr!("invalid profile or region", "profile hoặc region không hợp lệ")));
    }
    let mut filters = vec!["Name=instance-state-name,Values=running".to_string()];
    if let Some((k, v)) = tag {
        if !arg_ok(k) || !arg_ok(v) || k.contains('=') || v.contains(',') {
            return Err(Error::Command(tr!("invalid tag filter", "tag lọc không hợp lệ")));
        }
        filters.push(format!("Name=tag:{k},Values={v}"));
    }
    let mut args = vec!["ec2", "describe-instances", "--profile", profile, "--region", region, "--filters"];
    args.extend(filters.iter().map(String::as_str));
    args.extend([
        "--query",
        "Reservations[].Instances[].[InstanceId,PrivateIpAddress,Tags[?Key=='Name'].Value | [0]]",
        "--output",
        "json",
    ]);
    parse_instances(&run_json(aws_bin, &args)?)
}

pub fn parse_db(json: &str) -> Result<Vec<DbEndpoint>> {
    let rows: Vec<Vec<serde_json::Value>> =
        serde_json::from_str(json).map_err(|e| Error::Parse(format!("rds: {e}")))?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            Some(DbEndpoint {
                id: r.first()?.as_str()?.to_string(),
                host: r.get(1)?.as_str()?.to_string(),
                port: u16::try_from(r.get(2)?.as_u64()?).ok()?,
            })
        })
        .collect())
}

/// RDS instances + Aurora clusters. A permission error on one kind is ignored if the other returns results.
pub fn list_databases_with(aws_bin: &str, profile: &str, region: &str) -> Result<Vec<DbEndpoint>> {
    if !arg_ok(profile) || !region_ok(region) {
        return Err(Error::Command(tr!("invalid profile or region", "profile hoặc region không hợp lệ")));
    }
    let run = |cmd: &str, query: &str| {
        run_json(
            aws_bin,
            &["rds", cmd, "--profile", profile, "--region", region, "--query", query, "--output", "json"],
        )
        .and_then(|j| parse_db(&j))
    };
    let inst = run("describe-db-instances", "DBInstances[].[DBInstanceIdentifier,Endpoint.Address,Endpoint.Port]");
    let clus = run("describe-db-clusters", "DBClusters[].[DBClusterIdentifier,Endpoint,Port]");
    let mut out = match (inst, clus) {
        (Ok(mut a), Ok(b)) => {
            a.extend(b);
            a
        }
        (Ok(a), Err(_)) => a,
        (Err(_), Ok(b)) => b,
        (Err(e), Err(_)) => return Err(e),
    };
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fake_aws(d: &std::path::Path, body: &str) -> String {
        let p = d.join("aws");
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn filter_parsing() {
        assert_eq!(parse_filter(""), (None, None));
        assert_eq!(parse_filter(" Environment = dev "), (Some(("Environment".into(), "dev".into())), None));
        assert_eq!(parse_filter("bastion"), (None, Some("bastion".into())));
        assert_eq!(parse_filter("=x"), (None, Some("=x".into())));
    }

    #[test]
    fn parses_instances_with_null_name_and_sorts() {
        let v = parse_instances(r#"[["i-2","10.0.0.2",null],["i-1","10.0.0.1","bastion"],[null,"x","y"]]"#).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].name, "");
        assert_eq!(v[1], Instance { id: "i-1".into(), name: "bastion".into(), private_ip: "10.0.0.1".into() });
        assert_eq!(filter_instances(v.clone(), Some("BAST")).len(), 1);
        assert_eq!(filter_instances(v, Some("i-2")).len(), 1);
    }

    #[test]
    fn list_instances_passes_expected_args_and_tag_filter() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("args");
        let bin = fake_aws(d.path(), &format!("echo \"$@\" > {}\necho '[[\"i-1\",\"10.0.0.1\",\"bastion\"]]'", out.display()));
        let v = list_instances_with(&bin, "stock-dev-oauth", "ap-northeast-1", Some(("Environment", "dev"))).unwrap();
        assert_eq!(v.len(), 1);
        let args = std::fs::read_to_string(&out).unwrap();
        assert!(args.starts_with("ec2 describe-instances --profile stock-dev-oauth --region ap-northeast-1 --filters Name=instance-state-name,Values=running Name=tag:Environment,Values=dev --query"), "{args}");
    }

    #[test]
    fn rejects_bad_arguments_without_running_aws() {
        let d = tempfile::tempdir().unwrap();
        let marker = d.path().join("ran");
        let bin = fake_aws(d.path(), &format!("touch {}", marker.display()));
        assert!(list_instances_with(&bin, "--profile", "ap-northeast-1", None).is_err());
        assert!(list_instances_with(&bin, "p", "ap northeast", None).is_err());
        assert!(list_instances_with(&bin, "p", "us-east-1", Some(("K", "a,b"))).is_err());
        assert!(list_databases_with(&bin, "p", "../x").is_err());
        assert!(!marker.exists());
    }

    #[test]
    fn aws_error_message_is_first_stderr_line() {
        let d = tempfile::tempdir().unwrap();
        let bin = fake_aws(d.path(), "echo 'An error occurred (UnauthorizedOperation)' >&2\nexit 254");
        let e = list_instances_with(&bin, "p", "us-east-1", None).unwrap_err();
        assert!(e.to_string().contains("UnauthorizedOperation"));
    }

    #[test]
    fn databases_merge_instances_and_clusters_and_tolerate_one_failure() {
        let d = tempfile::tempdir().unwrap();
        let bin = fake_aws(
            d.path(),
            r#"case "$2" in
describe-db-instances) echo '[["pg-dev","pg-dev.x.rds.amazonaws.com",5432],["nohost",null,null]]';;
describe-db-clusters) echo '[["aurora","aurora.cluster-x.rds.amazonaws.com",3306]]';;
esac"#,
        );
        let v = list_databases_with(&bin, "p", "us-east-1").unwrap();
        assert_eq!(v.iter().map(|d| (d.id.as_str(), d.port)).collect::<Vec<_>>(), [("aurora", 3306), ("pg-dev", 5432)]);
        let bin2 = fake_aws(
            d.path(),
            r#"case "$2" in
describe-db-instances) echo '[["pg","pg.x",5432]]';;
describe-db-clusters) echo 'AccessDenied' >&2; exit 254;;
esac"#,
        );
        assert_eq!(list_databases_with(&bin2, "p", "us-east-1").unwrap().len(), 1);
    }
}
