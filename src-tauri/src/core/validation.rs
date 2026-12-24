use super::{core_command, stop_child, VALIDATION_TIMEOUT};
use std::{path::Path, process::Stdio};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    time::timeout,
};

pub(super) async fn validate_core_config(
    sidecar: &Path,
    data_dir: &Path,
    config: &Path,
) -> Result<(), String> {
    // Relative provider paths and downloaded geodata must resolve as they do at startup.
    let mut child = core_command(sidecar)
        .arg("-t")
        .arg("-d")
        .arg(data_dir)
        .arg("-f")
        .arg(config)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("failed to validate Mihomo runtime configuration: {error}"))?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let check = async { tokio::join!(child.wait(), read_tail(stdout), read_tail(stderr)) };
    match timeout(VALIDATION_TIMEOUT, check).await {
        Ok((Ok(status), _, _)) if status.success() => Ok(()),
        Ok((Ok(status), stdout, stderr)) => {
            let hint = diagnostic(&stdout).or_else(|| diagnostic(&stderr));
            Err(match hint {
                Some(hint) => format!("Mihomo rejected the configuration ({status}). {hint}"),
                None => {
                    format!("Mihomo rejected generated runtime configuration with status {status}")
                }
            })
        }
        Ok((Err(error), _, _)) => Err(format!(
            "failed while validating Mihomo runtime configuration: {error}"
        )),
        Err(_) => {
            stop_child(child).await;
            Err("Mihomo runtime configuration validation timed out".into())
        }
    }
}

// Drain both pipes even if a subscription causes very verbose output.
async fn read_tail(mut pipe: impl AsyncRead + Unpin) -> Vec<u8> {
    const LIMIT: usize = 16 * 1024;
    let mut tail = Vec::new();
    let mut buf = [0; 4096];
    while let Ok(n @ 1..) = pipe.read(&mut buf).await {
        if tail.len() + n > LIMIT {
            tail.drain(..tail.len() + n - LIMIT);
        }
        tail.extend_from_slice(&buf[..n]);
    }
    tail
}

// Errors can quote entire rules, private URLs and credentials. Only return known
// messages and numeric positions, never a substring of the original log.
fn diagnostic(output: &[u8]) -> Option<String> {
    let log = String::from_utf8_lossy(output);
    log.lines().rev().find_map(|line| {
        let (_, msg) = line.split_once("level=error msg=\"")?;
        let msg = msg.to_ascii_lowercase();
        let position = |prefix: &str, delimiter: &str| {
            let (index, _) = msg.strip_prefix(prefix)?.split_once(delimiter)?;
            index.parse::<u32>().ok()?.checked_add(1)
        };
        let location = if let Some(n) = position("proxy ", ":") {
            format!("Proxy #{n}")
        } else if let Some(n) = position("proxy group[", "]") {
            format!("Proxy group #{n}")
        } else if let Some(n) = position("rules[", "]") {
            format!("Rule #{n}")
        } else if msg.starts_with("parse proxy provider ") {
            "Proxy provider".into()
        } else if msg.starts_with("parse rule provider ") {
            "Rule provider".into()
        } else {
            String::new()
        };
        let reason = [
            (
                "unsupported vehicle type: inline",
                "This core does not support inline providers.",
            ),
            ("unsupported vehicle type:", "Unsupported provider type."),
            ("unsupport vehicle type:", "Unsupported provider type."),
            (
                "unsupport proxy type",
                "Unsupported proxy protocol. Check the subscription format and core version.",
            ),
            (
                "unsupported proxy type",
                "Unsupported proxy protocol. Check the subscription format and core version.",
            ),
            ("unsupported rule type", "Unsupported rule type."),
            ("unsupported type", "Unsupported group type."),
            ("unknown method", "Unsupported cipher."),
            ("duplicate name", "Duplicate proxy name."),
            ("duplicate group name", "Duplicate proxy group name."),
            (
                "loop is detected in proxygroup",
                "Circular proxy group reference.",
            ),
            (
                "can't download",
                "Could not download required data. Check network access and data sources.",
            ),
            ("can't initial geo", "Could not load geographical data."),
            (
                "not found",
                "Referenced proxy, group or provider was not found.",
            ),
            (
                "not subpath of home directory",
                "Provider path must stay within the application data directory.",
            ),
            (
                "nameserver cannot be empty",
                "DNS requires at least one nameserver.",
            ),
            ("missing", "A required field is missing."),
            ("cannot parse", "Invalid field value."),
            ("unmarshal errors", "Check the YAML field types."),
        ]
        .into_iter()
        .find_map(|(pattern, hint)| msg.contains(pattern).then_some(hint));
        match (location.is_empty(), reason) {
            (false, Some(hint)) => Some(format!("{location}. {hint}")),
            (false, None) => Some(format!("Check {location}.")),
            (true, Some(hint)) => Some(hint.to_owned()),
            (true, None) => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reports_known_errors_and_one_based_positions() {
        for (msg, expected) in [
            ("unsupported vehicle type: inline", "This core does not support inline providers."),
            ("unsupported vehicle type: private", "Unsupported provider type."),
            ("proxy 0: unsupport proxy type: private", "Proxy #1. Unsupported proxy protocol. Check the subscription format and core version."),
            ("proxy group[12]: private: 'private' not found", "Proxy group #13. Referenced proxy, group or provider was not found."),
            ("rules[2] [GEOIP,CN,private] error: can't download MMDB: Get https://private", "Rule #3. Could not download required data. Check network access and data sources."),
            ("proxy private is the duplicate name", "Duplicate proxy name."),
            ("proxy 3: secret value", "Check Proxy #4."),
        ] {
            let log = format!("time=\"now\" level=error msg=\"{msg}\"\r\nconfiguration file private test failed\r\n");
            assert_eq!(diagnostic(log.as_bytes()).as_deref(), Some(expected));
        }
        assert_eq!(
            diagnostic(b"level=error msg=\"private unknown failure\""),
            None
        );
        assert_eq!(diagnostic(b"level=info msg=\"proxy 0: missing\""), None);
    }

    #[tokio::test]
    async fn large_output_keeps_the_last_error_with_bounded_memory() {
        let mut log = vec![b'x'; 512 * 1024];
        log.extend_from_slice(b"\nlevel=error msg=\"rules[19] unsupported rule type private\"");
        let tail = read_tail(log.as_slice()).await;
        assert!(tail.len() <= 16 * 1024);
        assert_eq!(
            diagnostic(&tail).as_deref(),
            Some("Rule #20. Unsupported rule type.")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn validates_in_runtime_data_dir_and_collects_both_streams() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("app data");
        let config = data.join("runtime/candidate.yaml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(&config, "rules: []").unwrap();
        let sidecar = root.path().join("validator");
        for fd in [1, 2] {
            fs::write(&sidecar, format!(r#"#!/bin/sh
[ "$1" = "-t" ] && [ "$2" = "-d" ] && [ "$4" = "-f" ] && [ "$5" = "$3/runtime/candidate.yaml" ] || exit 9
echo 'level=error msg="proxy 1: ss private:443 initialize error: unknown method: private"' >&{fd}
exit 1
"#)).unwrap();
            fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o755)).unwrap();
            let error = validate_core_config(&sidecar, &data, &config)
                .await
                .unwrap_err();
            assert!(error.contains("Proxy #2. Unsupported cipher."), "{error}");
            assert!(!error.contains("private"));
        }
    }
}
