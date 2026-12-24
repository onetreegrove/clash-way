use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Read,
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};

const CODESIGN_PATH: &str = "/usr/bin/codesign";
#[cfg(target_arch = "aarch64")]
const EXPECTED_MIHOMO_SHA256: &str =
    "059cdc6ea7b10b4fdbf61be6541160a833a095f53ba1618aec3363a8c37c0f05";
#[cfg(target_arch = "x86_64")]
const EXPECTED_MIHOMO_SHA256: &str =
    "fd30b232d11f0e3c7e5ac049bbf26bf84d9aeecca5de528eb739a84e2ddb18ed";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BinaryTrustLevel {
    Verified,
    ReducedLocalTrust,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CodeSignatureStatus {
    Valid,
    AdHoc,
    Unsigned,
    Invalid(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CodeSignCommandOutput {
    success: bool,
    stderr: String,
}

trait CodeSignCommandRunner: Send + Sync {
    fn run(&self, arguments: &[&str], executable: &Path) -> Result<CodeSignCommandOutput, String>;
}

struct SystemCodeSignCommandRunner;

pub(crate) trait CodeSignatureVerifier: Send + Sync {
    fn status(&self, executable: &Path) -> Result<CodeSignatureStatus, String>;
}

pub(crate) struct MacCodeSignatureVerifier;

impl CodeSignCommandRunner for SystemCodeSignCommandRunner {
    fn run(&self, arguments: &[&str], executable: &Path) -> Result<CodeSignCommandOutput, String> {
        let output = Command::new(CODESIGN_PATH)
            .args(arguments)
            .arg(executable)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|error| format!("failed to run fixed codesign verifier: {error}"))?;
        Ok(CodeSignCommandOutput {
            success: output.status.success(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnsignedPolicy {
    Reject,
    AllowReduced,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FixedPaths {
    pub(crate) application_executable: PathBuf,
    pub(crate) mihomo_executable: PathBuf,
    pub(crate) source_data_dir: PathBuf,
}

pub(crate) fn resolve_packaged(
    resource_dir: &Path,
    source_data_dir: &Path,
    signature_verifier: &dyn CodeSignatureVerifier,
) -> Result<(FixedPaths, BinaryTrustLevel), String> {
    let application_executable = std::env::current_exe()
        .map_err(|error| format!("failed to resolve current application executable: {error}"))?;
    let mihomo_executable = packaged_mihomo_candidate(resource_dir)?;
    let paths = resolve_fixed_paths(&application_executable, &mihomo_executable, source_data_dir)?;
    let trust = verify_binary_trust(
        &paths,
        signature_verifier,
        UnsignedPolicy::AllowReduced,
        EXPECTED_MIHOMO_SHA256,
    )?;
    if trust == BinaryTrustLevel::ReducedLocalTrust {
        log::warn!(
            "TUN is using reduced local trust for ad-hoc or unsigned code; the packaged Mihomo hash remains pinned"
        );
    }
    Ok((paths, trust))
}

#[cfg(test)]
pub(crate) fn resolve_for_paths(
    application_executable: &Path,
    mihomo_executable: &Path,
    source_data_dir: &Path,
) -> Result<FixedPaths, String> {
    resolve_fixed_paths(application_executable, mihomo_executable, source_data_dir)
}

fn resolve_fixed_paths(
    application_executable: &Path,
    mihomo_executable: &Path,
    source_data_dir: &Path,
) -> Result<FixedPaths, String> {
    reject_symlink_components(source_data_dir, true, "Mihomo source data")?;
    fs::create_dir_all(source_data_dir).map_err(|error| {
        format!(
            "failed to create Mihomo source data directory {}: {error}",
            source_data_dir.display()
        )
    })?;
    Ok(FixedPaths {
        application_executable: validate_executable(application_executable, "application")?,
        mihomo_executable: validate_executable(mihomo_executable, "packaged Mihomo")?,
        source_data_dir: canonical_directory(source_data_dir, "Mihomo source data")?,
    })
}

fn packaged_mihomo_candidate(resource_dir: &Path) -> Result<PathBuf, String> {
    // Tauri removes the target triple from externalBin in both layouts.
    let directory = if resource_dir.ends_with("Resources") {
        resource_dir.with_file_name("MacOS")
    } else {
        resource_dir.to_path_buf()
    };
    let path = directory.join("mihomo");
    if !path.is_file() {
        return Err(format!("missing packaged Mihomo: {}", path.display()));
    }
    Ok(path)
}

pub(crate) fn verified_sidecar(resource_dir: &Path) -> Result<PathBuf, String> {
    let candidate = packaged_mihomo_candidate(resource_dir)?;
    let path = validate_executable(&candidate, "packaged Mihomo")?;
    if sha256_file(&path)? != EXPECTED_MIHOMO_SHA256 {
        return Err("packaged Mihomo SHA-256 mismatch for this architecture".into());
    }
    Ok(path)
}

fn validate_executable(path: &Path, label: &str) -> Result<PathBuf, String> {
    reject_symlink_components(path, false, &format!("{label} executable"))?;
    reject_final_symlink(path, &format!("{label} executable"))?;
    let canonical = path
        .canonicalize()
        .map_err(|error| format!("failed to canonicalize {label} executable: {error}"))?;
    let metadata = canonical
        .metadata()
        .map_err(|error| format!("failed to inspect {label} executable: {error}"))?;
    if !metadata.is_file() {
        return Err(format!(
            "{label} executable is not a regular file: {}",
            canonical.display()
        ));
    }
    let mode = metadata.permissions().mode();
    if mode & 0o111 == 0 {
        return Err(format!(
            "{label} executable has no executable bit: {}",
            canonical.display()
        ));
    }
    if mode & 0o022 != 0 {
        return Err(format!(
            "{label} executable must not be group or world writable: {}",
            canonical.display()
        ));
    }
    Ok(canonical)
}

fn canonical_directory(path: &Path, label: &str) -> Result<PathBuf, String> {
    reject_symlink_components(path, false, &format!("{label} directory"))?;
    reject_final_symlink(path, &format!("{label} directory"))?;
    let canonical = path
        .canonicalize()
        .map_err(|error| format!("failed to canonicalize {label} directory: {error}"))?;
    if !canonical.is_dir() {
        return Err(format!(
            "{label} path is not a directory: {}",
            canonical.display()
        ));
    }
    Ok(canonical)
}

fn reject_final_symlink(path: &Path, label: &str) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("failed to inspect {label} {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() {
        return Err(format!("{label} must not be a symlink: {}", path.display()));
    }
    Ok(())
}

fn reject_symlink_components(
    path: &Path,
    allow_missing_tail: bool,
    label: &str,
) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(format!("{label} path must be absolute: {}", path.display()));
    }
    let mut current = PathBuf::new();
    let mut missing = false;
    for component in path.components() {
        match component {
            Component::RootDir => current.push(Path::new("/")),
            Component::Normal(component) => current.push(component),
            Component::CurDir => continue,
            Component::ParentDir | Component::Prefix(_) => {
                return Err(format!(
                    "{label} path contains a forbidden component: {}",
                    path.display()
                ));
            }
        }
        if missing {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!(
                    "{label} path contains symlink component {}",
                    current.display()
                ));
            }
            Ok(_) => {}
            Err(error) if allow_missing_tail && error.kind() == std::io::ErrorKind::NotFound => {
                missing = true;
            }
            Err(error) => {
                return Err(format!(
                    "failed to lstat {label} component {}: {error}",
                    current.display()
                ));
            }
        }
    }
    Ok(())
}

impl CodeSignatureVerifier for MacCodeSignatureVerifier {
    fn status(&self, executable: &Path) -> Result<CodeSignatureStatus, String> {
        inspect_code_signature(executable, &SystemCodeSignCommandRunner)
    }
}

fn inspect_code_signature(
    executable: &Path,
    runner: &dyn CodeSignCommandRunner,
) -> Result<CodeSignatureStatus, String> {
    let verification = runner.run(&["--verify", "--strict"], executable)?;
    if !verification.success {
        return if verification.stderr.contains("not signed at all") {
            Ok(CodeSignatureStatus::Unsigned)
        } else {
            Ok(CodeSignatureStatus::Invalid(
                verification.stderr.trim().to_string(),
            ))
        };
    }
    let details = runner.run(&["-d", "--verbose=4"], executable)?;
    if !details.success {
        return Ok(CodeSignatureStatus::Invalid(
            "codesign details inspection failed".into(),
        ));
    }
    if details.stderr.contains("Signature=adhoc") || details.stderr.contains("flags=0x20002(adhoc")
    {
        Ok(CodeSignatureStatus::AdHoc)
    } else {
        Ok(CodeSignatureStatus::Valid)
    }
}

pub(crate) fn verify_binary_trust(
    paths: &FixedPaths,
    verifier: &dyn CodeSignatureVerifier,
    unsigned_policy: UnsignedPolicy,
    expected_mihomo_sha256: &str,
) -> Result<BinaryTrustLevel, String> {
    let actual_hash = sha256_file(&paths.mihomo_executable)?;
    if actual_hash != expected_mihomo_sha256 {
        return Err(format!(
            "packaged Mihomo SHA-256 mismatch: expected {expected_mihomo_sha256}, got {actual_hash}"
        ));
    }
    let app = verifier.status(&paths.application_executable)?;
    let mihomo = verifier.status(&paths.mihomo_executable)?;
    let mut reduced = false;
    for (label, status) in [("application", app), ("packaged Mihomo", mihomo)] {
        match status {
            CodeSignatureStatus::Valid => {}
            CodeSignatureStatus::AdHoc => reduced = true,
            CodeSignatureStatus::Unsigned if unsigned_policy == UnsignedPolicy::AllowReduced => {
                reduced = true;
            }
            CodeSignatureStatus::Unsigned => {
                return Err(format!("{label} executable is unsigned"));
            }
            CodeSignatureStatus::Invalid(error) => {
                return Err(format!("{label} code signature is invalid: {error}"));
            }
        }
    }
    Ok(if reduced {
        BinaryTrustLevel::ReducedLocalTrust
    } else {
        BinaryTrustLevel::Verified
    })
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path)
        .map_err(|error| format!("failed to open {} for hashing: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("failed to hash {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::VecDeque,
        os::unix::fs::{symlink, PermissionsExt},
        sync::Mutex,
    };

    fn executable(path: &Path) {
        fs::write(path, b"test executable").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn short_tempdir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("cw-path-")
            .tempdir_in("/private/tmp")
            .unwrap()
    }

    fn make_paths(root: &Path) -> FixedPaths {
        let app = root.join("app");
        let mihomo = root.join("mihomo");
        executable(&app);
        executable(&mihomo);
        resolve_for_paths(&app, &mihomo, &root.join("data")).unwrap()
    }

    #[test]
    fn canonicalizes_fixed_backend_paths() {
        let root = short_tempdir();
        let app = root.path().join("Clash Way");
        let mihomo = root.path().join("mihomo");
        let data = root.path().join("data");
        executable(&app);
        executable(&mihomo);

        let paths = resolve_for_paths(&app, &mihomo, &data).unwrap();
        assert!(paths.application_executable.is_absolute());
        assert!(paths.mihomo_executable.is_absolute());
        assert!(paths.source_data_dir.is_absolute());
        assert_eq!(paths.source_data_dir, data.canonicalize().unwrap());
    }

    #[test]
    fn rejects_symlink_executables() {
        let root = short_tempdir();
        let app = root.path().join("app");
        let mihomo = root.path().join("mihomo");
        let linked = root.path().join("linked-mihomo");
        executable(&app);
        executable(&mihomo);
        symlink(&mihomo, &linked).unwrap();

        let error = resolve_for_paths(&app, &linked, &root.path().join("data")).unwrap_err();
        assert!(error.contains("symlink"));
    }

    #[test]
    fn rejects_group_or_world_writable_executables() {
        let root = short_tempdir();
        let app = root.path().join("app");
        let mihomo = root.path().join("mihomo");
        executable(&app);
        executable(&mihomo);
        fs::set_permissions(&mihomo, fs::Permissions::from_mode(0o777)).unwrap();

        let error = resolve_for_paths(&app, &mihomo, &root.path().join("data")).unwrap_err();
        assert!(error.contains("group or world writable"));
    }

    #[test]
    fn rejects_symlink_in_an_intermediate_component() {
        let root = short_tempdir();
        let real = root.path().join("real");
        let linked = root.path().join("linked");
        fs::create_dir(&real).unwrap();
        symlink(&real, &linked).unwrap();
        let app = real.join("app");
        let mihomo = real.join("mihomo");
        executable(&app);
        executable(&mihomo);

        let error =
            resolve_for_paths(&linked.join("app"), &mihomo, &root.path().join("data")).unwrap_err();
        assert!(error.contains("symlink component"));
    }

    #[test]
    fn resolves_only_the_current_architecture_packaged_binary() {
        let root = short_tempdir();
        let resources = root.path().join("Resources");
        let macos = root.path().join("MacOS");
        fs::create_dir_all(&resources).unwrap();
        fs::create_dir_all(&macos).unwrap();
        let expected = macos.join("mihomo");
        assert!(packaged_mihomo_candidate(&resources).is_err());
        assert_eq!(packaged_mihomo_candidate(&macos).ok(), None);
        executable(&expected);
        assert_eq!(packaged_mihomo_candidate(&resources).unwrap(), expected);
        assert_eq!(packaged_mihomo_candidate(&macos).unwrap(), expected);
    }

    struct FakeSignatureVerifier {
        application: CodeSignatureStatus,
        mihomo: CodeSignatureStatus,
    }

    impl CodeSignatureVerifier for FakeSignatureVerifier {
        fn status(&self, executable: &Path) -> Result<CodeSignatureStatus, String> {
            if executable
                .file_name()
                .is_some_and(|name| name.to_string_lossy().contains("mihomo"))
            {
                Ok(self.mihomo.clone())
            } else {
                Ok(self.application.clone())
            }
        }
    }

    #[test]
    fn compile_time_sidecar_hash_matches_bundled_architecture_binary() {
        let target = if cfg!(target_arch = "aarch64") {
            "aarch64-apple-darwin"
        } else {
            "x86_64-apple-darwin"
        };
        let bundled = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("bin")
            .join(format!("mihomo-{target}"));
        assert_eq!(sha256_file(&bundled).unwrap(), EXPECTED_MIHOMO_SHA256);
    }

    #[test]
    fn binary_trust_only_marks_formally_valid_signatures_as_verified() {
        let root = short_tempdir();
        let paths = make_paths(root.path());
        let expected_hash = sha256_file(&paths.mihomo_executable).unwrap();
        let valid = FakeSignatureVerifier {
            application: CodeSignatureStatus::Valid,
            mihomo: CodeSignatureStatus::Valid,
        };
        assert_eq!(
            verify_binary_trust(&paths, &valid, UnsignedPolicy::Reject, &expected_hash).unwrap(),
            BinaryTrustLevel::Verified
        );

        let adhoc = FakeSignatureVerifier {
            application: CodeSignatureStatus::AdHoc,
            mihomo: CodeSignatureStatus::AdHoc,
        };
        assert_eq!(
            verify_binary_trust(&paths, &adhoc, UnsignedPolicy::Reject, &expected_hash).unwrap(),
            BinaryTrustLevel::ReducedLocalTrust
        );

        let unsigned = FakeSignatureVerifier {
            application: CodeSignatureStatus::Unsigned,
            mihomo: CodeSignatureStatus::Unsigned,
        };
        assert!(
            verify_binary_trust(&paths, &unsigned, UnsignedPolicy::Reject, &expected_hash)
                .unwrap_err()
                .contains("unsigned")
        );
        assert_eq!(
            verify_binary_trust(
                &paths,
                &unsigned,
                UnsignedPolicy::AllowReduced,
                &expected_hash
            )
            .unwrap(),
            BinaryTrustLevel::ReducedLocalTrust
        );
    }

    #[test]
    fn binary_trust_rejects_hash_mismatch_and_invalid_signature() {
        let root = short_tempdir();
        let paths = make_paths(root.path());
        let invalid = FakeSignatureVerifier {
            application: CodeSignatureStatus::AdHoc,
            mihomo: CodeSignatureStatus::Invalid("altered code directory".into()),
        };
        assert!(
            verify_binary_trust(&paths, &invalid, UnsignedPolicy::AllowReduced, "wrong")
                .unwrap_err()
                .contains("SHA-256 mismatch")
        );
        let expected_hash = sha256_file(&paths.mihomo_executable).unwrap();
        assert!(verify_binary_trust(
            &paths,
            &invalid,
            UnsignedPolicy::AllowReduced,
            &expected_hash,
        )
        .unwrap_err()
        .contains("signature is invalid"));
    }

    struct FakeCodeSignCommandRunner {
        outputs: Mutex<VecDeque<CodeSignCommandOutput>>,
        calls: Mutex<Vec<Vec<String>>>,
    }

    impl CodeSignCommandRunner for FakeCodeSignCommandRunner {
        fn run(
            &self,
            arguments: &[&str],
            _executable: &Path,
        ) -> Result<CodeSignCommandOutput, String> {
            self.calls.lock().unwrap().push(
                arguments
                    .iter()
                    .map(|argument| argument.to_string())
                    .collect(),
            );
            self.outputs
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| "unexpected codesign invocation".into())
        }
    }

    #[test]
    fn codesign_details_failure_is_fail_closed_through_injected_runner() {
        let runner = FakeCodeSignCommandRunner {
            outputs: Mutex::new(VecDeque::from([
                CodeSignCommandOutput {
                    success: true,
                    stderr: String::new(),
                },
                CodeSignCommandOutput {
                    success: false,
                    stderr: "details failed".into(),
                },
            ])),
            calls: Mutex::new(Vec::new()),
        };
        let status = inspect_code_signature(Path::new("/fixed/app"), &runner).unwrap();
        assert!(
            matches!(status, CodeSignatureStatus::Invalid(message) if message.contains("details"))
        );
        assert_eq!(runner.calls.lock().unwrap().len(), 2);
    }
}
