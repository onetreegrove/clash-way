use serde_yaml::{Mapping, Value};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use super::assets::normalize_relative;

const TLS_FILE_KEYS: &[&str] = &[
    "ca-file",
    "cert-file",
    "certificate-file",
    "key-file",
    "private-key-file",
    "client-certificate-file",
    "client-key-file",
];
const AMBIGUOUS_CREDENTIAL_KEYS: &[&str] = &[
    "ca",
    "cert",
    "certificate",
    "private-key",
    "client-certificate",
    "client-key",
];
const GEODATA_KEYS: &[&str] = &["mmdb", "asn-mmdb", "geoip", "geosite"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum NodeContext {
    #[default]
    Generic,
    Tls,
    WireGuard,
    Ssh,
}

pub(crate) fn collect_schema_paths(
    value: &mut Value,
    files: &mut HashSet<PathBuf>,
    directories: &mut HashSet<PathBuf>,
    destination_prefix: &Path,
) -> Result<(), String> {
    let root = value
        .as_mapping_mut()
        .ok_or_else(|| "TUN runtime configuration must be a mapping".to_string())?;
    for section in ["proxy-providers", "rule-providers"] {
        let Some(Value::Mapping(providers)) = root.get_mut(Value::String(section.into())) else {
            continue;
        };
        for provider in providers.values_mut() {
            let provider = provider
                .as_mapping_mut()
                .ok_or_else(|| format!("{section} entries must be mappings"))?;
            if let Some(path) = provider.get_mut(Value::String("path".into())) {
                rewrite_file_value(path, files, false, destination_prefix)?;
            }
            walk_known_fields(provider, files, true, destination_prefix)?;
        }
    }
    if let Some(value) = root.get_mut(Value::String("external-ui".into())) {
        let Value::String(path) = value else {
            return Err("external-ui must be a relative directory path".into());
        };
        let normalized = normalize_relative(path)?;
        *path = display_path(&destination_prefix.join(&normalized))?;
        directories.insert(normalized);
    }
    for key in GEODATA_KEYS {
        if let Some(value) = root.get_mut(Value::String((*key).into())) {
            rewrite_file_value(value, files, false, destination_prefix)?;
        }
    }
    walk_known_fields(root, files, false, destination_prefix)
}

fn walk_known_fields(
    mapping: &mut Mapping,
    files: &mut HashSet<PathBuf>,
    provider_context: bool,
    destination_prefix: &Path,
) -> Result<(), String> {
    walk_fields(
        mapping,
        files,
        provider_context,
        NodeContext::Generic,
        destination_prefix,
    )
}

fn walk_fields(
    mapping: &mut Mapping,
    files: &mut HashSet<PathBuf>,
    provider_context: bool,
    inherited_context: NodeContext,
    destination_prefix: &Path,
) -> Result<(), String> {
    let declared_context = node_context(mapping);
    let context = if declared_context == NodeContext::Generic {
        inherited_context
    } else {
        declared_context
    };
    for (key, value) in mapping.iter_mut() {
        let key = key.as_str().unwrap_or_default();
        if ["proxy-providers", "rule-providers", "external-ui"].contains(&key)
            || GEODATA_KEYS.contains(&key)
            || (provider_context && key == "path")
        {
            continue;
        }
        if key == "path" {
            return Err("unsupported Mihomo path field outside a provider schema".into());
        }
        if TLS_FILE_KEYS.contains(&key) {
            rewrite_file_value(value, files, false, destination_prefix)?;
            continue;
        }
        if AMBIGUOUS_CREDENTIAL_KEYS.contains(&key) {
            rewrite_credential_value(value, key, context, files, destination_prefix)?;
            continue;
        }
        match value {
            Value::Mapping(child) => walk_fields(
                child,
                files,
                false,
                if key == "tls" {
                    NodeContext::Tls
                } else {
                    NodeContext::Generic
                },
                destination_prefix,
            )?,
            Value::Sequence(sequence) => {
                for child in sequence {
                    if let Value::Mapping(child) = child {
                        walk_fields(
                            child,
                            files,
                            false,
                            NodeContext::Generic,
                            destination_prefix,
                        )?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn node_context(mapping: &Mapping) -> NodeContext {
    let Some(node_type) = mapping
        .get(Value::String("type".into()))
        .and_then(Value::as_str)
        .map(str::trim)
    else {
        return NodeContext::Generic;
    };
    if node_type.eq_ignore_ascii_case("wireguard") {
        NodeContext::WireGuard
    } else if node_type.eq_ignore_ascii_case("ssh") {
        NodeContext::Ssh
    } else {
        NodeContext::Generic
    }
}

fn rewrite_credential_value(
    value: &mut Value,
    key: &str,
    context: NodeContext,
    files: &mut HashSet<PathBuf>,
    destination_prefix: &Path,
) -> Result<(), String> {
    let Value::String(material) = value else {
        return Err("Mihomo credential field must be a string".into());
    };
    if material.trim_start().starts_with("-----BEGIN ")
        || material.starts_with("http://")
        || material.starts_with("https://")
    {
        return Ok(());
    }
    match context {
        NodeContext::WireGuard => Ok(()),
        NodeContext::Ssh if key == "private-key" => {
            rewrite_file_value(value, files, true, destination_prefix)
        }
        NodeContext::Tls => rewrite_file_value(value, files, true, destination_prefix),
        NodeContext::Generic | NodeContext::Ssh => Err(format!(
            "ambiguous Mihomo {key} field requires a supported typed context or an explicit *-file field"
        )),
    }
}

fn rewrite_file_value(
    value: &mut Value,
    files: &mut HashSet<PathBuf>,
    allow_inline_pem: bool,
    destination_prefix: &Path,
) -> Result<(), String> {
    let Value::String(path) = value else {
        return Err("Mihomo file asset field must be a string".into());
    };
    if allow_inline_pem && path.trim_start().starts_with("-----BEGIN ") {
        return Ok(());
    }
    if path.starts_with("http://") || path.starts_with("https://") {
        return Ok(());
    }
    let normalized = normalize_relative(path)?;
    *path = display_path(&destination_prefix.join(&normalized))?;
    files.insert(normalized);
    Ok(())
}

fn display_path(path: &Path) -> Result<String, String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| "root Mihomo asset path must be UTF-8".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(value: &mut Value) -> Result<HashSet<PathBuf>, String> {
        let mut files = HashSet::new();
        collect_schema_paths(
            value,
            &mut files,
            &mut HashSet::new(),
            Path::new("/private/root/revision/assets"),
        )?;
        Ok(files)
    }

    #[test]
    fn wireguard_private_key_is_opaque_credential_material() {
        let private_key = "u7vL/4Aq7+vZQ6nCSF2oV69GdL3NwXxYz0pR8sT1u2A=";
        let mut value: Value = serde_yaml::from_str(&format!(
            "proxies:\n  - name: wg\n    type: wireguard\n    private-key: '{private_key}'\n"
        ))
        .unwrap();

        let files = collect(&mut value).unwrap();

        assert!(files.is_empty());
        assert_eq!(value["proxies"][0]["private-key"], private_key);
    }

    #[test]
    fn ssh_private_key_and_tls_assets_are_revision_bound() {
        let mut value: Value = serde_yaml::from_str(
            "proxies:\n  - name: shell\n    type: ssh\n    private-key: keys/id_ed25519\ntls:\n  client-key: tls/client.key\n  ca-file: tls/ca.pem\n",
        )
        .unwrap();

        let files = collect(&mut value).unwrap();

        assert_eq!(
            value["proxies"][0]["private-key"],
            "/private/root/revision/assets/keys/id_ed25519"
        );
        assert_eq!(
            value["tls"]["client-key"],
            "/private/root/revision/assets/tls/client.key"
        );
        assert_eq!(
            value["tls"]["ca-file"],
            "/private/root/revision/assets/tls/ca.pem"
        );
        assert_eq!(
            files,
            HashSet::from([
                PathBuf::from("keys/id_ed25519"),
                PathBuf::from("tls/client.key"),
                PathBuf::from("tls/ca.pem")
            ])
        );
    }

    #[test]
    fn ambiguous_untyped_credentials_fail_closed() {
        let mut value: Value =
            serde_yaml::from_str("plugin:\n  client-key: opaque-credential\n").unwrap();

        let error = collect(&mut value).unwrap_err();

        assert!(error.contains("ambiguous Mihomo client-key"));
    }

    #[test]
    fn inline_pem_is_preserved_unknown_path_fails_and_provider_is_revision_bound() {
        let pem = "-----BEGIN CERTIFICATE-----\nabc\n-----END CERTIFICATE-----";
        let mut value: Value = serde_yaml::from_str(&format!(
            "tls:\n  certificate: |\n{}\nproxy-providers:\n  a:\n    path: providers/a.yaml\n",
            pem.lines()
                .map(|line| format!("    {line}"))
                .collect::<Vec<_>>()
                .join("\n")
        ))
        .unwrap();
        let files = collect(&mut value).unwrap();
        assert!(value["tls"]["certificate"]
            .as_str()
            .unwrap()
            .starts_with("-----BEGIN"));
        assert_eq!(
            value["proxy-providers"]["a"]["path"].as_str().unwrap(),
            "/private/root/revision/assets/providers/a.yaml"
        );
        assert_eq!(files, HashSet::from([PathBuf::from("providers/a.yaml")]));

        let mut unknown: Value = serde_yaml::from_str("plugin:\n  path: arbitrary.bin\n").unwrap();
        assert!(collect_schema_paths(
            &mut unknown,
            &mut HashSet::new(),
            &mut HashSet::new(),
            Path::new("/private/root")
        )
        .unwrap_err()
        .contains("unsupported Mihomo path"));
    }
}
