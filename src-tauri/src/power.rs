//! macOS workspace power notifications and the asynchronous TUN reconcile loop.
//!
//! Objective-C callbacks only enqueue a small, typed event. All application state
//! access stays on the Tokio side where the existing TUN transition lock can
//! serialize it with renderer commands.

use crate::{
    config::ConfigState,
    core::CoreState,
    profiles::ProfileState,
    tun::{
        commands::{settle_dns_reconcile, TunCommandState},
        dns::DnsOwnershipState,
    },
};
use block2::RcBlock;
use objc2_app_kit::{
    NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceWillSleepNotification,
};
use objc2_foundation::NSNotification;
use std::ptr::NonNull;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::mpsc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SystemPowerEvent {
    WillSleep,
    DidWake,
}

pub(crate) fn start_power_notifications(app: AppHandle) {
    let (sender, mut receiver) = mpsc::unbounded_channel::<SystemPowerEvent>();
    register_workspace_notifications(sender);

    tauri::async_runtime::spawn(async move {
        while let Some(mut event) = receiver.recv().await {
            if matches!(event, SystemPowerEvent::DidWake) {
                // Duplicate wakes are idempotent. Preserve a queued WillSleep so
                // the next iteration records the pre-sleep running intent before
                // processing the subsequent wake.
                while let Ok(next) = receiver.try_recv() {
                    if matches!(next, SystemPowerEvent::WillSleep) {
                        event = next;
                        break;
                    }
                    event = next;
                }
            }
            let state = app.state::<TunCommandState>();
            let config = app.state::<ConfigState>();
            let profiles = app.state::<ProfileState>();
            let core = app.state::<CoreState>();
            let dns = app.state::<DnsOwnershipState>();
            let tun_result = state
                .reconcile_after_power_event(event, &config, &profiles, &core)
                .await;
            let result = settle_dns_reconcile(&state, &config, &core, &dns, tun_result).await;
            match result {
                Ok(snapshot) => {
                    let _ = app.emit("tun://state-changed", snapshot);
                }
                Err(error) => {
                    let _ = app.emit("tun://state-error", error);
                }
            }
        }
    });
}

fn register_workspace_notifications(sender: mpsc::UnboundedSender<SystemPowerEvent>) {
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let sleep_sender = sender.clone();
    let sleep_block = RcBlock::new(move |_notification: NonNull<NSNotification>| {
        let _ = sleep_sender.send(SystemPowerEvent::WillSleep);
    });
    let wake_block = RcBlock::new(move |_notification: NonNull<NSNotification>| {
        let _ = sender.send(SystemPowerEvent::DidWake);
    });

    // The notification tokens are intentionally retained for the process lifetime.
    // Tauri owns the application lifetime, and removing them during shutdown can
    // race with AppKit's notification delivery thread.
    let sleep_token = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceWillSleepNotification),
            None,
            None,
            &sleep_block,
        )
    };
    let wake_token = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceDidWakeNotification),
            None,
            None,
            &wake_block,
        )
    };
    std::mem::forget(sleep_token);
    std::mem::forget(wake_token);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_events_are_typed_and_ordered() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        sender.send(SystemPowerEvent::WillSleep).unwrap();
        sender.send(SystemPowerEvent::DidWake).unwrap();
        assert_eq!(receiver.try_recv().unwrap(), SystemPowerEvent::WillSleep);
        assert_eq!(receiver.try_recv().unwrap(), SystemPowerEvent::DidWake);
    }
}
