use crate::profiles::{atomic_write, ProfileState};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub stack: String,
    pub mtu: u16,
    pub strict_route: bool,
    pub dns_hijack: bool,
    pub route_exclude_address: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            stack: "mixed".into(),
            mtu: 1500,
            strict_route: false,
            dns_hijack: true,
            route_exclude_address: Vec::new(),
        }
    }
}

impl Settings {
    pub(super) fn validate(&self) -> Result<(), String> {
        if !matches!(self.stack.as_str(), "system" | "mixed" | "gvisor")
            || !(1280..=9000).contains(&self.mtu)
        {
            return Err("Invalid Windows TUN stack or MTU (1280–9000)".into());
        }
        if self.route_exclude_address.len() > 32 {
            return Err("At most 32 excluded networks are supported.".into());
        }
        for cidr in &self.route_exclude_address {
            let invalid = "Use an IPv4 or IPv6 network in CIDR notation, excluding /0.";
            let (address, bits) = cidr.split_once('/').ok_or(invalid)?;
            let ip = address.parse::<IpAddr>().map_err(|_| invalid)?;
            let length = bits.parse::<u8>().map_err(|_| invalid)?;
            if length == 0
                || length > if ip.is_ipv4() { 32 } else { 128 }
                || length.to_string() != bits
            {
                return Err(invalid.into());
            }
            if let IpAddr::V4(address) = ip {
                let mask = u32::MAX << (32 - length);
                if u32::from(address) & mask == u32::from_be_bytes([203, 0, 113, 254]) & mask {
                    return Err("203.0.113.254 is reserved for local TUN route checks.".into());
                }
            }
        }
        Ok(())
    }
}

// Separate from subscriptions, backups and general config patches. Only an
// explicit Windows TUN command can request automatic activation on startup.
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Preferences {
    pub enabled: bool,
    pub settings: Settings,
}
pub(super) enum StoredPreferences {
    Valid(Preferences),
    Damaged(Vec<u8>),
}

impl Preferences {
    // Only decode/validation failures are repairable. Never replace an unreadable file.
    pub fn inspect(profiles: &ProfileState) -> Result<StoredPreferences, String> {
        let bytes = match std::fs::read(profiles.windows_tun_path()) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(StoredPreferences::Valid(Self::default()));
            }
            Err(e) => return Err(e.to_string()),
        };
        match serde_json::from_slice::<Self>(&bytes) {
            Ok(prefs) if prefs.settings.validate().is_ok() => Ok(StoredPreferences::Valid(prefs)),
            _ => Ok(StoredPreferences::Damaged(bytes)),
        }
    }

    pub fn read(profiles: &ProfileState) -> Result<Self, String> {
        match Self::inspect(profiles)? {
            StoredPreferences::Valid(prefs) => Ok(prefs),
            StoredPreferences::Damaged(_) => {
                Err("Repair the damaged Windows TUN settings first.".into())
            }
        }
    }

    pub fn backup_damaged(profiles: &ProfileState, bytes: &[u8]) -> Result<(), String> {
        use std::{fs::OpenOptions, io::Write, time::SystemTime};
        let stamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let path = profiles
            .windows_tun_path()
            .with_file_name(format!("windows-tun.{stamp}.invalid.json"));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| format!("Could not back up Windows TUN settings: {e}"))?;
        file.write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| format!("Could not back up Windows TUN settings: {e}"))
    }

    pub fn save(&self, profiles: &ProfileState) -> Result<(), String> {
        self.settings.validate()?;
        atomic_write(
            &profiles.windows_tun_path(),
            &serde_json::to_vec(self).map_err(|e| e.to_string())?,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_tun_options_never_replace_valid_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let profiles = ProfileState::new(dir.path().to_path_buf());
        let mut prefs = Preferences::default();
        prefs.save(&profiles).unwrap();
        prefs.settings.mtu = 100;
        assert!(prefs.save(&profiles).is_err());
        prefs.settings.mtu = 1500;
        prefs.settings.route_exclude_address = vec!["0.0.0.0/0".into()];
        assert!(prefs.save(&profiles).is_err());
        assert_eq!(
            Preferences::read(&profiles).unwrap().settings,
            Settings::default()
        );
    }
}
