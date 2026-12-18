//! Resource scans for the tunnel form. Read-only commands; call from a background thread.
use ops_aws::{DbEndpoint, Instance};
use ops_k8s::Resource;
use ops_tunnel::Kind;

pub fn namespaces(context: Option<&str>) -> Result<Vec<String>, String> {
    ops_k8s::list_namespaces_with(&ops_k8s::resolve_kubectl(), context).map_err(|e| e.to_string())
}

pub fn resources(context: Option<&str>, namespace: &str, kind: Kind) -> Result<Vec<Resource>, String> {
    let bin = ops_k8s::resolve_kubectl();
    match kind {
        Kind::Svc => ops_k8s::list_services_with(&bin, context, namespace),
        Kind::Pod => ops_k8s::list_pods_with(&bin, context, namespace),
    }
    .map_err(|e| e.to_string())
}

/// `filter`: `Key=Value` filters by tag on the AWS side; anything else filters by name/ID.
pub fn instances(profile: &str, region: &str, filter: &str) -> Result<Vec<Instance>, String> {
    let (tag, needle) = ops_aws::parse_filter(filter);
    let list = ops_aws::list_instances_with(
        &ops_aws::resolve_aws_bin(),
        profile,
        region,
        tag.as_ref().map(|(k, v)| (k.as_str(), v.as_str())),
    )
    .map_err(|e| e.to_string())?;
    Ok(ops_aws::filter_instances(list, needle.as_deref()))
}

pub fn databases(profile: &str, region: &str) -> Result<Vec<DbEndpoint>, String> {
    ops_aws::list_databases_with(&ops_aws::resolve_aws_bin(), profile, region).map_err(|e| e.to_string())
}
