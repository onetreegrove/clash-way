use super::*;
use serde_json::json;

struct Session {
    _dir: tempfile::TempDir,
    profiles: ProfileState,
    config: ConfigState,
    core: CoreState,
}

impl Session {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("订阅回归");
        let packaged =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin/mihomo-x86_64-pc-windows-msvc.exe");
        let sidecar = if packaged.exists() {
            packaged
        } else {
            std::env::current_exe()
                .unwrap()
                .with_file_name("mihomo.exe")
        };
        let core = CoreState::for_test(root.clone(), sidecar);
        let profiles = ProfileState::new(root.clone());
        let config = ConfigState::new(root);
        config
            .patch_controlled_mihomo_config(json!({
                "mixed-port":0,"port":0,"socks-port":0,"dns":{"enable":false}
            }))
            .unwrap();
        let session = Self {
            _dir: dir,
            profiles,
            config,
            core,
        };
        session.add("first").await;
        session
            .profiles
            .start_core_with_selected_profile(&session.config, &session.core)
            .await
            .unwrap();
        session
    }

    async fn add(&self, id: &str) {
        let item = json!({"id":id,"name":id,"type":"local","file":"rules: ['MATCH,DIRECT']"});
        let _guard = self.profiles.lock_mutations().await;
        self.profiles
            .add_profile_locked(&self.config, &self.core, item.as_object().unwrap().clone())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn select_again_remove_last_and_reimport() {
    let Session {
        profiles,
        config,
        core,
        _dir,
    } = Session::start().await;
    let generation = core.active_controller().await.unwrap().generation;
    let index = profiles
        .switch_current("first", &config, &core)
        .await
        .unwrap();
    assert!(core.is_controller_generation_active(generation).await);
    {
        let _guard = profiles.lock_mutations().await;
        let empty = remove_locked(&profiles, &config, &core, "first".into(), index)
            .await
            .unwrap();
        assert_eq!(empty, json!({"items":[]}));
        assert_eq!(config.profile_index().unwrap(), empty);
        assert!(!profiles.profile_path("first").unwrap().exists());
        assert!(!profiles.transaction_path().exists());
        assert!(core.is_running().await.unwrap());
        assert_ne!(
            core.runtime_config().unwrap()["rules"],
            json!(["MATCH,DIRECT"])
        );
        let item = json!({"id":"second","type":"local","name":"新建订阅","file":"rules: ['MATCH,REJECT']"});
        let next = profiles
            .add_profile_locked(&config, &core, item.as_object().unwrap().clone())
            .await
            .unwrap();
        assert_eq!(next["current"], "second");
        assert_eq!(
            core.runtime_config().unwrap()["rules"],
            json!(["MATCH,REJECT"])
        );
    }
    core.shutdown_operation().await.unwrap();
}

#[tokio::test]
async fn failed_start_restores_selection_and_file() {
    let session = Session::start().await;
    session.add("second").await;
    let Session {
        profiles,
        config,
        core,
        _dir,
    } = session;
    let original = profiles.read_profile("first").unwrap();
    for edit in [false, true] {
        let generation = core.active_controller().await.unwrap().generation;
        core.fail_next_start_for_test();
        let error = if edit {
            let _guard = profiles.lock_mutations().await;
            profiles
                .set_profile_str_locked("first", "rules: ['MATCH,REJECT']", &config, &core)
                .await
                .unwrap_err()
        } else {
            profiles
                .switch_current("second", &config, &core)
                .await
                .unwrap_err()
        };
        assert!(error.contains("previous runtime was restored"), "{error}");
        assert_ne!(
            generation,
            core.active_controller().await.unwrap().generation
        );
        assert!(core.is_running().await.unwrap());
        assert_eq!(config.profile_index().unwrap()["current"], "first");
        assert_eq!(profiles.read_profile("first").unwrap(), original);
        assert_eq!(
            core.runtime_config().unwrap()["rules"],
            json!(["MATCH,DIRECT"])
        );
        assert!(!profiles.transaction_path().exists());
    }
    core.shutdown_operation().await.unwrap();
}

#[tokio::test]
async fn stale_file_and_metadata_cannot_overwrite_newer_versions() {
    let Session {
        profiles,
        config,
        core,
        _dir,
    } = Session::start().await;
    let _guard = profiles.lock_mutations().await;
    let original = profiles.read_profile("first").unwrap();
    let metadata = config.profile_index().unwrap()["items"][0].clone();
    let mut newer = metadata.clone();
    newer["updated"] = json!(1234);
    profiles
        .set_profile_str_locked("first", "rules: ['MATCH,REJECT']", &config, &core)
        .await
        .unwrap();
    let index = profiles
        .update_profile_metadata(&config, newer.as_object().unwrap().clone())
        .unwrap();
    let generation = core.active_controller().await.unwrap().generation;
    assert_eq!(
        profiles
            .save_editor_locked("first", "rules: []", &original, &config, &core)
            .await
            .unwrap_err(),
        "profileChanged"
    );
    assert_eq!(
        ensure_editor_metadata(&index, metadata.as_object().unwrap(), &metadata).unwrap_err(),
        "profileChanged"
    );
    assert_eq!(config.profile_index().unwrap()["items"][0], newer);
    assert!(profiles
        .read_profile("first")
        .unwrap()
        .contains("MATCH,REJECT"));
    assert!(core.is_controller_generation_active(generation).await);
    core.shutdown_operation().await.unwrap();
}

#[tokio::test]
async fn phase_two_validation_sort_and_replacement() {
    let session = Session::start().await;
    session.add("second").await;
    session.add("third").await;
    let Session {
        profiles,
        config,
        core,
        _dir,
    } = session;
    let original = config.profile_index().unwrap();
    let bad = "rules: ['INVALID-RULE,example.org,DIRECT']";
    {
        let _lock = profiles.lock_mutations().await;
        let item = json!({"id":"bad","type":"local","name":"bad","file":bad});
        assert!(profiles
            .add_profile_locked(&config, &core, item.as_object().unwrap().clone())
            .await
            .is_err());
        assert!(!profiles.profile_path("bad").unwrap().exists());
        let old = profiles.read_profile("second").unwrap();
        assert!(profiles
            .set_profile_str_locked("second", bad, &config, &core)
            .await
            .is_err());
        assert_eq!(profiles.read_profile("second").unwrap(), old);
    }
    let mut sorted = original.clone();
    sorted["items"].as_array_mut().unwrap().rotate_left(1);
    config.fail_next_atomic_write_for_test();
    assert!(profiles
        .reorder_profile_config(&config, sorted.clone())
        .await
        .is_err());
    assert_eq!(config.profile_index().unwrap(), original);
    assert_eq!(
        profiles
            .reorder_profile_config(&config, sorted.clone())
            .await
            .unwrap(),
        sorted
    );
    let mut stale = original;
    stale["items"][1]["name"] = json!("stale");
    assert!(profiles
        .reorder_profile_config(&config, stale)
        .await
        .is_err());
    assert_eq!(config.profile_index().unwrap(), sorted);
    {
        let _lock = profiles.lock_mutations().await;
        profiles.write_profile("second", bad).unwrap();
        let remaining = remove_locked(&profiles, &config, &core, "first".into(), sorted)
            .await
            .unwrap();
        assert_eq!(remaining["current"], "third");
        assert_eq!(remaining["items"][0]["id"], "second");
    }
    core.shutdown_operation().await.unwrap();
}

#[tokio::test]
async fn phase_two_override_removal_cleans_all_profiles() {
    use crate::config::runtime::save_overrides_locked;
    let session = Session::start().await;
    session.add("second").await;
    let Session {
        profiles,
        config,
        core,
        _dir,
    } = session;
    let _lock = profiles.lock_mutations().await;
    let catalog = json!({"items":[{"id":"gone","ext":"yaml","file":"rules: ['MATCH,REJECT']"},{"id":"keep","ext":"yaml","file":"{}"}]});
    let (mut catalog, _) = save_overrides_locked(&config, &profiles, &core, catalog)
        .await
        .unwrap();
    let mut index = config.profile_index().unwrap();
    for item in index["items"].as_array_mut().unwrap() {
        item["override"] = json!(["gone", "keep"]);
    }
    config.set_profile_index(index.clone()).unwrap();
    catalog["items"].as_array_mut().unwrap().remove(0);
    let (saved, changed) = save_overrides_locked(&config, &profiles, &core, catalog)
        .await
        .unwrap();
    assert_eq!(config.override_index().unwrap(), saved);
    let changed = changed.unwrap();
    assert_eq!(config.profile_index().unwrap(), changed);
    for item in changed["items"].as_array().unwrap() {
        assert_eq!(item["override"], json!(["keep"]));
    }
    assert!(profiles
        .update_profile_metadata(&config, index["items"][0].as_object().unwrap().clone())
        .is_err());
    core.shutdown_operation().await.unwrap();
}

#[tokio::test]
async fn phase_two_subscription_change_usage_and_rollback() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let Session {
        profiles,
        config,
        core,
        _dir,
    } = Session::start().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/profile", listener.local_addr().unwrap());
    let old_body = "proxies: [{name: A, type: direct}]\nrules: ['MATCH,A']";
    let new_body = "proxies: [{name: B, type: direct}]\nrules: ['MATCH,B']";
    let server = tokio::spawn(async move {
        for (header, body) in [
            (
                "Subscription-Userinfo: download = 11; expire=bad\r\n",
                new_body,
            ),
            ("", new_body),
            ("", "proxies: [{name: broken, type: unknown}]"),
            ("", old_body),
        ] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 4096];
            let mut used = 0;
            while !buffer[..used].windows(4).any(|w| w == b"\r\n\r\n") {
                assert!(used < buffer.len(), "request headers too large");
                let n = socket.read(&mut buffer[used..]).await.unwrap();
                assert!(n > 0, "incomplete request headers");
                used += n;
            }
            socket
                .write_all(
                    format!("HTTP/1.1 200 OK\r\n{header}Connection: close\r\n\r\n{body}")
                        .as_bytes(),
                )
                .await
                .unwrap();
        }
    });
    {
        let _lock = profiles.lock_mutations().await;
        let item = json!({"type":"remote","id":"remote","name":"remote","file":old_body,"url":format!("{url}/old"),"extra":{"upload":8,"expire":123}});
        profiles
            .add_profile_locked(&config, &core, item.as_object().unwrap().clone())
            .await
            .unwrap();
    }
    let index = profiles
        .switch_current("remote", &config, &core)
        .await
        .unwrap();
    let previous = profile_item(&index, "remote").unwrap().clone();
    let mut edit = previous.as_object().unwrap().clone();
    edit.insert("url".into(), json!(url));
    assert!(subscription::source_changed(&edit, &previous));
    let saved = subscription::refresh(
        None,
        &profiles,
        &config,
        &core,
        "remote",
        Some((edit, previous)),
    )
    .await
    .unwrap();
    let item = profile_item(&saved, "remote").unwrap();
    assert_eq!(item["extra"], json!({"download":11}));
    assert_eq!(item["url"], url);
    assert_eq!(core.runtime_config().unwrap()["rules"], json!(["MATCH,B"]));
    let generation = core.active_controller().await.unwrap().generation;
    let saved = subscription::refresh(None, &profiles, &config, &core, "remote", None)
        .await
        .unwrap();
    assert!(core.is_controller_generation_active(generation).await);
    let previous = profile_item(&saved, "remote").unwrap().clone();
    assert!(previous.get("extra").is_none());
    let content = profiles.read_profile("remote").unwrap();
    for fail_start in [false, true] {
        let mut edit = previous.as_object().unwrap().clone();
        edit.insert("url".into(), json!(format!("{url}/bad")));
        if fail_start {
            core.fail_next_start_for_test();
        }
        assert!(subscription::refresh(
            None,
            &profiles,
            &config,
            &core,
            "remote",
            Some((edit, previous.clone()))
        )
        .await
        .is_err());
        assert_eq!(config.profile_index().unwrap(), saved);
        assert_eq!(profiles.read_profile("remote").unwrap(), content);
        assert_eq!(core.runtime_config().unwrap()["rules"], json!(["MATCH,B"]));
        assert!(core.is_running().await.unwrap());
    }
    server.await.unwrap();
    core.shutdown_operation().await.unwrap();
}
