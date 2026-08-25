//! Session-scoped macOS DNS ownership for the Electron-compatible autoSetDNS option.
//!
//! The journal records only values written by this app session. Restoration is
//! conditional: if another tool changed a service after we wrote it, that
//! service is left untouched rather than overwriting the user's change.

use super::client::ProductionTunLauncher;
use serde::{Deserialize, Serialize};
use std::{future::Future, net::IpAddr, path::PathBuf, pin::Pin, sync::Arc};
use tokio::sync::Mutex;

pub(crate) const PUBLIC_DNS: &str = "223.5.5.5";
const JOURNAL_FILE: &str = ".tun-dns-ownership.json";
const MAX_SERVICE_NAME_BYTES: usize = 128;
const MAX_DNS_SERVERS: usize = 16;

pub(crate) type DnsFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

pub(crate) trait DnsRunner: Send + Sync {
    fn active_services<'a>(&'a self) -> DnsFuture<'a, Vec<String>>;
    fn get_servers<'a>(&'a self, service: &'a str) -> DnsFuture<'a, Vec<String>>;
    fn set_servers<'a>(&'a self, service: &'a str, servers: &'a [String]) -> DnsFuture<'a, ()>;
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DnsOwnershipEntry {
    pub service: String,
    pub before: Vec<String>,
    pub owned: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct DnsOwnershipJournal {
    entries: Vec<DnsOwnershipEntry>,
}

pub(crate) struct DnsOwnershipState {
    root: PathBuf,
    runner: Arc<dyn DnsRunner>,
    transition: Mutex<()>,
}

impl DnsOwnershipState {
    pub(crate) fn new(root: PathBuf, runner: Arc<dyn DnsRunner>) -> Self {
        Self {
            root,
            runner,
            transition: Mutex::new(()),
        }
    }

    pub(crate) fn production(root: PathBuf, launcher: Arc<ProductionTunLauncher>) -> Self {
        Self::new(root, Arc::new(NetworkSetupDnsRunner { launcher }))
    }

    pub(crate) async fn reconcile(&self, enabled: bool) -> Result<(), String> {
        let _transition = self.transition.lock().await;
        if enabled {
            self.apply_locked().await
        } else {
            self.restore_locked().await
        }
    }

    pub(crate) async fn restore(&self) -> Result<(), String> {
        let _transition = self.transition.lock().await;
        self.restore_locked().await
    }

    pub(crate) async fn import_legacy_origin(&self, origin: Option<&str>) -> Result<(), String> {
        let Some(origin) = origin else {
            return Ok(());
        };
        let _transition = self.transition.lock().await;
        if self.read_journal()?.is_some() {
            return Ok(());
        }
        let before = parse_legacy_origin(origin)?;
        let services = self.runner.active_services().await?;
        let mut owned_services = Vec::new();
        for service in services {
            if self.runner.get_servers(&service).await? == vec![PUBLIC_DNS.to_string()] {
                owned_services.push(service);
            }
        }
        if owned_services.len() != 1 {
            return Ok(());
        }
        let journal = DnsOwnershipJournal {
            entries: vec![DnsOwnershipEntry {
                service: owned_services.remove(0),
                before,
                owned: vec![PUBLIC_DNS.into()],
            }],
        };
        validate_journal(&journal)?;
        self.write_journal(&journal)
    }

    fn journal_path(&self) -> PathBuf {
        self.root.join(JOURNAL_FILE)
    }

    fn read_journal(&self) -> Result<Option<DnsOwnershipJournal>, String> {
        let path = self.journal_path();
        match std::fs::read_to_string(&path) {
            Ok(contents) => {
                let journal = serde_json::from_str(&contents).map_err(|error| {
                    format!(
                        "failed to parse DNS ownership journal {}: {error}",
                        path.display()
                    )
                })?;
                Ok(Some(journal))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!(
                "failed to read DNS ownership journal {}: {error}",
                path.display()
            )),
        }
    }

    fn write_journal(&self, journal: &DnsOwnershipJournal) -> Result<(), String> {
        std::fs::create_dir_all(&self.root).map_err(|error| {
            format!(
                "failed to create DNS ownership journal directory {}: {error}",
                self.root.display()
            )
        })?;
        let path = self.journal_path();
        let temporary = path.with_extension("json.tmp");
        let contents = serde_json::to_vec(journal)
            .map_err(|error| format!("failed to encode DNS ownership journal: {error}"))?;
        std::fs::write(&temporary, contents).map_err(|error| {
            format!(
                "failed to write DNS ownership journal {}: {error}",
                temporary.display()
            )
        })?;
        std::fs::rename(&temporary, &path).map_err(|error| {
            format!(
                "failed to publish DNS ownership journal {}: {error}",
                path.display()
            )
        })
    }

    fn remove_journal(&self) -> Result<(), String> {
        match std::fs::remove_file(self.journal_path()) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("failed to remove DNS ownership journal: {error}")),
        }
    }

    async fn apply_locked(&self) -> Result<(), String> {
        let mut journal = self.read_journal()?.unwrap_or_default();
        validate_journal(&journal)?;
        let services = self.runner.active_services().await?;
        let mut changed = false;

        // Reconcile entries from a previous attempt first. A foreign value means
        // this session no longer owns that service and must not overwrite it.
        for entry in &journal.entries {
            let current = self.runner.get_servers(&entry.service).await?;
            if current == entry.owned {
                continue;
            }
            if current == entry.before {
                if let Err(error) = self.runner.set_servers(&entry.service, &entry.owned).await {
                    self.rollback_failed_apply(&journal, &entry.service, error)
                        .await?;
                }
            }
        }

        for service in services {
            if journal.entries.iter().any(|entry| entry.service == service) {
                continue;
            }
            let current = self.runner.get_servers(&service).await?;
            if current == vec![PUBLIC_DNS.to_string()] {
                continue;
            }
            let entry = DnsOwnershipEntry {
                service: service.clone(),
                before: current,
                owned: vec![PUBLIC_DNS.to_string()],
            };
            validate_entry(&entry)?;
            journal.entries.push(entry);
            self.write_journal(&journal)?;
            changed = true;

            let entry = journal.entries.last().expect("entry was just pushed");
            if let Err(error) = self.runner.set_servers(&service, &entry.owned).await {
                self.rollback_failed_apply(&journal, &service, error)
                    .await?;
            }
        }

        if changed {
            self.write_journal(&journal)?;
        }
        Ok(())
    }

    async fn rollback_failed_apply(
        &self,
        journal: &DnsOwnershipJournal,
        service: &str,
        error: String,
    ) -> Result<(), String> {
        if let Err(rollback_error) = self.restore_entries(&journal.entries).await {
            return Err(format!(
                "failed to set DNS for {service}: {error}; ownership rollback also failed: {rollback_error}"
            ));
        }
        self.remove_journal()?;
        Err(format!("failed to set DNS for {service}: {error}"))
    }

    async fn restore_locked(&self) -> Result<(), String> {
        let Some(journal) = self.read_journal()? else {
            return Ok(());
        };
        validate_journal(&journal)?;
        self.restore_entries(&journal.entries).await?;
        self.remove_journal()
    }

    async fn restore_entries(&self, entries: &[DnsOwnershipEntry]) -> Result<(), String> {
        let mut errors = Vec::new();
        for entry in entries.iter().rev() {
            let current = match self.runner.get_servers(&entry.service).await {
                Ok(current) => current,
                Err(error) => {
                    errors.push(format!("{}: {error}", entry.service));
                    continue;
                }
            };
            if current != entry.owned {
                continue;
            }
            if let Err(error) = self.runner.set_servers(&entry.service, &entry.before).await {
                errors.push(format!("{}: {error}", entry.service));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "DNS ownership restore failed: {}",
                errors.join("; ")
            ))
        }
    }
}

fn validate_service(service: &str) -> Result<(), String> {
    if service.is_empty()
        || service.len() > MAX_SERVICE_NAME_BYTES
        || service.starts_with('*')
        || service.contains('\0')
        || service.contains('\n')
        || service.contains('\r')
    {
        return Err("network service name is invalid".into());
    }
    Ok(())
}

fn validate_dns(value: &str) -> Result<(), String> {
    value
        .parse::<IpAddr>()
        .map(|_| ())
        .map_err(|_| format!("DNS server must be a literal IP address: {value}"))
}

fn validate_entry(entry: &DnsOwnershipEntry) -> Result<(), String> {
    validate_service(&entry.service)?;
    if entry.before.len() > MAX_DNS_SERVERS || entry.owned.len() > MAX_DNS_SERVERS {
        return Err("DNS server list is too large".into());
    }
    for value in entry.before.iter().chain(entry.owned.iter()) {
        validate_dns(value)?;
    }
    Ok(())
}

fn validate_journal(journal: &DnsOwnershipJournal) -> Result<(), String> {
    if journal.entries.len() > 64 {
        return Err("DNS ownership journal contains too many services".into());
    }
    for entry in &journal.entries {
        validate_entry(entry)?;
    }
    Ok(())
}

fn parse_legacy_origin(origin: &str) -> Result<Vec<String>, String> {
    if origin == "Empty" {
        return Ok(Vec::new());
    }
    let values = origin
        .split_whitespace()
        .map(str::to_string)
        .collect::<Vec<_>>();
    if values.is_empty() || values.len() > MAX_DNS_SERVERS {
        return Err("legacy originDNS value is invalid".into());
    }
    for value in &values {
        validate_dns(value)?;
    }
    Ok(values)
}

struct NetworkSetupDnsRunner {
    launcher: Arc<ProductionTunLauncher>,
}

impl NetworkSetupDnsRunner {
    async fn run(&self, args: Vec<String>) -> Result<String, String> {
        let output = tokio::process::Command::new("/usr/sbin/networksetup")
            .args(args)
            .output()
            .await
            .map_err(|error| format!("failed to execute networksetup: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "networksetup failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

impl DnsRunner for NetworkSetupDnsRunner {
    fn active_services<'a>(&'a self) -> DnsFuture<'a, Vec<String>> {
        Box::pin(async move {
            let output = self.run(vec!["-listnetworkserviceorder".into()]).await?;
            let mut services = Vec::new();
            let mut candidate = None;
            for line in output.lines() {
                let line = line.trim();
                if line.starts_with('(') && line.contains(')') && !line.starts_with("(Hardware") {
                    candidate = line.split_once(')').and_then(|(_, service)| {
                        let service = service.trim();
                        (!service.starts_with('*')).then(|| service.to_string())
                    });
                    continue;
                }
                if line.contains("Device:") {
                    if let Some(service) = candidate.take() {
                        if line
                            .split("Device:")
                            .nth(1)
                            .is_some_and(|device| !device.trim().is_empty())
                        {
                            validate_service(&service)?;
                            services.push(service);
                        }
                    }
                }
            }
            services.sort();
            services.dedup();
            Ok(services)
        })
    }

    fn get_servers<'a>(&'a self, service: &'a str) -> DnsFuture<'a, Vec<String>> {
        Box::pin(async move {
            validate_service(service)?;
            let output = self
                .run(vec!["-getdnsservers".into(), service.into()])
                .await?;
            if output
                .trim_start()
                .starts_with("There aren't any DNS Servers set on")
            {
                return Ok(Vec::new());
            }
            let servers = output
                .lines()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>();
            if servers.len() > MAX_DNS_SERVERS {
                return Err("network service has too many DNS servers".into());
            }
            for server in &servers {
                validate_dns(server)?;
            }
            Ok(servers)
        })
    }

    fn set_servers<'a>(&'a self, service: &'a str, servers: &'a [String]) -> DnsFuture<'a, ()> {
        Box::pin(async move {
            validate_service(service)?;
            if servers.len() > MAX_DNS_SERVERS {
                return Err("DNS server list is too large".into());
            }
            for server in servers {
                validate_dns(server)?;
            }
            self.launcher
                .set_dns(service.into(), servers.to_vec())
                .await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, sync::Mutex as StdMutex};

    struct FakeRunner {
        services: Vec<String>,
        servers: StdMutex<BTreeMap<String, Vec<String>>>,
        writes: StdMutex<Vec<(String, Vec<String>)>>,
        fail_service: StdMutex<Option<String>>,
    }

    impl FakeRunner {
        fn new(entries: &[(&str, &[&str])]) -> Arc<Self> {
            Self {
                services: entries
                    .iter()
                    .map(|(service, _)| (*service).into())
                    .collect(),
                servers: StdMutex::new(
                    entries
                        .iter()
                        .map(|(service, servers)| {
                            (
                                (*service).into(),
                                servers.iter().map(|value| (*value).into()).collect(),
                            )
                        })
                        .collect(),
                ),
                writes: StdMutex::new(Vec::new()),
                fail_service: StdMutex::new(None),
            }
            .into()
        }

        fn set_external(&self, service: &str, servers: &[&str]) {
            self.servers.lock().unwrap().insert(
                service.into(),
                servers.iter().map(|value| (*value).into()).collect(),
            );
        }
    }

    impl DnsRunner for FakeRunner {
        fn active_services<'a>(&'a self) -> DnsFuture<'a, Vec<String>> {
            Box::pin(async move { Ok(self.services.clone()) })
        }

        fn get_servers<'a>(&'a self, service: &'a str) -> DnsFuture<'a, Vec<String>> {
            Box::pin(async move {
                self.servers
                    .lock()
                    .unwrap()
                    .get(service)
                    .cloned()
                    .ok_or_else(|| "unknown fake service".into())
            })
        }

        fn set_servers<'a>(&'a self, service: &'a str, servers: &'a [String]) -> DnsFuture<'a, ()> {
            Box::pin(async move {
                if self.fail_service.lock().unwrap().as_deref() == Some(service) {
                    return Err("injected DNS write failure".into());
                }
                self.servers
                    .lock()
                    .unwrap()
                    .insert(service.into(), servers.to_vec());
                self.writes
                    .lock()
                    .unwrap()
                    .push((service.into(), servers.to_vec()));
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn apply_writes_public_dns_and_restore_returns_original_values() {
        let directory = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new(&[("Wi-Fi", &["192.168.1.1"]), ("USB 10/100/1000 LAN", &[])]);
        let state = DnsOwnershipState::new(directory.path().into(), runner.clone());

        state.reconcile(true).await.unwrap();
        assert_eq!(runner.get_servers("Wi-Fi").await.unwrap(), vec![PUBLIC_DNS]);
        assert!(directory.path().join(JOURNAL_FILE).is_file());
        state.reconcile(false).await.unwrap();
        assert_eq!(
            runner.get_servers("Wi-Fi").await.unwrap(),
            vec!["192.168.1.1"]
        );
        assert!(!directory.path().join(JOURNAL_FILE).exists());
    }

    #[tokio::test]
    async fn restore_preserves_external_changes() {
        let directory = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new(&[("Wi-Fi", &["192.168.1.1"])]);
        let state = DnsOwnershipState::new(directory.path().into(), runner.clone());

        state.reconcile(true).await.unwrap();
        runner.set_external("Wi-Fi", &["9.9.9.9"]);
        state.reconcile(false).await.unwrap();
        assert_eq!(runner.get_servers("Wi-Fi").await.unwrap(), vec!["9.9.9.9"]);
    }

    #[tokio::test]
    async fn interrupted_prewrite_journal_is_retryable() {
        let directory = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new(&[("Wi-Fi", &["192.168.1.1"])]);
        let state = DnsOwnershipState::new(directory.path().into(), runner.clone());
        state
            .write_journal(&DnsOwnershipJournal {
                entries: vec![DnsOwnershipEntry {
                    service: "Wi-Fi".into(),
                    before: vec!["192.168.1.1".into()],
                    owned: vec![PUBLIC_DNS.into()],
                }],
            })
            .unwrap();

        state.reconcile(true).await.unwrap();
        assert_eq!(runner.get_servers("Wi-Fi").await.unwrap(), vec![PUBLIC_DNS]);
        state.reconcile(false).await.unwrap();
        assert_eq!(
            runner.get_servers("Wi-Fi").await.unwrap(),
            vec!["192.168.1.1"]
        );
    }

    #[tokio::test]
    async fn legacy_origin_is_imported_only_when_one_service_still_owns_public_dns() {
        let directory = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new(&[("Wi-Fi", &[PUBLIC_DNS]), ("Ethernet", &[PUBLIC_DNS])]);
        let state = DnsOwnershipState::new(directory.path().into(), runner.clone());
        state
            .import_legacy_origin(Some("192.168.1.1"))
            .await
            .unwrap();
        assert!(!directory.path().join(JOURNAL_FILE).exists());

        runner.set_external("Ethernet", &["192.168.1.2"]);
        state
            .import_legacy_origin(Some("192.168.1.1"))
            .await
            .unwrap();
        assert!(directory.path().join(JOURNAL_FILE).is_file());
        state.restore().await.unwrap();
        assert_eq!(
            runner.get_servers("Wi-Fi").await.unwrap(),
            vec!["192.168.1.1"]
        );
    }

    #[tokio::test]
    async fn failed_write_rolls_back_and_keeps_no_stale_journal_when_certain() {
        let directory = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new(&[("Wi-Fi", &["192.168.1.1"]), ("Ethernet", &["10.0.0.1"])]);
        *runner.fail_service.lock().unwrap() = Some("Ethernet".into());
        let state = DnsOwnershipState::new(directory.path().into(), runner.clone());

        assert!(state.reconcile(true).await.is_err());
        assert_eq!(
            runner.get_servers("Wi-Fi").await.unwrap(),
            vec!["192.168.1.1"]
        );
        assert!(!directory.path().join(JOURNAL_FILE).exists());
    }

    #[test]
    fn dns_validation_rejects_non_literal_values_and_invalid_services() {
        assert!(validate_dns("https://dns.example").is_err());
        assert!(validate_service("*Disabled").is_err());
        assert!(validate_service("Wi-Fi\nother").is_err());
    }
}
