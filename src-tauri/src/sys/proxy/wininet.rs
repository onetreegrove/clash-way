//! One WinINet transaction for the current user's LAN connection. Keep the
//! original strings intact, including per-protocol servers and disabled PACs.
use super::*;
use std::{
    fs,
    io::{self, Read},
    os::windows::{fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    ptr,
};
use windows_sys::Win32::{Foundation::GlobalFree, Networking::WinInet::*};

const SERVICE: &str = "Windows LAN";

pub(super) fn default_bypass() -> Vec<String> {
    let mut values = vec![
        "localhost".into(),
        "127.*".into(),
        "192.168.*".into(),
        "10.*".into(),
    ];
    values.extend((16..=31).map(|n| format!("172.{n}.*")));
    values.push("<local>".into());
    values
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Settings {
    flags: u32,
    server: String,
    bypass: String,
    pac: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Mutation {
    before: Settings,
    after: Settings,
    #[serde(skip)]
    inverse: bool,
}

fn options(flags: u32) -> [INTERNET_PER_CONN_OPTIONW; 4] {
    [
        flags,
        INTERNET_PER_CONN_PROXY_SERVER,
        INTERNET_PER_CONN_PROXY_BYPASS,
        INTERNET_PER_CONN_AUTOCONFIG_URL,
    ]
    .map(|option| INTERNET_PER_CONN_OPTIONW {
        dwOption: option,
        ..Default::default()
    })
}

fn list(options: &mut [INTERNET_PER_CONN_OPTIONW]) -> INTERNET_PER_CONN_OPTION_LISTW {
    INTERNET_PER_CONN_OPTION_LISTW {
        dwSize: size_of::<INTERNET_PER_CONN_OPTION_LISTW>() as u32,
        dwOptionCount: options.len() as u32,
        pOptions: options.as_mut_ptr(),
        ..Default::default()
    }
}

fn read() -> Result<Settings, String> {
    let mut opts = options(INTERNET_PER_CONN_FLAGS_UI);
    let mut data = list(&mut opts);
    let mut len = data.dwSize;
    // SAFETY: WinINet fills the live option array. String options are
    // NUL-terminated, allocated by WinINet and released once with GlobalFree.
    unsafe {
        let ok = InternetQueryOptionW(
            ptr::null(),
            INTERNET_OPTION_PER_CONNECTION_OPTION,
            (&raw mut data).cast(),
            &mut len,
        );
        if ok == 0 {
            return Err(format!(
                "Read Windows proxy: {}",
                io::Error::last_os_error()
            ));
        }
        let [server, bypass, pac] = [1, 2, 3].map(|i| {
            let value = opts[i].Value.pszValue;
            if value.is_null() {
                return Ok(String::new());
            }
            let mut n = 0;
            while *value.add(n) != 0 {
                n += 1;
            }
            let result = String::from_utf16(std::slice::from_raw_parts(value, n))
                .map_err(|_| "Invalid UTF-16 in Windows proxy settings".to_string());
            GlobalFree(value.cast());
            result
        });
        Ok(Settings {
            flags: opts[0].Value.dwValue,
            server: server?,
            bypass: bypass?,
            pac: pac?,
        })
    }
}

fn write(settings: &Settings) -> Result<(), String> {
    let mut opts = options(INTERNET_PER_CONN_FLAGS);
    opts[0].Value.dwValue = settings.flags;
    let mut strings = [&settings.server, &settings.bypass, &settings.pac]
        .map(|value| value.encode_utf16().chain([0]).collect::<Vec<_>>());
    for (opt, value) in opts[1..].iter_mut().zip(&mut strings) {
        opt.Value.pszValue = value.as_mut_ptr();
    }
    let data = list(&mut opts);
    // SAFETY: all option buffers remain allocated until the call returns.
    unsafe {
        if InternetSetOptionW(
            ptr::null(),
            INTERNET_OPTION_PER_CONNECTION_OPTION,
            (&raw const data).cast(),
            data.dwSize,
        ) == 0
        {
            return Err(format!("Set Windows proxy: {}", io::Error::last_os_error()));
        }
        for option in [INTERNET_OPTION_SETTINGS_CHANGED, INTERNET_OPTION_REFRESH] {
            if InternetSetOptionW(ptr::null(), option, ptr::null(), 0) == 0 {
                log::warn!(
                    "Windows proxy notification failed: {}",
                    io::Error::last_os_error()
                );
            }
        }
    }
    if read()? != *settings {
        return Err("Windows did not retain the requested proxy settings".into());
    }
    Ok(())
}

// WinINet accepts a host, not a URL, a host:port pair or a protocol list.
fn endpoint_host(host: &str) -> Result<String, String> {
    let invalid = "Expected a proxy hostname or IP address";
    let address = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = address.parse::<std::net::Ipv6Addr>() {
        return Ok(format!("[{ip}]"));
    }
    if host.parse::<std::net::Ipv4Addr>().is_ok() {
        return Ok(host.to_owned());
    }
    let name = host.strip_suffix('.').unwrap_or(host);
    if name.len() > 253
        || name.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        || name.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
    {
        return Err(invalid.into());
    }
    Ok(host.to_owned())
}

// Validate the draft without starting PAC, inspecting network services or
// requiring a running core. Disabling an existing proxy bypasses this path.
pub(super) fn validate_settings(
    mut settings: SystemProxyConfig,
) -> Result<SystemProxyConfig, String> {
    let host = settings.host.as_deref().unwrap_or_default().trim();
    let host = if host.is_empty() {
        DEFAULT_PROXY_HOST
    } else {
        host
    };
    endpoint_host(host)?;
    settings.host = Some(host.to_owned());
    let mode = settings.mode.as_deref().unwrap_or("manual");
    if !matches!(mode, "manual" | "auto") {
        return Err("Unsupported system proxy mode".into());
    }
    settings.mode = Some(mode.to_owned());
    let mut seen = std::collections::HashSet::new();
    let mut bypass = Vec::new();
    for item in settings.bypass.unwrap_or_else(default_bypass) {
        if item.contains(';') || item.chars().any(char::is_control) {
            return Err("Enter one bypass address per line without semicolons".into());
        }
        let entry = item.trim();
        if !entry.is_empty() && seen.insert(entry.to_ascii_lowercase()) {
            bypass.push(entry.to_owned());
        }
    }
    settings.bypass = Some(bypass);
    if !settings.enable && settings.mode.as_deref() == Some("auto") {
        validate_pac_script(settings.pac_script.as_deref().unwrap_or(DEFAULT_PAC_SCRIPT))?;
    }
    Ok(settings)
}

impl Settings {
    fn target(&self, config: &ResolvedProxyConfig) -> Result<Self, String> {
        let mut next = self.clone();
        match config.mode {
            ProxyMode::Manual => {
                let host = endpoint_host(&config.host)?;
                next.flags = PROXY_TYPE_DIRECT | PROXY_TYPE_PROXY;
                next.server = format!("{}:{}", host, config.port);
                next.bypass = config.bypass.join(";");
            }
            ProxyMode::Auto => {
                next.flags = PROXY_TYPE_DIRECT | PROXY_TYPE_AUTO_PROXY_URL;
                next.pac = config.pac_url.clone().ok_or("Missing PAC URL")?;
            }
        }
        Ok(next)
    }

    fn snapshot(&self) -> SystemProxyActualSnapshot {
        let (host, port) = self.server.rsplit_once(':').unwrap_or((&self.server, ""));
        let endpoint = ProxyEndpoint {
            enabled: self.flags & PROXY_TYPE_PROXY != 0,
            host: host.into(),
            port: port.parse().unwrap_or_default(),
        };
        SystemProxyActualSnapshot {
            services: vec![SystemProxyServiceSnapshot {
                service: SERVICE.into(),
                web_proxy: endpoint.clone(),
                secure_web_proxy: endpoint,
                socks_proxy: ProxyEndpoint {
                    enabled: false,
                    host: String::new(),
                    port: 0,
                },
                auto_proxy: AutoProxyEndpoint {
                    enabled: self.flags & PROXY_TYPE_AUTO_PROXY_URL != 0,
                    url: self.pac.clone(),
                },
                bypass: self
                    .bypass
                    .split(';')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect(),
            }],
        }
    }
}

impl Mutation {
    fn restored(&self, current: &Settings) -> Settings {
        // Another application may have taken over while we were active.
        let mut result = current.clone();
        let same_endpoint = if self.after.flags & PROXY_TYPE_PROXY != 0 {
            current.server == self.after.server
        } else {
            current.pac == self.after.pac
        };
        if current.flags == self.after.flags && same_endpoint {
            result.flags = self.before.flags;
            if current.server == self.after.server {
                result.server.clone_from(&self.before.server);
            }
            if current.pac == self.after.pac {
                result.pac.clone_from(&self.before.pac);
            }
        }
        if current.bypass == self.after.bypass {
            result.bypass.clone_from(&self.before.bypass);
        }
        result
    }
}

pub(crate) const PROXY_WATCH_ARG: &str = "--watch-system-proxy";

// The GUI keeps an exclusive handle throughout its lifetime. After a crash
// either the watcher or a fast relaunch can recover, but never both at once.
pub(super) struct Recovery {
    path: PathBuf,
    _lock: fs::File,
    watcher: StdMutex<Option<Child>>,
}

impl Recovery {
    fn acquire(root: &Path) -> Result<Self, String> {
        fs::create_dir_all(root).map_err(|e| e.to_string())?;
        let lock = root.join(".windows-proxy.lock");
        let mut retries = 50;
        let lock = loop {
            match fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .share_mode(0)
                .open(&lock)
            {
                Ok(file) => break file,
                Err(e) if e.raw_os_error() == Some(32) && retries > 0 => {
                    retries -= 1;
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(format!("Cannot lock Windows proxy recovery: {e}")),
            }
        };
        let path = root.join(".windows-proxy-session.json");
        match fs::read(&path) {
            Ok(bytes) => {
                let prior: Mutation = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                let current = read()?;
                let restored = prior.restored(&current);
                if restored != current {
                    write(&restored)?;
                }
                fs::remove_file(&path).map_err(|e| e.to_string())?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.to_string()),
        }
        Ok(Self {
            path,
            _lock: lock,
            watcher: StdMutex::new(None),
        })
    }
}

// This ordinary user process has no UI, network listener or persistent startup
// entry. Its private stdin pipe reaches EOF even if the GUI is terminated.
pub(crate) fn watch_proxy_owner() -> Result<(), String> {
    let mut byte = [0];
    if io::stdin().read(&mut byte).map_err(|e| e.to_string())? != 0 {
        return Err("Unexpected proxy watcher input".into());
    }
    let root = dirs::data_dir()
        .ok_or("Missing application data directory")?
        .join("com.clash-way.app");
    if root.join(".windows-proxy-session.json").exists() {
        Recovery::acquire(&root)?;
    }
    Ok(())
}

impl SystemProxyState {
    pub(crate) fn recover_windows_proxy(&self, root: &Path) -> Result<(), String> {
        self.recovery
            .set(Recovery::acquire(root)?)
            .map_err(|_| "Already initialized".into())
    }

    fn recovery(&self) -> Result<&Recovery, String> {
        self.recovery
            .get()
            .ok_or_else(|| "Proxy recovery not initialized".into())
    }

    pub(super) fn ensure_watcher(&self) -> Result<(), String> {
        let mut slot = self.recovery()?.watcher.lock().map_err(|e| e.to_string())?;
        if let Some(child) = slot.as_mut() {
            if child.try_wait().map_err(|e| e.to_string())?.is_none() {
                return Ok(());
            }
        }
        let child = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
            .arg(PROXY_WATCH_ARG)
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Cannot start system proxy recovery: {e}"))?;
        *slot = Some(child);
        Ok(())
    }

    fn remember(&self, change: &Mutation) -> Result<(), String> {
        crate::profiles::atomic_write(
            &self.recovery()?.path,
            &serde_json::to_vec(change).map_err(|e| e.to_string())?,
        )
    }

    pub(super) async fn list_services(&self) -> Result<Vec<String>, String> {
        Ok(vec![SERVICE.into()])
    }

    pub(super) async fn actual_snapshot(&self) -> Result<SystemProxyActualSnapshot, String> {
        Ok(read()?.snapshot())
    }

    pub(super) async fn apply_resolved(
        &self,
        config: &ResolvedProxyConfig,
        journal: &mut Vec<Mutation>,
    ) -> Result<(), String> {
        let before = read()?;
        let after = before.target(config)?;
        let change = Mutation {
            before,
            after,
            inverse: false,
        };
        self.remember(&change)?;
        journal.push(change.clone());
        write(&change.after)
    }

    pub(super) async fn rollback_mutation(
        &self,
        change: &Mutation,
    ) -> Result<Option<Mutation>, String> {
        let current = read()?;
        let restored = change.restored(&current);
        let inverse = Mutation {
            before: current.clone(),
            after: restored.clone(),
            inverse: !change.inverse,
        };
        // A failed mode switch or preference write rolls back the disable
        // too. Reinstate the previous crash recovery record before re-enabling.
        if current != restored {
            if change.inverse {
                self.remember(&inverse)?;
            }
            write(&restored)?;
        }
        if !change.inverse {
            if let Err(e) = fs::remove_file(&self.recovery()?.path) {
                if e.kind() != io::ErrorKind::NotFound {
                    return Err(e.to_string());
                }
            }
        }
        Ok((current != restored).then_some(inverse))
    }

    pub(super) async fn reapply_reverted_ownership(
        &self,
        ownership: &[Mutation],
        journal: &mut Vec<Mutation>,
    ) -> Result<(), String> {
        for change in ownership {
            if read()? == change.before {
                self.remember(change)?;
                journal.push(change.clone());
                write(&change.after)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(mode: &str) -> SystemProxyConfig {
        serde_json::from_value(json!({"enable":true,"mode":mode})).unwrap()
    }

    #[test]
    fn windows_native_proxy_snapshot_reads_lan_settings() {
        let settings = read().expect("query current user's WinINet LAN settings");
        let snapshot = settings.snapshot();
        assert_eq!(snapshot.services.len(), 1);
        let lan = &snapshot.services[0];
        assert_eq!(lan.service, SERVICE);
        assert_eq!(
            lan.web_proxy.enabled,
            settings.flags & PROXY_TYPE_PROXY != 0
        );
        assert_eq!(
            lan.auto_proxy.enabled,
            settings.flags & PROXY_TYPE_AUTO_PROXY_URL != 0
        );
    }

    #[tokio::test]
    async fn windows_restore_preserves_per_protocol_servers_and_external_edits() {
        let before = Settings {
            flags: PROXY_TYPE_DIRECT | PROXY_TYPE_AUTO_DETECT,
            server: "http=old:80;https=secure:443".into(),
            bypass: "*.corp;<local>".into(),
            pac: "https://example.org/old.pac".into(),
        };
        let proxy = SystemProxyState::new();
        let config = proxy.resolve(request("manual"), 7890).await.unwrap();
        let after = before.target(&config).unwrap();
        assert_eq!(after.server, "127.0.0.1:7890");
        assert!(after.bypass.contains("172.31.*;<local>"));
        let change = Mutation {
            before: before.clone(),
            after: after.clone(),
            inverse: false,
        };
        assert_eq!(change.restored(&after), before);
        let mut external = after;
        external.server = "newproxy:8000".into();
        external.bypass = "external".into();
        assert_eq!(change.restored(&external), external);
        let mut pac = proxy.resolve(request("auto"), 7890).await.unwrap();
        pac.pac_url = Some("http://127.0.0.1:12345/pac".into());
        let auto = before.target(&pac).unwrap();
        assert_eq!(auto.server, before.server);
        assert_eq!(auto.flags, PROXY_TYPE_DIRECT | PROXY_TYPE_AUTO_PROXY_URL);
        assert_eq!(auto.pac, "http://127.0.0.1:12345/pac");
    }

    // Only the disposable GitHub-hosted runner opts in to changing real LAN settings.
    #[tokio::test]
    #[ignore = "requires a disposable Windows user"]
    async fn windows_native_proxy_roundtrip() {
        assert_eq!(
            std::env::var("RUNNER_ENVIRONMENT").as_deref(),
            Ok("github-hosted")
        );
        struct Reset(Settings);
        impl Drop for Reset {
            fn drop(&mut self) {
                let _ = write(&self.0);
            }
        }
        let original = Reset(read().unwrap());
        let root = tempfile::tempdir().unwrap();
        let proxy = SystemProxyState::new();
        proxy.recover_windows_proxy(root.path()).unwrap();
        proxy
            .apply_and_persist(request("manual"), 7890, || Ok(Value::Null))
            .await
            .unwrap();
        let manual = read().unwrap();
        assert_eq!(manual.server, "127.0.0.1:7890");
        assert!(proxy
            .apply_and_persist(request("auto"), 7890, || Err("persistence failed".into()))
            .await
            .is_err());
        assert_eq!(read().unwrap(), manual);
        let (state, _) = proxy
            .apply_and_persist(request("auto"), 7890, || Ok(Value::Null))
            .await
            .unwrap();
        assert_eq!(
            read().unwrap().pac,
            format!("http://127.0.0.1:{}/pac", state.pac_port.unwrap())
        );
        proxy.shutdown_session().await.unwrap();
        drop(proxy);
        assert_eq!(read().unwrap(), original.0);
        assert!(!root.path().join(".windows-proxy-session.json").exists());

        // Simulate termination without shutdown, then recover on the next launch.
        let abandoned = SystemProxyState::new();
        abandoned.recover_windows_proxy(root.path()).unwrap();
        abandoned
            .apply_and_persist(request("manual"), 7890, || Ok(Value::Null))
            .await
            .unwrap();
        drop(abandoned);
        SystemProxyState::new()
            .recover_windows_proxy(root.path())
            .unwrap();
        assert_eq!(read().unwrap(), original.0);
    }
}
