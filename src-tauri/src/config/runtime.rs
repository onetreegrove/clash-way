use super::*;
use crate::core::{ApplyRuntimeBeginError, CoreState, CoreStatus};
use crate::profiles::ProfileState;

// All three entry points hold the profile lifecycle lock through publication.
// Persist only after Mihomo has accepted the candidate. A stopped core stays stopped.
async fn commit_candidate(
    core: &CoreState,
    candidate: Value,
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
            let tx = core
                .begin_apply_runtime_transaction(candidate, core.runtime_config()?)
                .await
                .map_err(|e| match e {
                    ApplyRuntimeBeginError::Restored { message, .. } => message,
                    ApplyRuntimeBeginError::Uncertain { message, .. } => {
                        format!("{message}; recovery is uncertain")
                    }
                })?;
            match persist() {
                Ok(value) => {
                    core.commit_apply_runtime_transaction(tx).await;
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
    mut config: Value,
) -> Result<Value, String> {
    let _guard = profiles.lock_mutations().await;
    profiles.recover_pending_transaction(&state)?;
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
    let runtime = profiles.compose(
        &state.profile_index()?,
        state.controlled_mihomo_config()?,
        &state.app_config()?,
        &config,
    )?;
    let committed = commit_candidate(&core, runtime, || {
        state.store.set(ConfigKind::OverrideIndex, config)
    })
    .await?;
    Ok(publish(&app, "config://overrides-changed", committed))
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
