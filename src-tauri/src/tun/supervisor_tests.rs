use super::{
    assets::{elevated_controller, stage_root_config, ElevatedController},
    lifecycle::SupervisorArgs,
    protocol::{self, ErrorCode, Message, PROTOCOL_VERSION},
    relay::BoundRelay,
    supervisor::{
        active_failure_notification, advance_revision, apply_root_reload, classify_active_exit,
        classify_readiness_failure, classify_reload_failure, classify_spawn_failure,
        cleanup_lease_revision_state, drive_active_lease, finish_namespace_cleanup,
        finish_validation_failure, parse_active_network_services, pre_active_outcome,
        read_fixed_sidecar, release_active_capability, release_relay_after_ack, reload_root_config,
        sha256_fixed_file, sha256_fixed_reader, terminate_descendants_after_leader,
        terminate_group_and_reap, ActivatedRevision, ActiveOutcome, BearerRootReloader,
        FixedRootValidator, RootConfigReloader, RootConfigValidator, RootReloadFailure,
        RootStepFuture, RootValidationFailure, RootValidationFuture,
    },
};
use std::{
    fs,
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
    path::Path,
    process::Stdio,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, UnixListener, UnixStream},
    process::Command,
    sync::oneshot,
};

fn args(root: &Path) -> SupervisorArgs {
    let data = root.join("root-data");
    let runtime = data.join("runtime");
    fs::create_dir_all(&runtime).unwrap();
    fs::create_dir_all(root.join("source")).unwrap();
    SupervisorArgs {
        socket_path: root.join("session/supervisor.sock"),
        nonce_hash: "x".into(),
        app_pid: 1,
        app_uid: 501,
        mihomo_executable: root.join("mihomo"),
        source_data_dir: root.join("source"),
        privileged_data_dir: data,
        privileged_runtime_dir: runtime,
    }
}

#[test]
fn dns_service_parser_accepts_active_devices_and_skips_disabled_services() {
    let output = "An asterisk (*) denotes that a network service is disabled.\n\n(1) Wi-Fi\n(Hardware Port: Wi-Fi, Device: en0)\n\n(2) *Thunderbolt Bridge\n(Hardware Port: Thunderbolt Bridge, Device: bridge0)\n\n(3) USB 10/100/1000 LAN\n(Hardware Port: USB LAN, Device: en5)\n";
    assert_eq!(
        parse_active_network_services(output),
        vec!["USB 10/100/1000 LAN", "Wi-Fi"]
    );
}

#[test]
fn elevated_controller_is_loopback_secret_only() {
    let secret = "11".repeat(32);
    let valid = format!("external-controller: 127.0.0.1:4567\nsecret: '{secret}'\n");
    assert_eq!(
        elevated_controller(&valid).unwrap().address,
        "127.0.0.1:4567"
    );
    for invalid in [
        format!("external-controller: 0.0.0.0:4567\nsecret: '{secret}'\n"),
        format!("external-controller: '[::1]:4567'\nsecret: '{secret}'\n"),
        format!("external-controller: 127.0.0.1:4567\nexternal-controller-unix: /tmp/a\nsecret: '{secret}'\n"),
        "external-controller: 127.0.0.1:4567\nsecret: short\n".into(),
    ] {
        assert!(elevated_controller(&invalid).is_err(), "accepted {invalid}");
    }
}

#[tokio::test]
async fn reload_uses_bearer_and_waits_for_success_status() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("controller.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = read_http_request(&mut stream).await;
        stream
            .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        request
    });
    let controller = ElevatedController {
        address: "127.0.0.1:4567".into(),
        secret: "secret-value".into(),
    };
    reload_root_config(
        &socket,
        &controller,
        Path::new("/private/root/candidate.yaml"),
    )
    .await
    .unwrap();
    let request = server.await.unwrap();
    assert!(request.contains("PUT /configs HTTP/1.1"));
    assert!(request.contains("Authorization: Bearer secret-value"));
    assert!(request.contains(r#""path":"/private/root/candidate.yaml""#));
}

#[tokio::test]
async fn explicit_http_rejection_is_typed_as_safe_to_discard() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("controller.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = read_http_request(&mut stream).await;
        stream
            .write_all(
                b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        request
    });
    let controller = ElevatedController {
        address: "127.0.0.1:4567".into(),
        secret: "secret-value".into(),
    };
    let failure = reload_root_config(
        &socket,
        &controller,
        Path::new("/private/root/candidate.yaml"),
    )
    .await
    .unwrap_err();
    assert_eq!(
        failure,
        RootReloadFailure::Rejected("privileged runtime reload returned HTTP 500".into())
    );
    server.await.unwrap();
}

#[tokio::test]
async fn full_reload_write_then_disconnect_is_commit_unknown() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("controller.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_http_request(&mut stream).await
    });
    let controller = ElevatedController {
        address: "127.0.0.1:4567".into(),
        secret: "secret-value".into(),
    };
    let failure = reload_root_config(
        &socket,
        &controller,
        Path::new("/private/root/candidate.yaml"),
    )
    .await
    .unwrap_err();
    assert!(matches!(failure, RootReloadFailure::CommittedUnknown(_)));
    assert!(server
        .await
        .unwrap()
        .contains(r#""path":"/private/root/candidate.yaml""#));
}

#[tokio::test]
async fn full_reload_write_then_response_timeout_is_commit_unknown() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("controller.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let (release_tx, release_rx) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = read_http_request(&mut stream).await;
        let _ = release_rx.await;
        request
    });
    let controller = ElevatedController {
        address: "127.0.0.1:4567".into(),
        secret: "secret-value".into(),
    };
    let failure = reload_root_config(
        &socket,
        &controller,
        Path::new("/private/root/candidate.yaml"),
    )
    .await
    .unwrap_err();
    assert!(matches!(failure, RootReloadFailure::CommittedUnknown(_)));
    let _ = release_tx.send(());
    assert!(server
        .await
        .unwrap()
        .contains(r#""path":"/private/root/candidate.yaml""#));
}

#[tokio::test]
async fn full_reload_write_then_malformed_response_is_commit_unknown() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("controller.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = read_http_request(&mut stream).await;
        stream.write_all(b"not-http").await.unwrap();
        request
    });
    let controller = ElevatedController {
        address: "127.0.0.1:4567".into(),
        secret: "secret-value".into(),
    };
    let failure = reload_root_config(
        &socket,
        &controller,
        Path::new("/private/root/candidate.yaml"),
    )
    .await
    .unwrap_err();
    assert!(matches!(failure, RootReloadFailure::CommittedUnknown(_)));
    assert!(server
        .await
        .unwrap()
        .contains(r#""path":"/private/root/candidate.yaml""#));
}

#[tokio::test]
async fn stubborn_process_group_escalates_to_kill_and_reaps() {
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg("trap '' TERM; printf R; while :; do sleep 1; done")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    unsafe {
        command.pre_exec(|| {
            if libc::setpgid(0, 0) == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let mut child = command.spawn().unwrap();
    let pgid = child.id().unwrap() as i32;
    // Wait until the shell has installed its TERM handler, even under build load.
    let mut stdout = child.stdout.take().unwrap();
    let ready = tokio::time::timeout(std::time::Duration::from_secs(5), stdout.read_u8())
        .await
        .expect("child did not become ready")
        .unwrap();
    assert_eq!(ready, b'R');
    let status = terminate_group_and_reap(&mut child, pgid).await.unwrap();
    assert_eq!(status.signal(), Some(libc::SIGKILL));
}

#[tokio::test]
async fn term_grace_covers_descendants_after_leader_exits() {
    let root = tempfile::tempdir().unwrap();
    let ready = root.path().join("ready");
    let graceful = root.path().join("graceful");
    let mut command = Command::new("/usr/bin/perl");
    command
        .arg("-e")
        .arg(
            r#"
                my $pid = fork();
                die "fork failed" unless defined $pid;
                exit 0 if $pid;
                $SIG{TERM} = sub {
                    select(undef, undef, undef, 0.03);
                    open(my $fh, '>', $ENV{GRACEFUL}) or die $!;
                    print $fh "yes\n";
                    close($fh);
                    exit 0;
                };
                open(my $ready, '>', $ENV{READY}) or die $!;
                print $ready "yes\n";
                close($ready);
                while (1) { select(undef, undef, undef, 1); }
            "#,
        )
        .env("READY", &ready)
        .env("GRACEFUL", &graceful)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    unsafe {
        command.pre_exec(|| {
            if libc::setpgid(0, 0) == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let mut child = command.spawn().unwrap();
    let pgid = child.id().unwrap() as i32;
    for _ in 0..100 {
        if ready.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(ready.exists());

    let status = terminate_group_and_reap(&mut child, pgid).await.unwrap();
    assert_ne!(status.signal(), Some(libc::SIGKILL));
    assert_eq!(fs::read_to_string(graceful).unwrap().trim(), "yes");
}

#[test]
fn sidecar_reader_rejects_metadata_growth_and_fixed_bound_overflow() {
    assert_eq!(
        read_fixed_sidecar(std::io::Cursor::new(b"four"), 4, 8).unwrap(),
        b"four"
    );
    assert!(read_fixed_sidecar(std::io::Cursor::new(b"grows"), 4, 8)
        .unwrap_err()
        .contains("changed size"));
    assert!(read_fixed_sidecar(std::io::Cursor::new(vec![0; 9]), 9, 8)
        .unwrap_err()
        .contains("fixed privileged copy bound"));
}

#[test]
fn fixed_binary_hash_is_bounded_and_rejects_size_changes_and_symlinks() {
    let digest = sha256_fixed_reader(std::io::Cursor::new(b"four"), 4, 8).unwrap();
    assert_eq!(digest.len(), 64);
    assert!(sha256_fixed_reader(std::io::Cursor::new(b"grows"), 4, 8)
        .unwrap_err()
        .contains("changed size"));
    assert!(sha256_fixed_reader(std::io::Cursor::new(b"short"), 6, 8)
        .unwrap_err()
        .contains("changed size"));
    assert!(
        sha256_fixed_reader(std::io::Cursor::new(b"too large"), 9, 8)
            .unwrap_err()
            .contains("hash bound")
    );

    let root = tempfile::tempdir().unwrap();
    let binary = root.path().join("binary");
    fs::write(&binary, b"four").unwrap();
    assert_eq!(sha256_fixed_file(&binary, 8).unwrap(), digest);
    let link = root.path().join("binary-link");
    std::os::unix::fs::symlink(&binary, &link).unwrap();
    assert!(sha256_fixed_file(&link, 8)
        .unwrap_err()
        .contains("securely open"));
}

#[test]
fn validation_failure_resolution_keeps_rejection_recoverable_but_cleanup_fatal() {
    assert_eq!(
        finish_validation_failure(
            RootValidationFailure::Rejected("invalid config".into()),
            Ok(())
        ),
        Ok("invalid config".into())
    );
    let fatal = finish_validation_failure(
        RootValidationFailure::CleanupUncertain("process group survived".into()),
        Ok(()),
    )
    .unwrap_err();
    assert!(fatal.contains("validator cleanup is uncertain"));
    assert!(fatal.contains("process group survived"));

    let cleanup_fatal = finish_validation_failure(
        RootValidationFailure::Rejected("invalid config".into()),
        Err("candidate removal denied".into()),
    )
    .unwrap_err();
    assert!(cleanup_fatal.contains("candidate cleanup is uncertain"));
}

struct InjectedValidator(RootValidationFailure);

impl RootConfigValidator for InjectedValidator {
    fn validate<'a>(
        &'a self,
        _args: &'a SupervisorArgs,
        _path: &'a Path,
    ) -> RootValidationFuture<'a> {
        let failure = self.0.clone();
        Box::pin(async move { Err(failure) })
    }
}

struct UnexpectedReloader;

impl RootConfigReloader for UnexpectedReloader {
    fn reload<'a>(
        &'a self,
        _controller: &'a ElevatedController,
        _path: &'a Path,
    ) -> RootStepFuture<'a> {
        Box::pin(async { panic!("reload must not run after validator cleanup uncertainty") })
    }
}

#[tokio::test]
async fn reload_validator_cleanup_uncertainty_is_fatal_and_discards_candidate() {
    let root = tempfile::tempdir().unwrap();
    let args = args(root.path());
    let secret = "ab".repeat(32);
    let config = format!("external-controller: 127.0.0.1:4567\nsecret: '{secret}'\n");
    let controller = ElevatedController {
        address: "127.0.0.1:4567".into(),
        secret,
    };
    let error = apply_root_reload(
        &args,
        &config,
        2,
        &controller,
        Path::new("/unused/private.sock"),
        &InjectedValidator(RootValidationFailure::CleanupUncertain(
            "validator process group survived".into(),
        )),
        &UnexpectedReloader,
    )
    .await
    .unwrap_err();
    assert!(error.contains("validator cleanup is uncertain"));
    assert_eq!(classify_reload_failure(error.clone()), Err(error));
    assert!(!args
        .privileged_data_dir
        .join("revisions/revision-2")
        .exists());
}

#[tokio::test]
async fn ordinary_reload_validation_rejection_remains_recoverable_and_typed() {
    let root = tempfile::tempdir().unwrap();
    let args = args(root.path());
    let secret = "cd".repeat(32);
    let config = format!("external-controller: 127.0.0.1:4567\nsecret: '{secret}'\n");
    let controller = ElevatedController {
        address: "127.0.0.1:4567".into(),
        secret,
    };
    let error = apply_root_reload(
        &args,
        &config,
        2,
        &controller,
        Path::new("/unused/private.sock"),
        &InjectedValidator(RootValidationFailure::Rejected("bad rule".into())),
        &UnexpectedReloader,
    )
    .await
    .unwrap_err();
    let (code, message) = classify_reload_failure(error).unwrap();
    assert_eq!(code, ErrorCode::ValidationFailed);
    assert_eq!(
        message,
        "Mihomo rejected the privileged runtime configuration"
    );
}

#[test]
fn relay_failure_notification_is_typed_and_redacted() {
    let status = std::process::ExitStatus::from_raw(7 << 8);
    let notification =
        active_failure_notification(42, "controller relay task failed: private detail", &status);
    assert_eq!(
        notification,
        Message::Error {
            version: PROTOCOL_VERSION,
            request_id: 42,
            code: ErrorCode::LifecycleFailed,
            message: "privileged controller relay failed".into(),
        }
    );
}

#[tokio::test]
async fn relay_crash_reaps_then_reports_lifecycle_failure_before_capability_release() {
    let root = tempfile::tempdir().unwrap();
    let mut args = args(root.path());
    args.app_pid = std::process::id();
    let private_socket = root.path().join("private.sock");
    let _private = UnixListener::bind(&private_socket).unwrap();
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = probe.local_addr().unwrap();
    drop(probe);
    let bound = BoundRelay::bind(&address.to_string(), private_socket.clone())
        .await
        .unwrap();
    let mut relay = bound.start();
    relay.abort_task();

    let (control_stream, _control_peer) = UnixStream::pair().unwrap();
    let (lease_stream, lease_peer) = UnixStream::pair().unwrap();
    let mut control = BufReader::new(control_stream);
    let mut lease = BufReader::new(lease_stream);
    let mut lease_peer = BufReader::new(lease_peer);
    let active_root = root.path().join("active");
    fs::create_dir(&active_root).unwrap();

    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg("sleep 30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    unsafe {
        command.pre_exec(|| {
            if libc::setpgid(0, 0) == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let mut child = command.spawn().unwrap();
    let pgid = child.id().unwrap() as i32;
    let controller = ElevatedController {
        address: address.to_string(),
        secret: "ef".repeat(32),
    };

    let error = drive_active_lease(
        &args,
        &mut control,
        &mut lease,
        &mut child,
        pgid,
        42,
        1,
        &controller,
        active_root,
        &private_socket,
        &mut relay,
    )
    .await
    .unwrap_err();
    let status = terminate_group_and_reap(&mut child, pgid).await.unwrap();
    let notification = active_failure_notification(42, &error, &status);
    let release_socket = private_socket.clone();
    let release = tokio::spawn(async move {
        release_active_capability(Some(relay), &mut lease, &notification, &release_socket).await
    });

    assert!(matches!(
        protocol::read(&mut lease_peer).await.unwrap(),
        Message::Started { request_id: 42, .. }
    ));
    assert_eq!(
        protocol::read(&mut lease_peer).await.unwrap(),
        Message::Error {
            version: PROTOCOL_VERSION,
            request_id: 42,
            code: ErrorCode::LifecycleFailed,
            message: "privileged controller relay failed".into(),
        }
    );
    assert!(TcpListener::bind(address).await.is_err());
    assert!(UnixStream::connect(&private_socket).await.is_ok());

    drop(lease_peer);
    release.await.unwrap().unwrap();
    assert!(UnixStream::connect(&private_socket).await.is_err());
    TcpListener::bind(address)
        .await
        .expect("relay crash released the port before lease EOF and private unlink");
}
#[tokio::test]
async fn validation_and_http_failures_preserve_active_revision_config_and_assets() {
    for fail_validation in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let mut args = args(root.path());
        fs::create_dir_all(args.source_data_dir.join("providers")).unwrap();
        fs::write(args.source_data_dir.join("providers/a.yaml"), "old").unwrap();
        let socket = root.path().join("reload.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let address = "127.0.0.1:4567";
        let secret = "ab".repeat(32);
        let config = format!(
            "external-controller: {address}\nsecret: '{secret}'\nproxy-providers:\n  a:\n    path: providers/a.yaml\n"
        );
        let active = stage_root_config(&args, &config, 1).unwrap();
        super::assets::activate_root_config(&args, &active).unwrap();
        let marker_before = fs::read(args.privileged_runtime_dir.join("active-revision")).unwrap();
        let active_asset = active.root.join("assets/providers/a.yaml");
        assert_eq!(fs::read_to_string(&active_asset).unwrap(), "old");
        fs::write(args.source_data_dir.join("providers/a.yaml"), "new").unwrap();

        let script = root.path().join("validator");
        fs::write(
            &script,
            format!("#!/bin/sh\nexit {}\n", if fail_validation { 1 } else { 0 }),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        args.mihomo_executable = script;
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut stream).await;
            stream
                .write_all(
                    b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
        });

        let controller = ElevatedController {
            address: address.into(),
            secret: secret.clone(),
        };
        let reloader = BearerRootReloader {
            socket: socket.clone(),
        };
        let error = apply_root_reload(
            &args,
            &config,
            2,
            &controller,
            &socket,
            &FixedRootValidator,
            &reloader,
        )
        .await
        .unwrap_err();
        if fail_validation {
            assert!(error.contains("rejected"));
        } else {
            assert!(error.contains("HTTP 500"));
        }
        assert_eq!(
            fs::read(args.privileged_runtime_dir.join("active-revision")).unwrap(),
            marker_before
        );
        assert_eq!(fs::read_to_string(&active_asset).unwrap(), "old");
        assert_eq!(
            fs::read_dir(args.privileged_data_dir.join("revisions"))
                .unwrap()
                .count(),
            1
        );
        server.abort();
    }
}

#[tokio::test]
async fn uncertain_reload_commit_keeps_candidate_until_post_reap_revision_cleanup() {
    let root = tempfile::tempdir().unwrap();
    let mut args = args(root.path());
    let validator = root.path().join("validator");
    fs::write(&validator, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&validator, fs::Permissions::from_mode(0o755)).unwrap();
    args.mihomo_executable = validator;

    let socket = root.path().join("reload.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_http_request(&mut stream).await
    });
    let secret = "ef".repeat(32);
    let config = format!("external-controller: 127.0.0.1:4567\nsecret: '{secret}'\n");
    let controller = ElevatedController {
        address: "127.0.0.1:4567".into(),
        secret,
    };
    let reloader = BearerRootReloader {
        socket: socket.clone(),
    };

    let error = apply_root_reload(
        &args,
        &config,
        2,
        &controller,
        &socket,
        &FixedRootValidator,
        &reloader,
    )
    .await
    .unwrap_err();
    server.await.unwrap();
    assert!(error.contains("reload commit is uncertain"));
    assert_eq!(classify_reload_failure(error.clone()), Err(error));
    let candidate = fs::read_dir(args.privileged_data_dir.join("revisions"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("revision-2-")
        })
        .expect("uncertain candidate revision must remain staged");
    assert!(candidate.is_dir());

    cleanup_lease_revision_state(&args).unwrap();
    assert!(!candidate.exists());
}

#[test]
fn namespace_cleanup_failure_is_never_reported_as_success() {
    assert!(finish_namespace_cleanup(Ok(()), Err("denied".into()))
        .unwrap_err()
        .contains("cleanup failed"));
    let combined =
        finish_namespace_cleanup(Err("copy failed".into()), Err("denied".into())).unwrap_err();
    assert!(combined.contains("copy failed"));
    assert!(combined.contains("cleanup failed"));
}

#[test]
fn successful_reloads_keep_only_active_and_previous_revision_trees() {
    let root = tempfile::tempdir().unwrap();
    let revisions = root.path().join("revisions");
    fs::create_dir(&revisions).unwrap();
    let roots = (1..=4)
        .map(|revision| {
            let path = revisions.join(format!("revision-{revision}"));
            fs::create_dir(&path).unwrap();
            path
        })
        .collect::<Vec<_>>();
    let mut active = roots[0].clone();
    let mut previous = None;
    for revision in 2..=4 {
        let root = roots[(revision - 1) as usize].clone();
        let (actual_revision, post_commit_error) = advance_revision(
            &mut active,
            &mut previous,
            ActivatedRevision {
                revision,
                root,
                post_commit_error: None,
            },
        );
        assert_eq!(actual_revision, revision);
        assert!(post_commit_error.is_none());
    }
    assert_eq!(fs::read_dir(&revisions).unwrap().count(), 2);
    assert!(active.is_dir());
    assert!(previous.unwrap().is_dir());
}

async fn read_http_request(stream: &mut tokio::net::UnixStream) -> String {
    let mut request = Vec::new();
    let mut buffer = [0_u8; 1024];
    loop {
        let read = stream.read(&mut buffer).await.unwrap();
        assert!(read > 0, "controller request ended before its body");
        request.extend_from_slice(&buffer[..read]);
        let Some(header_end) = request.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let headers = std::str::from_utf8(&request[..header_end]).unwrap();
        let content_length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().unwrap())
            })
            .unwrap_or(0);
        if request.len() >= header_end + 4 + content_length {
            return String::from_utf8(request).unwrap();
        }
    }
}

#[tokio::test]
async fn public_port_stays_reserved_until_cleanup_acknowledgement() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("private.sock");
    let _private = UnixListener::bind(&socket).unwrap();
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = probe.local_addr().unwrap();
    drop(probe);

    let relay = BoundRelay::bind(&address.to_string(), socket)
        .await
        .unwrap()
        .start();
    let (acknowledge, acknowledged) = oneshot::channel();
    let release = tokio::spawn(async move {
        release_relay_after_ack(Some(relay), async move {
            acknowledged
                .await
                .map_err(|_| "cleanup acknowledgement was dropped".to_string())
        })
        .await
    });

    assert!(
        TcpListener::bind(address).await.is_err(),
        "public controller port was released before cleanup acknowledgement"
    );
    acknowledge.send(()).unwrap();
    release.await.unwrap().unwrap();
    TcpListener::bind(address)
        .await
        .expect("public controller port stayed pinned after cleanup acknowledgement");
}

#[test]
fn stderr_classification_is_typed_and_never_exposes_raw_output() {
    let (code, message) = classify_spawn_failure("Operation not permitted: secret detail");
    assert_eq!(code, ErrorCode::PermissionDenied);
    assert_eq!(
        message,
        "privileged Mihomo lacks a required system permission"
    );
    assert!(!message.contains("secret"));

    let (code, message) = classify_readiness_failure(
        "privileged Mihomo exited before private health with status 1",
        b"fatal: permission denied at /private/sensitive",
    );
    assert_eq!(code, ErrorCode::PermissionDenied);
    assert!(!message.contains("/private/sensitive"));

    let (code, message) = classify_readiness_failure(
        "privileged Mihomo exited before private health with status 7",
        b"configuration parse detail",
    );
    assert_eq!(code, ErrorCode::EarlyExit);
    assert_eq!(message, "privileged Mihomo exited before becoming ready");

    let (code, message) = classify_readiness_failure(
        "privileged Mihomo private controller readiness timed out",
        b"",
    );
    assert_eq!(code, ErrorCode::LifecycleFailed);
    assert_eq!(message, "privileged Mihomo did not become ready");
}

#[tokio::test]
async fn exited_waits_for_lease_eof_then_unlinks_private_endpoint_and_releases_port() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("private.sock");
    let _private = UnixListener::bind(&socket).unwrap();
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = probe.local_addr().unwrap();
    drop(probe);
    let relay = BoundRelay::bind(&address.to_string(), socket.clone())
        .await
        .unwrap()
        .start();
    let (lease_supervisor, lease_client) = UnixStream::pair().unwrap();
    let exited = Message::Exited {
        version: PROTOCOL_VERSION,
        start_request_id: 2,
        cause_request_id: Some(3),
        code: Some(0),
        signal: None,
    };
    let release_socket = socket.clone();
    let release = tokio::spawn(async move {
        let mut lease = BufReader::new(lease_supervisor);
        release_active_capability(Some(relay), &mut lease, &exited, &release_socket).await
    });

    let mut lease_client = BufReader::new(lease_client);
    assert!(matches!(
        protocol::read(&mut lease_client).await.unwrap(),
        Message::Exited {
            start_request_id: 2,
            ..
        }
    ));
    assert!(TcpListener::bind(address).await.is_err());
    assert!(UnixStream::connect(&socket).await.is_ok());

    drop(lease_client);
    release.await.unwrap().unwrap();
    assert!(UnixStream::connect(&socket).await.is_err());
    TcpListener::bind(address)
        .await
        .expect("public port was not released after lease capability EOF");
}

#[test]
fn repeated_lease_cleanup_removes_marker_and_all_revision_trees() {
    let root = tempfile::tempdir().unwrap();
    let mut args = args(root.path());
    args.app_pid = std::process::id();
    for lease in 0..5 {
        let revisions = args.privileged_data_dir.join("revisions");
        fs::create_dir_all(revisions.join(format!("revision-{lease}-active"))).unwrap();
        fs::create_dir_all(revisions.join(format!("revision-{lease}-previous"))).unwrap();
        fs::write(
            args.privileged_runtime_dir.join("active-revision"),
            b"stale-root",
        )
        .unwrap();

        cleanup_lease_revision_state(&args).unwrap();
        assert!(!revisions.exists());
        assert!(!args.privileged_runtime_dir.join("active-revision").exists());
    }
}

#[test]
fn post_commit_failures_advance_actual_revision_before_becoming_fatal() {
    let root = tempfile::tempdir().unwrap();
    let active_one = root.path().join("active-one");
    let active_two = root.path().join("active-two");
    let invalid_older = root.path().join("older-is-a-file");
    fs::create_dir(&active_one).unwrap();
    fs::create_dir(&active_two).unwrap();
    fs::write(&invalid_older, b"not-a-directory").unwrap();

    let mut active = active_one.clone();
    let mut previous = Some(invalid_older);
    let (revision, error) = advance_revision(
        &mut active,
        &mut previous,
        ActivatedRevision {
            revision: 2,
            root: active_two.clone(),
            post_commit_error: Some("marker update denied".into()),
        },
    );

    assert_eq!(revision, 2);
    assert_eq!(active, active_two);
    assert_eq!(previous, Some(active_one));
    let error = error.unwrap();
    assert!(error.contains("marker update denied"));
    assert!(error.contains("failed to retire old TUN revision"));
}

#[tokio::test]
async fn marker_failure_after_http_commit_returns_the_actual_revision_as_fatal() {
    let root = tempfile::tempdir().unwrap();
    let mut args = args(root.path());
    let script = root.path().join("validator");
    fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    args.mihomo_executable = script;

    let socket = root.path().join("reload.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = read_http_request(&mut stream).await;
        stream
            .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
    });
    fs::create_dir(args.privileged_runtime_dir.join("active-revision")).unwrap();
    let secret = "cd".repeat(32);
    let config = format!("external-controller: 127.0.0.1:4567\nsecret: '{secret}'\n");
    let controller = ElevatedController {
        address: "127.0.0.1:4567".into(),
        secret,
    };
    let reloader = BearerRootReloader {
        socket: socket.clone(),
    };

    let activated = apply_root_reload(
        &args,
        &config,
        2,
        &controller,
        &socket,
        &FixedRootValidator,
        &reloader,
    )
    .await
    .unwrap();
    server.await.unwrap();
    assert_eq!(activated.revision, 2);
    assert!(activated.root.is_dir());
    assert!(activated.post_commit_error.is_some());
    assert!(args.privileged_runtime_dir.join("active-revision").is_dir());
}

#[tokio::test]
async fn pre_active_checks_detect_control_and_lease_eof_without_consuming_frames() {
    let root = tempfile::tempdir().unwrap();
    let mut args = args(root.path());
    args.app_pid = std::process::id();

    let (control_supervisor, mut control_peer) = UnixStream::pair().unwrap();
    let (lease_supervisor, mut lease_peer) = UnixStream::pair().unwrap();
    let control = BufReader::new(control_supervisor);
    let lease = BufReader::new(lease_supervisor);
    assert_eq!(pre_active_outcome(&args, &control, &lease).unwrap(), None);

    lease_peer.shutdown().await.unwrap();
    assert_eq!(
        pre_active_outcome(&args, &control, &lease).unwrap(),
        Some(ActiveOutcome::Continue)
    );

    let (lease_supervisor, _lease_peer) = UnixStream::pair().unwrap();
    let lease = BufReader::new(lease_supervisor);
    control_peer.shutdown().await.unwrap();
    assert_eq!(
        pre_active_outcome(&args, &control, &lease).unwrap(),
        Some(ActiveOutcome::Shutdown)
    );
}

#[tokio::test]
async fn validation_cleanup_kills_descendants_after_the_leader_exits() {
    let root = tempfile::tempdir().unwrap();
    let pidfile = root.path().join("descendant.pid");
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg("(trap '' TERM HUP; while :; do sleep 1; done) & echo $! > \"$PIDFILE\"; exit 0")
        .env("PIDFILE", &pidfile)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    unsafe {
        command.pre_exec(|| {
            if libc::setpgid(0, 0) == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let mut child = command.spawn().unwrap();
    let pgid = child.id().unwrap() as i32;
    assert!(child.wait().await.unwrap().success());
    let descendant = fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse::<i32>()
        .unwrap();
    assert_eq!(unsafe { libc::kill(descendant, 0) }, 0);

    terminate_descendants_after_leader(pgid).await.unwrap();
    assert_eq!(unsafe { libc::kill(-pgid, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}

#[test]
fn active_natural_exit_classification_is_typed_and_redacted() {
    let (code, message) = classify_active_exit(b"operation not permitted: /private/secret");
    assert_eq!(code, ErrorCode::PermissionDenied);
    assert_eq!(
        message,
        "privileged Mihomo lost a required system permission"
    );
    assert!(!message.contains("/private/secret"));

    let (code, message) = classify_active_exit(b"fatal internal detail");
    assert_eq!(code, ErrorCode::EarlyExit);
    assert_eq!(message, "privileged Mihomo exited unexpectedly");
    assert!(!message.contains("internal detail"));
}

#[derive(Clone, Copy)]
enum ActiveLoopTrigger {
    Stop,
    AppDeath,
    ControlEof,
    LeaseEof,
    NaturalExit,
    PermissionExit,
    RelayCrash,
}

async fn run_active_loop_case(
    trigger: ActiveLoopTrigger,
) -> Result<((ActiveOutcome, Option<u64>, bool), Option<ErrorCode>), String> {
    let root = tempfile::tempdir().unwrap();
    let mut args = args(root.path());
    args.app_pid = match trigger {
        ActiveLoopTrigger::AppDeath => u32::MAX,
        _ => std::process::id(),
    };
    let active_root = root.path().join("active");
    fs::create_dir(&active_root).unwrap();
    let private_socket = root.path().join("private.sock");
    let _private = UnixListener::bind(&private_socket).unwrap();
    let bound = BoundRelay::bind("127.0.0.1:0", private_socket.clone())
        .await
        .unwrap();
    let mut relay = bound.start();

    let (control_stream, mut control_peer) = UnixStream::pair().unwrap();
    let (lease_stream, mut lease_peer) = UnixStream::pair().unwrap();
    let mut control = BufReader::new(control_stream);
    let mut lease = BufReader::new(lease_stream);

    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(match trigger {
            ActiveLoopTrigger::NaturalExit => "exit 7",
            ActiveLoopTrigger::PermissionExit => {
                "echo 'operation not permitted: /private/secret' >&2; exit 13"
            }
            _ => "sleep 30",
        })
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    unsafe {
        command.pre_exec(|| {
            if libc::setpgid(0, 0) == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let mut child = command.spawn().unwrap();
    let pgid = child.id().unwrap() as i32;
    let mut stderr = child.stderr.take().unwrap();

    match trigger {
        ActiveLoopTrigger::Stop => {
            lease_peer
                .write_all(
                    &protocol::encode(&Message::Stop {
                        version: PROTOCOL_VERSION,
                        request_id: 77,
                    })
                    .unwrap(),
                )
                .await
                .unwrap();
        }
        ActiveLoopTrigger::ControlEof => control_peer.shutdown().await.unwrap(),
        ActiveLoopTrigger::LeaseEof => lease_peer.shutdown().await.unwrap(),
        ActiveLoopTrigger::RelayCrash => relay.abort_task(),
        ActiveLoopTrigger::AppDeath
        | ActiveLoopTrigger::NaturalExit
        | ActiveLoopTrigger::PermissionExit => {}
    }

    let controller = ElevatedController {
        address: "127.0.0.1:4567".into(),
        secret: "ef".repeat(32),
    };
    let result = drive_active_lease(
        &args,
        &mut control,
        &mut lease,
        &mut child,
        pgid,
        2,
        1,
        &controller,
        active_root,
        &private_socket,
        &mut relay,
    )
    .await;
    let _ = terminate_group_and_reap(&mut child, pgid).await;
    let _ = relay.stop().await;
    let mut stderr_bytes = Vec::new();
    stderr
        .read_to_end(&mut stderr_bytes)
        .await
        .map_err(|error| format!("failed to read test child stderr: {error}"))?;
    let outcome = result?;
    let classification = outcome.2.then(|| classify_active_exit(&stderr_bytes).0);
    Ok((outcome, classification))
}

#[tokio::test]
async fn active_loop_handles_stop_deaths_typed_exits_and_relay_crash() {
    assert_eq!(
        run_active_loop_case(ActiveLoopTrigger::Stop).await.unwrap(),
        ((ActiveOutcome::Continue, Some(77), false), None)
    );
    assert_eq!(
        run_active_loop_case(ActiveLoopTrigger::AppDeath)
            .await
            .unwrap(),
        ((ActiveOutcome::Shutdown, None, false), None)
    );
    assert_eq!(
        run_active_loop_case(ActiveLoopTrigger::ControlEof)
            .await
            .unwrap(),
        ((ActiveOutcome::Shutdown, None, false), None)
    );
    assert_eq!(
        run_active_loop_case(ActiveLoopTrigger::LeaseEof)
            .await
            .unwrap(),
        ((ActiveOutcome::Continue, None, false), None)
    );
    assert_eq!(
        run_active_loop_case(ActiveLoopTrigger::NaturalExit)
            .await
            .unwrap(),
        (
            (ActiveOutcome::Continue, None, true),
            Some(ErrorCode::EarlyExit)
        )
    );
    assert_eq!(
        run_active_loop_case(ActiveLoopTrigger::PermissionExit)
            .await
            .unwrap(),
        (
            (ActiveOutcome::Continue, None, true),
            Some(ErrorCode::PermissionDenied)
        )
    );
    assert!(run_active_loop_case(ActiveLoopTrigger::RelayCrash)
        .await
        .unwrap_err()
        .contains("controller relay task failed"));
}
