use super::{
    authorization::PeerCredentials,
    lifecycle::{
        parse_internal_mode, partial_session_creation_error, test_support, InternalMode, LeaseArgs,
        PendingLease, SupervisorArgs,
    },
};
use std::{
    ffi::OsString,
    fs,
    os::unix::fs::{symlink, MetadataExt, PermissionsExt},
    path::Path,
    time::{Duration, Instant},
};

fn args(base: &Path, uid: u32) -> SupervisorArgs {
    let namespace = base.join(format!("session-{uid}-10-1122334455667788"));
    SupervisorArgs {
        socket_path: namespace.join("supervisor.sock"),
        nonce_hash: "hash".into(),
        app_pid: 10,
        app_uid: uid,
        mihomo_executable: base.join("mihomo"),
        source_data_dir: base.join("source"),
        privileged_data_dir: namespace.join("data"),
        privileged_runtime_dir: namespace.join("data/runtime"),
    }
}

#[test]
fn parser_accepts_only_fixed_internal_argument_shapes() {
    let socket =
        "/private/var/run/com.clash-way.app/session-501-42-1122334455667788/supervisor.sock";
    let lease =
        parse_internal_mode(["app", "--tun-core-lease", "--socket", socket].map(OsString::from))
            .unwrap();
    assert_eq!(
        lease,
        Some(InternalMode::Lease(LeaseArgs {
            socket_path: socket.into()
        }))
    );
    assert!(parse_internal_mode(
        ["app", "--tun-core-lease", "--socket", socket, "--exec", "x"].map(OsString::from)
    )
    .is_err());
    assert!(parse_internal_mode(
        ["app", "--tun-core-lease", "--socket", "/tmp/fake"].map(OsString::from)
    )
    .is_err());
    assert_eq!(
        parse_internal_mode(["app", "--ordinary"].map(OsString::from)).unwrap(),
        None
    );
}

#[test]
fn lease_token_is_pid_uid_bound_single_use_and_expires() {
    let token = "11".repeat(32);
    let now = Instant::now();
    let mut slot = Some(PendingLease::new_at(44, &token, now).unwrap());
    assert!(!PendingLease::consume_at(
        &mut slot,
        PeerCredentials { uid: 501, pid: 45 },
        501,
        45,
        501,
        &token,
        now
    ));
    assert!(!PendingLease::consume_at(
        &mut slot,
        PeerCredentials { uid: 501, pid: 44 },
        501,
        44,
        501,
        &"22".repeat(32),
        now
    ));
    assert!(PendingLease::consume_at(
        &mut slot,
        PeerCredentials { uid: 501, pid: 44 },
        501,
        44,
        501,
        &token,
        now
    ));
    assert!(!PendingLease::consume_at(
        &mut slot,
        PeerCredentials { uid: 501, pid: 44 },
        501,
        44,
        501,
        &token,
        now
    ));
    let mut expired = Some(PendingLease::new_at(44, &token, now).unwrap());
    assert!(!PendingLease::consume_at(
        &mut expired,
        PeerCredentials { uid: 501, pid: 44 },
        501,
        44,
        501,
        &token,
        now + Duration::from_secs(11)
    ));
    assert!(expired.is_none());
}

#[test]
fn session_tree_rederives_namespace_and_is_exclusive() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("run-base");
    fs::create_dir(&base).unwrap();
    fs::set_permissions(&base, fs::Permissions::from_mode(0o711)).unwrap();
    let owner = fs::metadata(&base).unwrap().uid();
    let args = args(&base, owner);
    test_support::create_tree(&args, &base, owner).unwrap();
    assert_eq!(
        fs::metadata(args.socket_path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o711
    );
    assert_eq!(
        fs::metadata(&args.privileged_data_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert!(test_support::create_tree(&args, &base, owner)
        .unwrap_err()
        .contains("already exists"));

    let mut escaped = args.clone();
    escaped.socket_path = root.path().join("other/supervisor.sock");
    assert!(test_support::validate_layout(&escaped, &base).is_err());
}

#[test]
fn unsafe_base_and_preexisting_symlink_fail_closed_without_deletion() {
    let root = tempfile::tempdir().unwrap();
    let real = root.path().join("real");
    let linked = root.path().join("linked");
    fs::create_dir(&real).unwrap();
    symlink(&real, &linked).unwrap();
    let uid = fs::metadata(&real).unwrap().uid();
    let linked_args = args(&linked, uid);
    assert!(test_support::create_tree(&linked_args, &linked, uid).is_err());
    assert!(real.is_dir());

    fs::set_permissions(&real, fs::Permissions::from_mode(0o733)).unwrap();
    let unsafe_args = args(&real, uid);
    assert!(test_support::create_tree(&unsafe_args, &real, uid).is_err());
    assert!(real.is_dir());
}

#[test]
fn partial_session_creation_reports_cleanup_uncertainty() {
    assert_eq!(
        partial_session_creation_error("permission setup failed".into(), Ok(())),
        "permission setup failed"
    );
    let error = partial_session_creation_error(
        "permission setup failed".into(),
        Err("remove denied".into()),
    );
    assert!(error.contains("permission setup failed"));
    assert!(error.contains("namespace cleanup is uncertain"));
    assert!(error.contains("remove denied"));
}
