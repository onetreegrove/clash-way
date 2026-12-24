use super::*;
use crate::core::{ApplyRuntimeBeginError, ApplyRuntimeTransaction, CoreState, CoreStatus};
use crate::profiles::ProfileState;

// All three entry points hold the profile lifecycle lock through publication.
// Persist only after Mihomo has accepted the candidate. A stopped core stays stopped.
async fn commit_candidate(
    core: &CoreState,
    candidate: Value,
    persist: impl FnOnce() -> Result<Value, String>,
) -> Result<Value, String> {
    commit_with_policy(core, candidate, None, persist).await
}

// A subscription refresh follows the user's profile restart/connection policy.
// Other settings retain the existing runtime-apply policy.
pub(crate) async fn commit_with_policy(
    core: &CoreState,
    candidate: Value,
    profile_preferences: Option<&Value>,
    persist: impl FnOnce() -> Result<Value, String>,
) -> Result<Value, String> {
    if core.is_closing() {
        return Err("The application is closing".into());
    }
    match core.transaction_snapshot().await?.status {
        CoreStatus::Stopped | CoreStatus::Failed => {
            let staged = core.stage_runtime_config(candidate).await?;
            core.discard_staged_runtime_config(&staged);
            persist()
        }
        CoreStatus::Running => {
            let previous = core.runtime_config()?;
            // On Windows only a full restart verifies that the new listener belongs to Mihomo.
            let restart = profile_preferences.is_some_and(|app| app["useHotReloadProfile"] != true)
                || (cfg!(windows) && candidate["mixed-port"] != previous["mixed-port"]);
            let tx = if restart {
                core.begin_delayed_restart_transaction(candidate, previous)
                    .await
                    .map(ApplyRuntimeTransaction::DelayedRestart)
                    .map_err(ApplyRuntimeBeginError::from)
            } else {
                core.begin_apply_runtime_transaction(candidate, previous)
                    .await
            }
            .map_err(|e| match e {
                ApplyRuntimeBeginError::Restored { message, .. } => message,
                ApplyRuntimeBeginError::Uncertain { message, .. } => {
                    format!("{message}; recovery is uncertain")
                }
            })?;
            match persist() {
                Ok(value) => {
                    match tx {
                        ApplyRuntimeTransaction::HotReload(reload)
                            if profile_preferences.is_some_and(|app| {
                                app["hotReloadProfileAutoCloseConnection"] == true
                            }) =>
                        {
                            core.commit_hot_reload_transaction(reload, true).await
                        }
                        other => core.commit_apply_runtime_transaction(other).await,
                    }
                    Ok(value)
                }
                Err(error) => match core.rollback_apply_runtime_transaction(tx).await {
                    Ok(_) => Err(error),
                    Err(rollback) => Err(format!("{error}; rollback failed: {rollback}")),
                },
            }
        }
        _ => Err("Wait for the core transition and retry".into()),
    }
}

fn publish(app: &AppHandle, event: &str, value: Value) -> Value {
    if let Err(e) = app.emit(event, &value) {
        log::warn!("Could not notify UI of {event}: {e}");
    }
    value
}

#[tauri::command]
pub async fn set_override_config(
    app: AppHandle,
    state: State<'_, ConfigState>,
    profiles: State<'_, ProfileState>,
    core: State<'_, CoreState>,
    config: Value,
) -> Result<Value, String> {
    let _guard = profiles.lock_mutations().await;
    let (committed, changed_profiles) =
        save_overrides_locked(&state, &profiles, &core, config).await?;
    if let Some(index) = changed_profiles {
        publish(&app, "config://profiles-changed", index);
    }
    Ok(publish(&app, "config://overrides-changed", committed))
}

pub(crate) async fn save_overrides_locked(
    state: &ConfigState,
    profiles: &ProfileState,
    core: &CoreState,
    mut config: Value,
) -> Result<(Value, Option<Value>), String> {
    profiles.recover_pending_transaction(state)?;
    let old = state.override_index()?;
    if old["revision"] != config["revision"] {
        return Err("Overrides changed. Reload before saving.".into());
    }
    profiles.validate_catalog(&config)?;
    config["revision"] = Value::from(
        old["revision"]
            .as_u64()
            .unwrap_or_default()
            .saturating_add(1),
    );
    let index = state.profile_index()?;
    #[cfg(windows)]
    let (index, links_changed) = profiles.prune_override_links(index, &config)?;
    #[cfg(not(windows))]
    let links_changed = false;
    let runtime = profiles.compose(
        &index,
        state.controlled_mihomo_config()?,
        &state.app_config()?,
        &config,
    )?;
    let committed = commit_candidate(core, runtime, || {
        #[cfg(windows)]
        if links_changed {
            state.publish_profile_pair(
                &index,
                "overrides/index.yaml".into(),
                serde_yaml::to_string(&config).map_err(|e| e.to_string())?,
            )?;
            return Ok(config);
        }
        state.store.set(ConfigKind::OverrideIndex, config)
    })
    .await?;
    Ok((committed, links_changed.then_some(index)))
}

#[tauri::command]
pub async fn set_section_control(
    app: AppHandle,
    state: State<'_, ConfigState>,
    profiles: State<'_, ProfileState>,
    core: State<'_, CoreState>,
    section: String,
    enabled: bool,
) -> Result<Value, String> {
    if !matches!(section.as_str(), "controlDns" | "controlSniff") {
        return Err("Unknown section".into());
    }
    let _guard = profiles.lock_mutations().await;
    profiles.recover_pending_transaction(&state)?;
    let (mut preferences, revision) = state.app_config_with_revision()?;
    preferences[&section] = enabled.into();
    let runtime = profiles.compose(
        &state.profile_index()?,
        state.controlled_mihomo_config()?,
        &preferences,
        &state.override_index()?,
    )?;
    let committed = commit_candidate(&core, runtime, || {
        state
            .patch_app_config_if_revision(serde_json::json!({(section):enabled}), revision)?
            .ok_or_else(|| "Preferences changed. Retry.".to_string())
    })
    .await?;
    Ok(publish(&app, "config://app-changed", committed))
}

fn section_candidate(mut current: Value, patch: Value) -> Result<Value, String> {
    let fields = patch.as_object().ok_or("Expected a settings object")?;
    for (name, value) in fields {
        match name.as_str() {
            #[cfg(windows)]
            "mixed-port"
                if fields.len() == 1
                    && value.as_u64().is_some_and(|p| (1..=65535).contains(&p)) => {}
            "hosts" if value.is_object() => current["hosts"] = serde_json::json!({}),
            "dns" | "sniffer" | "geox-url" if value.is_object() => {}
            "geo-auto-update" | "geodata-mode" | "ipv6" | "unified-delay" | "tcp-concurrent"
                if value.is_boolean() => {}
            "geo-update-interval" if value.as_u64().is_some_and(|v| v > 0) => {}
            "log-level"
                if matches!(
                    value.as_str(),
                    Some("silent" | "error" | "warning" | "info" | "debug")
                ) => {}
            _ => return Err(format!("Invalid or unsupported runtime setting {name}")),
        }
    }
    merge_mihomo(current, patch)
}

#[tauri::command]
pub async fn apply_runtime_settings(
    app: AppHandle,
    state: State<'_, ConfigState>,
    profiles: State<'_, ProfileState>,
    core: State<'_, CoreState>,
    patch: Value,
) -> Result<Value, String> {
    let _guard = profiles.lock_mutations().await;
    profiles.recover_pending_transaction(&state)?;
    let (current, revision) = state.controlled_mihomo_config_with_revision()?;
    #[cfg(windows)]
    if let Some(value) = patch.get("mixed-port") {
        use tauri::Manager;
        let port = value
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p != 0)
            .ok_or("Invalid mixed port. Use 1–65535.")?;
        let proxy = app.state::<crate::sys::SystemProxyState>().snapshot().await;
        if proxy.enabled || proxy.recovering || crate::windows::tun::desired(&profiles) {
            return Err("Disable system proxy and TUN before changing the mixed port.".into());
        }
        if value != &current["mixed-port"] {
            if ["port", "socks-port", "redir-port", "tproxy-port"]
                .iter()
                .any(|key| current[*key] == *value)
                || std::net::TcpListener::bind(("127.0.0.1", port)).is_err()
                || std::net::UdpSocket::bind(("127.0.0.1", port)).is_err()
            {
                return Err("mixedPortUnavailable".into());
            }
        }
    }
    let candidate = section_candidate(current, patch)?;
    let runtime = profiles.selected_runtime_config_with_controlled(&state, candidate.clone())?;
    let committed = commit_candidate(&core, runtime, || {
        state
            .set_controlled_mihomo_config_if_revision(candidate, revision)?
            .map(|(value, _)| value)
            .ok_or_else(|| "Mihomo settings changed. Retry.".to_string())
    })
    .await?;
    Ok(publish(
        &app,
        "config://mihomo-changed",
        public_mihomo_config(committed),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn settings_replace_removed_entries_without_touching_private_fields() {
        let previous = json!({"secret":"private","hosts":{"old":"old"},"dns":{"enable":true,"nameserver-policy":{"stale":[]}}});
        let candidate = section_candidate(
            previous.clone(),
            json!({"hosts":{},"dns":{"nameserver-policy":{}}}),
        )
        .unwrap();
        assert_eq!(
            candidate,
            json!({"secret":"private","hosts":{},"dns":{"enable":true,"nameserver-policy":{}}})
        );
        for patch in [
            json!({"secret":"new"}),
            json!({"tun":{"enable":true}}),
            json!({"geo-update-interval":0}),
        ] {
            assert!(section_candidate(previous.clone(), patch).is_err());
        }
    }
}
