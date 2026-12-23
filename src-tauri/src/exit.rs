#[cfg(target_os = "macos")]
use crate::tun::{
    client::ProductionTunLauncher, commands::TunCommandState, dns::DnsOwnershipState,
};
use crate::{core::CoreState, sys::SystemProxyState};
use futures_util::future::{BoxFuture, FutureExt, Shared};
use std::{
    sync::{
        atomic::{AtomicU8, Ordering},
        Mutex,
    },
    time::Duration,
};
use tauri::{AppHandle, Manager};

const SOFT_WARNING: Duration = Duration::from_secs(20);
const HARD_DEADLINE: Duration = Duration::from_secs(30);

type CleanupFuture = Shared<BoxFuture<'static, Result<(), String>>>;

pub(crate) struct ExitCoordinator {
    state: AtomicU8,
    cleanup: Mutex<Option<CleanupFuture>>,
}

impl ExitCoordinator {
    pub(crate) fn new() -> Self {
        Self {
            state: AtomicU8::new(0),
            cleanup: Mutex::new(None),
        }
    }

    pub(crate) fn cleanup_finished(&self) -> bool {
        self.state.load(Ordering::SeqCst) == 2
    }

    pub(crate) fn start(&self, app: &AppHandle) -> Option<CleanupFuture> {
        if self
            .state
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return None;
        }
        let future = cleanup(app.clone()).boxed().shared();
        match self.cleanup.lock() {
            Ok(mut slot) => *slot = Some(future.clone()),
            Err(_) => log::error!("exit coordinator cleanup future lock was poisoned"),
        }
        Some(future)
    }

    pub(crate) async fn run(&self, app: AppHandle, code: i32, cleanup: CleanupFuture) {
        let warning = tokio::spawn(async move {
            tokio::time::sleep(SOFT_WARNING).await;
            log::warn!(
                "application shutdown cleanup is still running after {} seconds",
                SOFT_WARNING.as_secs()
            );
        });
        let result = tokio::time::timeout(HARD_DEADLINE, cleanup).await;
        #[cfg(windows)]
        crate::windows::update::finish(&app, matches!(&result, Ok(Ok(()))));
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                log::error!("application shutdown cleanup completed with errors: {error}")
            }
            Err(_) => {
                log::error!("application shutdown cleanup exceeded {} second deadline; forcing supervisor shutdown", HARD_DEADLINE.as_secs());
                #[cfg(target_os = "macos")]
                let launcher = app
                    .state::<std::sync::Arc<ProductionTunLauncher>>()
                    .inner()
                    .clone();
                #[cfg(target_os = "macos")]
                if let Err(error) =
                    tokio::time::timeout(Duration::from_secs(2), launcher.shutdown()).await
                {
                    log::error!("forced TUN supervisor shutdown timed out: {error}");
                }
            }
        }
        warning.abort();
        self.state.store(2, Ordering::SeqCst);
        app.exit(code);
    }
}

async fn cleanup(app: AppHandle) -> Result<(), String> {
    let core = app.state::<CoreState>();
    #[cfg(target_os = "macos")]
    let tun = app.state::<TunCommandState>();
    let proxy = app.state::<SystemProxyState>();
    #[cfg(target_os = "macos")]
    let dns = app.state::<DnsOwnershipState>();
    #[cfg(target_os = "macos")]
    let launcher = app.state::<std::sync::Arc<ProductionTunLauncher>>();

    core.begin_shutdown();
    #[cfg(target_os = "macos")]
    tun.begin_shutdown();
    proxy.begin_shutdown();
    app.state::<crate::substore::Service>().stop().await;
    let mut errors = Vec::new();

    if let Err(error) = proxy.shutdown_session().await {
        errors.push(format!("system proxy shutdown failed: {}", error.message));
    }
    if let Err(error) = core.shutdown_operation().await {
        errors.push(format!("Core stop failed: {error}"));
    }
    #[cfg(target_os = "macos")]
    if let Err(error) = dns.restore().await {
        errors.push(format!("owned DNS restore failed: {error}"));
    }
    #[cfg(target_os = "macos")]
    if let Err(error) = launcher.shutdown().await {
        errors.push(format!("TUN supervisor shutdown failed: {error}"));
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}
