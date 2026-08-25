use super::{lifecycle::SupervisorArgs, protocol::MAX_CONFIG_BYTES};
use serde_yaml::Value;
use std::{
    collections::HashSet,
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::{OpenOptionsExt, PermissionsExt},
    },
    path::{Component, Path, PathBuf},
};

const MAX_ASSET_FILES: usize = 512;
const MAX_ASSET_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TOTAL_ASSET_BYTES: u64 = 512 * 1024 * 1024;
const MAX_EXTERNAL_UI_DEPTH: usize = 16;
const MAX_EXTERNAL_UI_DIRECTORIES: usize = 128;
const MAX_EXTERNAL_UI_ENTRIES: usize = 1024;
const ROOT_ASSETS: &[&str] = &[
    "ASN.mmdb",
    "Country.mmdb",
    "GeoIP.dat",
    "GeoSite.dat",
    "country.mmdb",
    "geoip.dat",
    "geosite.dat",
];

#[derive(Clone, Debug)]
pub(crate) struct StagedRootConfig {
    pub(crate) path: PathBuf,
    pub(crate) root: PathBuf,
    pub(crate) revision: u64,
    pub(crate) serialized: String,
}

pub(crate) fn stage_root_config(
    args: &SupervisorArgs,
    config: &str,
    revision: u64,
) -> Result<StagedRootConfig, String> {
    if config.is_empty() || config.len() > MAX_CONFIG_BYTES || revision == 0 {
        return Err("invalid bounded TUN runtime configuration".into());
    }
    let mut value: Value = serde_yaml::from_str(config)
        .map_err(|error| format!("invalid TUN runtime YAML: {error}"))?;
    if !value.is_mapping() {
        return Err("TUN runtime configuration must be a mapping".into());
    }
    let revisions = args.privileged_data_dir.join("revisions");
    create_private_directory_if_missing(&revisions)?;
    let revision_root = revisions.join(format!("revision-{revision}-{}", random_hex(8)?));
    fs::create_dir(&revision_root)
        .map_err(|error| format!("failed to create isolated TUN revision: {error}"))?;
    let result = fs::set_permissions(&revision_root, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("failed to protect isolated TUN revision: {error}"))
        .and_then(|_| stage_into_revision(args, &mut value, revision, &revision_root));
    finish_candidate_stage(result, &revision_root)
}

fn finish_candidate_stage<T>(result: Result<T, String>, revision_root: &Path) -> Result<T, String> {
    match result {
        Ok(value) => Ok(value),
        Err(error) => match remove_candidate_tree(revision_root) {
            Ok(()) => Err(error),
            Err(cleanup) => Err(format!(
                "{error}; TUN candidate cleanup is uncertain and the supervisor must stop: {cleanup}"
            )),
        },
    }
}

fn stage_into_revision(
    args: &SupervisorArgs,
    value: &mut Value,
    revision: u64,
    revision_root: &Path,
) -> Result<StagedRootConfig, String> {
    let asset_root = revision_root.join("assets");
    let runtime_root = revision_root.join("runtime");
    fs::create_dir(&asset_root).map_err(|error| error.to_string())?;
    fs::create_dir(&runtime_root).map_err(|error| error.to_string())?;
    fs::set_permissions(&asset_root, fs::Permissions::from_mode(0o700))
        .map_err(|error| error.to_string())?;
    fs::set_permissions(&runtime_root, fs::Permissions::from_mode(0o700))
        .map_err(|error| error.to_string())?;

    let mut files = HashSet::new();
    let mut directories = HashSet::new();
    super::schema::collect_schema_paths(value, &mut files, &mut directories, &asset_root)?;
    for root_asset in ROOT_ASSETS {
        if args.source_data_dir.join(root_asset).is_file() {
            files.insert(PathBuf::from(root_asset));
        }
    }
    let mut walk = WalkBudget::default();
    for directory in directories {
        collect_directory_files(&args.source_data_dir, &directory, &mut files, 0, &mut walk)?;
    }
    if files.len() > MAX_ASSET_FILES {
        return Err("TUN asset count exceeds the fixed limit".into());
    }
    let mut total = 0_u64;
    for relative in files {
        let copied = copy_regular_asset(&args.source_data_dir, &asset_root, &relative)?;
        total = total
            .checked_add(copied)
            .ok_or_else(|| "TUN asset size overflow".to_string())?;
        if total > MAX_TOTAL_ASSET_BYTES {
            return Err("TUN assets exceed the total byte limit".into());
        }
    }
    let serialized = serde_yaml::to_string(value)
        .map_err(|error| format!("failed to serialize root runtime configuration: {error}"))?;
    let path = runtime_root.join("config.yaml");
    atomic_write(&path, serialized.as_bytes())?;
    Ok(StagedRootConfig {
        path,
        root: revision_root.to_path_buf(),
        revision,
        serialized,
    })
}

fn create_private_directory_if_missing(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(format!(
            "TUN revision base is not a real directory: {}",
            path.display()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(path)
                .map_err(|error| format!("failed to create TUN revision base: {error}"))?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                .map_err(|error| error.to_string())
        }
        Err(error) => Err(format!("failed to inspect TUN revision base: {error}")),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ElevatedController {
    pub(crate) address: String,
    pub(crate) secret: String,
}

pub(crate) fn elevated_controller(config: &str) -> Result<ElevatedController, String> {
    let value: Value = serde_yaml::from_str(config)
        .map_err(|error| format!("invalid elevated runtime YAML: {error}"))?;
    for forbidden in ["external-controller-unix", "external-controller-tls"] {
        if value.get(forbidden).is_some() {
            return Err(format!("elevated runtime forbids {forbidden}"));
        }
    }
    let address = value
        .get("external-controller")
        .and_then(Value::as_str)
        .ok_or_else(|| "elevated runtime requires external-controller".to_string())?;
    let socket = address
        .parse::<std::net::SocketAddr>()
        .map_err(|_| "elevated controller must be a socket address".to_string())?;
    if socket.ip() != std::net::Ipv4Addr::LOCALHOST || socket.port() == 0 {
        return Err("elevated controller must use a non-zero loopback port".into());
    }
    let secret = value
        .get("secret")
        .and_then(Value::as_str)
        .filter(|secret| secret.len() == 64 && secret.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| "elevated runtime requires a 256-bit generation secret".to_string())?;
    Ok(ElevatedController {
        address: address.to_string(),
        secret: secret.to_string(),
    })
}

pub(crate) fn activate_root_config(
    args: &SupervisorArgs,
    staged: &StagedRootConfig,
) -> Result<PathBuf, String> {
    let marker = args.privileged_runtime_dir.join("active-revision");
    atomic_write(&marker, staged.root.as_os_str().as_encoded_bytes())?;
    Ok(staged.path.clone())
}

pub(crate) fn discard_root_candidate(staged: &StagedRootConfig) -> Result<(), String> {
    remove_candidate_tree(&staged.root)
}

fn remove_candidate_tree(root: &Path) -> Result<(), String> {
    match fs::remove_dir_all(root) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "failed to remove isolated TUN candidate {}: {error}",
            root.display()
        )),
    }
}

pub(crate) fn normalize_relative(value: &str) -> Result<PathBuf, String> {
    let path = Path::new(value);
    if path.is_absolute() || value.is_empty() {
        return Err("root Mihomo asset path must be a non-empty relative path".into());
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(component) => normalized.push(component),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "root Mihomo asset path escapes its data directory: {value}"
                ));
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err("root Mihomo asset path is empty".into());
    }
    Ok(normalized)
}

#[derive(Default)]
struct WalkBudget {
    directories: usize,
    entries: usize,
}

fn collect_directory_files(
    source_root: &Path,
    relative: &Path,
    files: &mut HashSet<PathBuf>,
    depth: usize,
    budget: &mut WalkBudget,
) -> Result<(), String> {
    if depth > MAX_EXTERNAL_UI_DEPTH {
        return Err("external UI tree exceeds the maximum depth".into());
    }
    budget.directories += 1;
    if budget.directories > MAX_EXTERNAL_UI_DIRECTORIES {
        return Err("external UI tree exceeds the directory limit".into());
    }
    let directory = source_root.join(relative);
    let metadata = fs::symlink_metadata(&directory)
        .map_err(|error| format!("failed to inspect external UI directory: {error}"))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err("external UI asset must be a real directory".into());
    }
    for entry in fs::read_dir(&directory).map_err(|error| error.to_string())? {
        budget.entries += 1;
        if budget.entries > MAX_EXTERNAL_UI_ENTRIES {
            return Err("external UI tree exceeds the entry limit".into());
        }
        let entry = entry.map_err(|error| error.to_string())?;
        let child_relative = relative.join(entry.file_name());
        let metadata = fs::symlink_metadata(entry.path()).map_err(|error| error.to_string())?;
        if metadata.file_type().is_symlink() {
            return Err("external UI tree must not contain symlinks".into());
        }
        if metadata.is_dir() {
            collect_directory_files(source_root, &child_relative, files, depth + 1, budget)?;
        } else if metadata.is_file() {
            files.insert(child_relative);
        } else {
            return Err("external UI tree contains a non-regular entry".into());
        }
        if files.len() > MAX_ASSET_FILES {
            return Err("TUN asset count exceeds the fixed limit".into());
        }
    }
    Ok(())
}

fn copy_regular_asset(
    source_root: &Path,
    destination_root: &Path,
    relative: &Path,
) -> Result<u64, String> {
    let source = openat_regular(source_root, relative)?;
    let bytes = read_bounded_asset(source, relative, MAX_ASSET_BYTES)?;
    let destination = destination_root.join(relative);
    fs::create_dir_all(
        destination
            .parent()
            .ok_or_else(|| "asset destination has no parent".to_string())?,
    )
    .map_err(|error| error.to_string())?;
    atomic_write(&destination, &bytes)?;
    Ok(bytes.len() as u64)
}

fn read_bounded_asset<R: Read>(reader: R, relative: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > limit {
        return Err(format!(
            "TUN asset exceeds the per-file byte limit: {}",
            relative.display()
        ));
    }
    Ok(bytes)
}

fn openat_regular(root: &Path, relative: &Path) -> Result<File, String> {
    let root = CString::new(root.as_os_str().as_encoded_bytes())
        .map_err(|_| "asset root contains NUL".to_string())?;
    let descriptor = unsafe {
        libc::open(
            root.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if descriptor < 0 {
        return Err(format!(
            "failed to open asset root: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut descriptor = unsafe { OwnedFd::from_raw_fd(descriptor) };
    let components = relative.components().collect::<Vec<_>>();
    for (index, component) in components.iter().enumerate() {
        let Component::Normal(component) = component else {
            return Err("invalid asset component".into());
        };
        let component = CString::new(component.as_encoded_bytes())
            .map_err(|_| "asset component contains NUL".to_string())?;
        let final_component = index + 1 == components.len();
        let flags = libc::O_RDONLY
            | libc::O_CLOEXEC
            | libc::O_NOFOLLOW
            | if final_component {
                libc::O_NONBLOCK
            } else {
                libc::O_DIRECTORY
            };
        let next = unsafe { libc::openat(descriptor.as_raw_fd(), component.as_ptr(), flags) };
        if next < 0 {
            return Err(format!(
                "failed to securely open asset: {}",
                std::io::Error::last_os_error()
            ));
        }
        let next = unsafe { OwnedFd::from_raw_fd(next) };
        if final_component {
            let file = File::from(next);
            let metadata = file.metadata().map_err(|error| error.to_string())?;
            if !metadata.is_file() {
                return Err("TUN asset is not a regular file".into());
            }
            return Ok(file);
        }
        descriptor = next;
    }
    Err("TUN asset path has no final component".into())
}

fn atomic_write(destination: &Path, bytes: &[u8]) -> Result<(), String> {
    let temporary =
        destination.with_extension(format!("tmp-{}-{}", std::process::id(), random_hex(4)?));
    let result = (|| {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|error| format!("failed to create root-owned asset: {error}"))?;
        file.write_all(bytes).map_err(|error| error.to_string())?;
        file.sync_all().map_err(|error| error.to_string())?;
        fs::rename(&temporary, destination).map_err(|error| error.to_string())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn random_hex(bytes: usize) -> Result<String, String> {
    let mut random = vec![0_u8; bytes];
    getrandom::getrandom(&mut random)
        .map_err(|error| format!("failed to create revision id: {error}"))?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Cursor, os::unix::fs::symlink, time::Duration};

    fn args(root: &Path) -> SupervisorArgs {
        let data = root.join("root-data");
        let runtime = data.join("runtime");
        fs::create_dir_all(&runtime).unwrap();
        fs::create_dir_all(root.join("source/providers")).unwrap();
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
    fn stages_assets_inside_one_revision_and_rewrites_config_to_it() {
        let root = tempfile::tempdir().unwrap();
        let args = args(root.path());
        fs::write(args.source_data_dir.join("providers/a.yaml"), "proxies: []").unwrap();
        let staged = stage_root_config(
            &args,
            "proxy-providers:\n  a:\n    path: ./providers/a.yaml\n",
            4,
        )
        .unwrap();
        let expected = staged.root.join("assets/providers/a.yaml");
        assert!(expected.is_file());
        assert!(staged.serialized.contains(expected.to_str().unwrap()));
        assert!(!args.privileged_data_dir.join("providers/a.yaml").exists());
    }

    #[test]
    fn staging_preserves_wireguard_material_and_copies_ssh_private_key() {
        let root = tempfile::tempdir().unwrap();
        let args = args(root.path());
        fs::create_dir_all(args.source_data_dir.join("keys")).unwrap();
        fs::write(
            args.source_data_dir.join("keys/id_ed25519"),
            "-----BEGIN OPENSSH PRIVATE KEY-----\ntest\n-----END OPENSSH PRIVATE KEY-----\n",
        )
        .unwrap();
        let wireguard_key = "u7vL/4Aq7+vZQ6nCSF2oV69GdL3NwXxYz0pR8sT1u2A=";

        let staged = stage_root_config(
            &args,
            &format!(
                "proxies:\n  - name: wg\n    type: wireguard\n    private-key: '{wireguard_key}'\n  - name: shell\n    type: ssh\n    private-key: keys/id_ed25519\n"
            ),
            5,
        )
        .unwrap();

        let parsed: Value = serde_yaml::from_str(&staged.serialized).unwrap();
        assert_eq!(parsed["proxies"][0]["private-key"], wireguard_key);
        assert_eq!(
            parsed["proxies"][1]["private-key"].as_str().unwrap(),
            staged.root.join("assets/keys/id_ed25519").to_str().unwrap()
        );
        assert!(staged.root.join("assets/keys/id_ed25519").is_file());
    }

    #[test]
    fn failure_removes_only_its_candidate_revision() {
        let root = tempfile::tempdir().unwrap();
        let args = args(root.path());
        let active = args
            .privileged_data_dir
            .join("revisions/active-old/assets/providers/a.yaml");
        fs::create_dir_all(active.parent().unwrap()).unwrap();
        fs::write(&active, "old").unwrap();
        fs::write(root.path().join("outside"), "x").unwrap();
        symlink(
            root.path().join("outside"),
            args.source_data_dir.join("providers/link"),
        )
        .unwrap();
        assert!(stage_root_config(
            &args,
            "rule-providers:\n  x:\n    path: providers/link\n",
            2
        )
        .is_err());
        assert_eq!(fs::read_to_string(active).unwrap(), "old");
        assert_eq!(
            fs::read_dir(args.privileged_data_dir.join("revisions"))
                .unwrap()
                .count(),
            1
        );
    }

    #[test]
    fn bounded_reader_counts_actual_bytes_not_metadata() {
        assert_eq!(
            read_bounded_asset(Cursor::new(vec![1; 8]), Path::new("a"), 8)
                .unwrap()
                .len(),
            8
        );
        assert!(
            read_bounded_asset(Cursor::new(vec![1; 9]), Path::new("growing"), 8)
                .unwrap_err()
                .contains("byte limit")
        );
    }

    #[test]
    fn final_open_rejects_fifo_without_blocking() {
        let root = tempfile::tempdir().unwrap();
        let fifo = root.path().join("asset.fifo");
        let fifo_path = CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_path.as_ptr(), 0o600) }, 0);

        let started = std::time::Instant::now();
        let error = openat_regular(root.path(), Path::new("asset.fifo")).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(error.contains("not a regular file"));
    }

    #[test]
    fn candidate_cleanup_failure_is_propagated_as_fatal() {
        let root = tempfile::tempdir().unwrap();
        let candidate_file = root.path().join("candidate-is-a-file");
        fs::write(&candidate_file, b"not a directory").unwrap();

        let error = finish_candidate_stage::<()>(Err("staging failed".into()), &candidate_file)
            .unwrap_err();
        assert!(error.contains("staging failed"));
        assert!(error.contains("cleanup is uncertain"));
        assert!(candidate_file.exists());
    }

    #[test]
    fn external_ui_rejects_deep_and_directory_heavy_empty_trees() {
        let root = tempfile::tempdir().unwrap();
        let args = args(root.path());
        let mut deep = args.source_data_dir.join("deep");
        fs::create_dir(&deep).unwrap();
        for _ in 0..=MAX_EXTERNAL_UI_DEPTH {
            deep = deep.join("d");
            fs::create_dir(&deep).unwrap();
        }
        assert!(stage_root_config(&args, "external-ui: deep\n", 1)
            .unwrap_err()
            .contains("depth"));

        let many = args.source_data_dir.join("many");
        fs::create_dir(&many).unwrap();
        for index in 0..MAX_EXTERNAL_UI_DIRECTORIES {
            fs::create_dir(many.join(format!("d{index}"))).unwrap();
        }
        assert!(stage_root_config(&args, "external-ui: many\n", 2)
            .unwrap_err()
            .contains("directory limit"));
    }
}
