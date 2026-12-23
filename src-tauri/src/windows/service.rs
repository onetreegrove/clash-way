//! Only the Service Control Manager can start the installed bridge. The UI
//! never sends configuration files, paths or credentials to a service.
use super::tun;
use serde_json::{json, Value};
use std::{net::UdpSocket, ptr, time::Duration};
use tokio::time::{sleep, timeout};
use windows_sys::Win32::{
    NetworkManagement::IpHelper::{GetBestInterface, GetIfEntry2, MIB_IF_ROW2},
    System::{Services::*, Threading::CREATE_NO_WINDOW},
};

pub const BRIDGE: &str = "x-clash-way-bridge";

struct Service(SC_HANDLE);
impl Drop for Service {
    fn drop(&mut self) {
        // SAFETY: this type owns a single non-null SCM handle.
        unsafe {
            CloseServiceHandle(self.0);
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

impl Service {
    fn open() -> Result<Self, String> {
        // SAFETY: local SCM, default database. The name is NUL-terminated
        // and remains valid until OpenServiceW returns.
        unsafe {
            let scm = OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT);
            if scm.is_null() {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let scm = Self(scm);
            let handle = OpenServiceW(
                scm.0,
                wide("ClashWayTun").as_ptr(),
                SERVICE_QUERY_STATUS | SERVICE_START | SERVICE_STOP,
            );
            if handle.is_null() {
                return Err(std::io::Error::last_os_error().to_string());
            }
            Ok(Self(handle))
        }
    }
    fn state(&self) -> Result<u32, String> {
        let mut status = SERVICE_STATUS::default();
        // SAFETY: the handle is live and status is writable.
        if unsafe { QueryServiceStatus(self.0, &mut status) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(status.dwCurrentState)
    }
}

pub fn available() -> bool {
    Service::open().is_ok()
}
pub fn running() -> bool {
    Service::open().and_then(|s| s.state()) == Ok(SERVICE_RUNNING)
}

#[derive(Clone)]
pub struct Bridge {
    interface: String,
    mixed: u16,
    dns: u16,
}

fn mixed(config: &Value) -> Result<u16, String> {
    config["mixed-port"]
        .as_u64()
        .and_then(|x| u16::try_from(x).ok())
        .filter(|x| *x > 0)
        .ok_or_else(|| "Enable the mixed port before using the TUN service.".into())
}

impl Bridge {
    pub fn new(config: &Value) -> Result<Self, String> {
        // Capture the real uplink before the service takes the default route.
        // User Mihomo must bind outbound sockets there to avoid routing loops.
        let mut row = MIB_IF_ROW2::default();
        // SAFETY: both calls receive writable fields of a zero-initialized row.
        unsafe {
            if GetBestInterface(
                u32::from_ne_bytes([203, 0, 113, 254]),
                &mut row.InterfaceIndex,
            ) != 0
                || GetIfEntry2(&mut row) != 0
            {
                return Err("Cannot identify the Windows uplink.".into());
            }
        }
        let end = row
            .Alias
            .iter()
            .position(|v| *v == 0)
            .unwrap_or(row.Alias.len());
        let interface = String::from_utf16_lossy(&row.Alias[..end]);
        if interface.is_empty() || interface == "ClashWay" {
            return Err("Cannot use the TUN adapter as the uplink.".into());
        }
        let dns = UdpSocket::bind("127.0.0.1:0")
            .and_then(|s| s.local_addr())
            .map_err(|error| error.to_string())?
            .port();
        Ok(Self {
            interface,
            mixed: mixed(config)?,
            dns,
        })
    }

    pub fn apply(&self, config: &mut Value) -> Result<(), String> {
        if mixed(config)? != self.mixed {
            return Err("Disable TUN before changing the mixed port.".into());
        }
        if config["authentication"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
            && !config["skip-auth-prefixes"]
                .as_array()
                .is_some_and(|prefixes| prefixes.iter().any(|p| p == "127.0.0.1/32"))
        {
            return Err("The TUN service requires loopback access to the mixed port.".into());
        }
        config[BRIDGE] = json!({"dnsPort":self.dns,"originalListen":config["dns"]["listen"],"originalInterface":config["interface-name"]});
        config["dns"]["listen"] = json!(format!("127.0.0.1:{}", self.dns));
        config["interface-name"] = json!(self.interface);
        Ok(())
    }
}

pub fn restore(config: &mut Value) {
    if let Some(meta) = config.as_object_mut().and_then(|c| c.remove(BRIDGE)) {
        for (target, key, old) in [
            (false, "interface-name", "originalInterface"),
            (true, "listen", "originalListen"),
        ] {
            let object = if target {
                &mut config["dns"]
            } else {
                &mut *config
            };
            if let Some(fields) = object.as_object_mut() {
                if meta[old].is_null() {
                    fields.remove(key);
                } else {
                    fields.insert(key.into(), meta[old].clone());
                }
            }
        }
    }
}

fn request_start(pid: u32, port: u16, dns: u16) -> Result<(), String> {
    let service = Service::open()?;
    let mut args = vec![
        wide(&pid.to_string()),
        wide(&port.to_string()),
        wide(&dns.to_string()),
    ];
    if cfg!(test) {
        args.push(wide("scoped"));
    }
    let pointers: Vec<_> = args.iter().map(|s| s.as_ptr()).collect();
    // SAFETY: all strings and pointers live until this synchronous call returns.
    if unsafe { StartServiceW(service.0, pointers.len() as u32, pointers.as_ptr()) } == 0 {
        return Err(format!(
            "Cannot start Clash Way TUN: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

pub async fn start(config: &Value, pid: u32) -> Result<(), String> {
    let port = mixed(config)?;
    let dns = config[BRIDGE]["dnsPort"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .ok_or("Missing bridge DNS port")?;
    tokio::task::spawn_blocking(move || request_start(pid, port, dns))
        .await
        .map_err(|e| e.to_string())??;
    let ready = timeout(Duration::from_secs(45), async {
        loop {
            let state = Service::open()?.state()?;
            match state {
                SERVICE_RUNNING if tun::routed() => return Ok(()),
                SERVICE_RUNNING | SERVICE_START_PENDING => sleep(Duration::from_millis(250)).await,
                _ => {
                    return Err(
                        "The TUN service rejected the user core or failed to start.".to_string()
                    )
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| Err("Windows TUN did not acquire its route.".into()));
    if ready.is_err() {
        stop().await;
    }
    ready
}

pub async fn stop() {
    // Only called for the session that started the service. Even if SCM
    // control fails, the service watches the owning user core for exit.
    let _ = tokio::task::spawn_blocking(|| {
        if let Ok(service) = Service::open() {
            let mut status = SERVICE_STATUS::default();
            // SAFETY: valid service handle and writable output.
            unsafe {
                ControlService(service.0, SERVICE_CONTROL_STOP, &mut status);
            }
        }
    })
    .await;
    // SERVICE_STOP_PENDING is not a completed stop. Wait for both SCM and
    // IP Helper so that an immediately following restart can reuse the alias.
    for _ in 0..100 {
        let stopped = Service::open().and_then(|s| s.state()) == Ok(SERVICE_STOPPED);
        if stopped && !tun::adapter_exists() {
            return;
        }
        sleep(Duration::from_millis(100)).await;
    }
}

pub async fn manage(install: bool) -> Result<(), String> {
    let path = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("ClashWayTun.exe");
    let status = tokio::process::Command::new(path)
        .arg(if install { "install" } else { "remove" })
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .await
        .map_err(|e| format!("Cannot run the TUN installer: {e}"))?;
    if status.code() == Some(1223) {
        return Err("Windows authorization cancelled.".into());
    }
    if !status.success() || available() != install {
        return Err(format!("Windows TUN service setup failed ({status}). Check the service installation and account permissions."));
    }
    Ok(())
}
