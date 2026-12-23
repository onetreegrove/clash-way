//! Select the lowest-cost active IPv4 default route other than our own.
//! GetBestInterface alone would report ClashWay while TUN is active.
use std::ptr;
use windows_sys::Win32::{
    NetworkManagement::{
        IpHelper::{
            FreeMibTable, GetIfEntry2, GetIpForwardTable2, GetIpInterfaceEntry, MIB_IF_ROW2,
            MIB_IPINTERFACE_ROW,
        },
        Ndis::IfOperStatusUp,
    },
    Networking::WinSock::AF_INET,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Uplink {
    pub name: String,
    index: u32,
    gateway: u32,
}

pub(super) fn current() -> Option<Uplink> {
    let mut table = ptr::null_mut();
    // SAFETY: Windows allocates a table of NumEntries rows. Each IP Helper
    // output is initialized and only copied values escape before FreeMibTable.
    unsafe {
        if GetIpForwardTable2(AF_INET, &mut table) != 0 || table.is_null() {
            return None;
        }
        let rows =
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        let best = rows
            .iter()
            .filter(|route| {
                route.DestinationPrefix.PrefixLength == 0
                    && route.ValidLifetime != 0
                    && !route.Loopback
            })
            .filter_map(|route| {
                let mut card = MIB_IF_ROW2 {
                    InterfaceIndex: route.InterfaceIndex,
                    ..Default::default()
                };
                if GetIfEntry2(&mut card) != 0 || card.OperStatus != IfOperStatusUp {
                    return None;
                }
                let end = card
                    .Alias
                    .iter()
                    .position(|v| *v == 0)
                    .unwrap_or(card.Alias.len());
                let name = String::from_utf16_lossy(&card.Alias[..end]);
                if name.is_empty() || name.eq_ignore_ascii_case("ClashWay") {
                    return None;
                }
                let mut ip = MIB_IPINTERFACE_ROW {
                    Family: AF_INET,
                    InterfaceIndex: route.InterfaceIndex,
                    ..Default::default()
                };
                if GetIpInterfaceEntry(&mut ip) != 0 {
                    return None;
                }
                let uplink = Uplink {
                    name,
                    index: route.InterfaceIndex,
                    gateway: route.NextHop.Ipv4.sin_addr.S_un.S_addr,
                };
                Some((route.Metric.saturating_add(ip.Metric), uplink))
            })
            .min_by_key(|(cost, u)| (*cost, u.index, u.gateway))
            .map(|(_, u)| u);
        FreeMibTable(table.cast());
        best
    }
}

#[derive(Default)]
pub(super) struct Change {
    candidate: Option<Uplink>,
}
impl Change {
    // A reconnect can briefly remove every default route. Keep the existing
    // session until the replacement is visible in two consecutive samples.
    pub fn stable(&mut self, bound: &Uplink, sample: Option<Uplink>) -> bool {
        let changed = sample.filter(|u| u != bound);
        let stable = changed.is_some() && self.candidate == changed;
        self.candidate = changed;
        stable
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ignores_transient_disconnects_and_detects_stable_changes() {
        let old = Uplink {
            name: "Ethernet".into(),
            index: 2,
            gateway: 1,
        };
        let new = Uplink {
            name: "Wi-Fi".into(),
            index: 9,
            gateway: 2,
        };
        let mut signal = Change::default();
        assert!(!signal.stable(&old, Some(new.clone())));
        assert!(!signal.stable(&old, None));
        assert!(!signal.stable(&old, Some(new.clone())));
        assert!(signal.stable(&old, Some(new.clone())));
        assert!(!signal.stable(&new, Some(new.clone())));
        let gateway = Uplink {
            gateway: 3,
            ..new.clone()
        };
        assert!(!signal.stable(&new, Some(gateway.clone())));
        assert!(signal.stable(&new, Some(gateway)));
    }
}
