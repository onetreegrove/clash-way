use super::*;
use crate::{core::CoreStatus, network::bounded, sys::SystemProxyState};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashSet},
    io::Read,
    time::Duration,
};
use tauri::Manager;

const LIMIT: usize = 32 * 1024 * 1024;
const JOURNAL: &str = ".restore-rollback.json";
const GIST_FILE: &str = "clash-way.age.b64";
type Changes = BTreeMap<String, Option<String>>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    version: u32,
    app: Value,
    mihomo: Value,
    index: Value,
    overrides: Value,
    base: Option<String>,
    profiles: BTreeMap<String, String>,
}

fn redirected(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        // Directory junctions can redirect a cleanup outside the application directory.
        fs::symlink_metadata(path)
            .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
    }
    #[cfg(not(windows))]
    path.is_symlink()
}

fn read_optional(root: &Path, name: &str) -> Result<Option<String>, String> {
    let path = root.join(name);
    if path.parent().is_some_and(redirected) || redirected(&path) {
        return Err("Symbolic links cannot be backed up or restored".into());
    }
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Ok(m) if m.is_file() && m.len() <= LIMIT as u64 => fs::read_to_string(path)
            .map(Some)
            .map_err(|e| e.to_string()),
        _ => Err(format!("Invalid or oversized file {name}")),
    }
}

fn snapshot(state: &ProfileState, config: &ConfigState) -> Result<Archive, String> {
    let index = config.profile_index()?;
    validate_profile_index(&index)?;
    let mut overrides = state.editable_overrides(config.override_index()?, None)?;
    let mut profiles = BTreeMap::new();
    let mut size = 0;
    for item in index["items"].as_array().ok_or("Invalid index")? {
        let id = item["id"].as_str().ok_or("Missing ID")?;
        let source =
            read_optional(&state.root, &format!("profiles/{id}.yaml"))?.ok_or("Missing profile")?;
        size += source.len();
        if size > LIMIT {
            return Err("Backup exceeds 32 MiB".into());
        }
        profiles.insert(id.to_owned(), source);
        overrides = state.editable_overrides(overrides, Some(id))?;
    }
    state.validate_catalog(&overrides)?;
    let (mut app, mut mihomo) = config.backup_settings()?;
    if let Some(fields) = app.as_object_mut() {
        for key in [
            "webdavPassword",
            "gistAgeSecretKey",
            "githubToken",
            "gistToken",
        ] {
            fields.remove(key);
        }
    }
    if let Some(fields) = mihomo.as_object_mut() {
        fields.remove("secret");
    }
    Ok(Archive {
        version: 1,
        app,
        mihomo,
        index,
        overrides,
        base: read_optional(&state.root, "overrides/base.yaml")?,
        profiles,
    })
}

fn yaml(value: &Value) -> Result<Option<String>, String> {
    serde_yaml::to_string(value)
        .map(Some)
        .map_err(|e| e.to_string())
}
impl Archive {
    fn stage(mut self) -> Result<(Changes, Value), String> {
        if self.version != 1
            || !self.app.is_object()
            || !self.mihomo.is_object()
            || !self.overrides.is_object()
        {
            return Err("Unsupported backup".into());
        }
        validate_profile_index(&self.index)?;
        if !self.index["current"].is_null() && !self.index["current"].is_string() {
            return Err("Invalid selection".into());
        }
        for (obj, key) in [(&mut self.app, "sysProxy"), (&mut self.mihomo, "tun")] {
            if !obj[key].is_object() {
                obj[key] = json!({});
            }
            obj[key]["enable"] = false.into();
        }
        strip_runtime_owned_fields(&mut self.mihomo);
        for item in self.overrides["items"]
            .as_array_mut()
            .ok_or("Missing override list")?
        {
            if !item["file"].is_string() {
                return Err("Incomplete override".into());
            }
            if item["ext"] == "js" {
                item["trusted"] = false.into();
            }
        }
        let mut changes = Changes::new();
        let mut seen = HashSet::from(["index".to_string()]);
        let items = self.index["items"]
            .as_array()
            .ok_or("Missing profile list")?;
        if self.profiles.len() != items.len() || items.len() > 4096 {
            return Err("Profile count mismatch".into());
        }
        let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let stage = ProfileState::new(temp.path().into());
        let settings = ConfigState::new(temp.path().into());
        for item in items {
            let id = item["id"].as_str().ok_or("Missing ID")?;
            if !seen.insert(id.to_ascii_lowercase()) {
                return Err("Conflicting profile ID".into());
            }
            let text = self.profiles.remove(id).ok_or("Missing profile file")?;
            let content = serialize_profile_yaml(parse_profile_yaml(&text, id)?, id)?;
            changes.insert(format!("profiles/{id}.yaml"), Some(content));
            if !cfg!(windows) || !id.eq_ignore_ascii_case("default") {
                changes.insert(format!("rules/{id}.yaml"), None);
            }
        }
        changes.insert("rules/default.yaml".into(), None);
        changes.insert("overrides/base.yaml".into(), self.base);
        changes.insert("config/app.yaml".into(), yaml(&self.app)?);
        changes.insert("config/mihomo.yaml".into(), yaml(&self.mihomo)?);
        changes.insert("overrides/index.yaml".into(), yaml(&self.overrides)?);
        changes.insert("profiles/index.yaml".into(), yaml(&self.index)?);
        apply(temp.path(), &changes)?;
        stage.validate_catalog(&self.overrides)?;
        let runtime = stage.selected_runtime_config(&settings)?;
        Ok((changes, runtime))
    }
}

fn apply(root: &Path, changes: &Changes) -> Result<(), String> {
    for (name, text) in changes {
        if !matches!(
            name.as_str(),
            "config/app.yaml"
                | "config/mihomo.yaml"
                | "overrides/index.yaml"
                | "overrides/base.yaml"
        ) {
            let id = name
                .strip_prefix("profiles/")
                .or_else(|| name.strip_prefix("rules/"))
                .and_then(|s| s.strip_suffix(".yaml"))
                .ok_or("Invalid restore path")?;
            validate_profile_id(id)?;
        }
        let path = root.join(name);
        if redirected(&path) || path.parent().is_some_and(redirected) {
            return Err("Invalid restore destination".into());
        }
        match text {
            Some(content) => atomic_write(&path, content.as_bytes())?,
            None if path.exists() => fs::remove_file(path).map_err(|e| e.to_string())?,
            None => {}
        }
    }
    Ok(())
}

pub(crate) fn recover(root: &Path) -> Result<(), String> {
    let path = root.join(JOURNAL);
    if !path.try_exists().map_err(|e| e.to_string())? {
        return Ok(());
    }
    if path.is_symlink() || !path.is_file() {
        return Err("Invalid restore journal".into());
    }
    let rollback: Changes =
        serde_json::from_reader(fs::File::open(&path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    apply(root, &rollback)?;
    fs::remove_file(path).map_err(|e| e.to_string())
}

// Only a full restore owns the old index. Ordinary profile edits use publish()
// too and must never remove files omitted from their partial change sets.
#[cfg(windows)]
fn include_replaced_profiles(root: &Path, changes: &mut Changes) -> Result<(), String> {
    let Some(text) = read_optional(root, "profiles/index.yaml")? else {
        return Ok(());
    };
    // A backup must still be usable to repair a corrupt index. Without a
    // trustworthy list of managed files, leave unrecognized files untouched.
    let Ok(index) = serde_yaml::from_str::<Value>(&text) else {
        return Ok(());
    };
    if validate_profile_index(&index).is_err() {
        return Ok(());
    }
    let mut planned: HashSet<_> = changes
        .keys()
        .map(|path| path.to_ascii_lowercase())
        .collect();
    for item in index["items"].as_array().ok_or("Invalid index")? {
        let id = item["id"].as_str().ok_or("Missing ID")?;
        if id.eq_ignore_ascii_case("index") {
            continue;
        }
        for dir in ["profiles", "rules"] {
            let path = format!("{dir}/{id}.yaml");
            if planned.insert(path.to_ascii_lowercase()) {
                changes.insert(path, None);
            }
        }
    }
    Ok(())
}

fn publish_restore(root: &Path, changes: Changes) -> Result<(), String> {
    #[cfg(windows)]
    let changes = {
        recover(root)?;
        let mut changes = changes;
        include_replaced_profiles(root, &mut changes)?;
        changes
    };
    publish(root, &changes)
}

pub(crate) fn publish(root: &Path, changes: &Changes) -> Result<(), String> {
    publish_with(root, changes, apply)
}

fn publish_with(
    root: &Path,
    changes: &Changes,
    write: impl FnOnce(&Path, &Changes) -> Result<(), String>,
) -> Result<(), String> {
    recover(root)?;
    let mut previous = Changes::new();
    let mut total = 0;
    for name in changes.keys() {
        let text = read_optional(root, name)?;
        total += text.as_ref().map_or(0, String::len);
        if total > LIMIT * 3 {
            return Err("Rollback snapshot too large".into());
        }
        previous.insert(name.clone(), text);
    }
    let journal = root.join(JOURNAL);
    atomic_write(
        &journal,
        &serde_json::to_vec(&previous).map_err(|e| e.to_string())?,
    )?;
    if let Err(error) =
        write(root, changes).and_then(|_| fs::remove_file(journal).map_err(|e| e.to_string()))
    {
        recover(root)?;
        return Err(error);
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct Options {
    target: String,
    location: String,
    user: String,
    token: String,
    password: String,
    restore: bool,
}

fn encrypt(data: Archive, password: String) -> Result<Vec<u8>, String> {
    let plain = serde_json::to_vec(&data).map_err(|e| e.to_string())?;
    if plain.len() > LIMIT - 65536 {
        return Err("Backup exceeds 32 MiB".into());
    }
    age::encrypt(&age::scrypt::Recipient::new(password.into()), &plain)
        .map_err(|_| "Encryption failed".into())
}
fn decrypt(data: &[u8], password: String) -> Result<Archive, String> {
    let plain = age::decrypt(&age::scrypt::Identity::new(password.into()), data)
        .map_err(|_| "Wrong password or damaged backup")?;
    serde_json::from_slice(&plain).map_err(|_| "Invalid backup".into())
}

async fn remote(options: &Options, upload: Option<Vec<u8>>) -> Result<(Vec<u8>, String), String> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(45))
        .user_agent("Clash-Way")
        .build()
        .map_err(|_| "HTTPS unavailable")?;
    let id = options.location.trim();
    let request = match options.target.as_str() {
        "webdav" => {
            let url = url::Url::parse(id).map_err(|_| "Invalid WebDAV URL")?;
            if url.scheme() != "https"
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
            {
                return Err("Expected an HTTPS file URL without credentials".into());
            }
            let request = if let Some(bytes) = upload {
                client.put(url).body(bytes)
            } else {
                client.get(url)
            };
            request.basic_auth(&options.user, Some(&options.token))
        }
        "gist" => {
            if (id.is_empty() && options.restore)
                || id.len() > 64
                || !id.bytes().all(|b| b.is_ascii_hexdigit())
                || options.token.is_empty()
            {
                return Err("Invalid Gist ID or missing token".into());
            }
            let url = format!("https://api.github.com/gists/{id}");
            let request = if let Some(bytes) = upload {
                if bytes.len() > 700 * 1024 {
                    return Err("Gist backup exceeds 700 KiB. Use local or WebDAV.".into());
                }
                let body = json!({"files":{(GIST_FILE):{"content":STANDARD.encode(bytes)}}});
                if id.is_empty() {
                    client
                        .post("https://api.github.com/gists")
                        .json(&json!({"public":false,"files":body["files"]}))
                } else {
                    client.patch(url).json(&body)
                }
            } else {
                client.get(url)
            };
            request.bearer_auth(&options.token)
        }
        _ => return Err("Unknown backup target".into()),
    };
    let response = request.send().await.map_err(|_| "Backup transfer failed")?;
    let bytes = bounded(response, LIMIT).await?;
    if options.target == "webdav" {
        return Ok((bytes, String::new()));
    }
    let data: Value = serde_json::from_slice(&bytes).map_err(|_| "Invalid Gist response")?;
    let file = &data["files"][GIST_FILE];
    if file["truncated"] == true {
        return Err("Truncated Gist".into());
    }
    let archive = STANDARD
        .decode(file["content"].as_str().ok_or("Backup missing from Gist")?)
        .map_err(|_| "Invalid Gist data")?;
    Ok((
        archive,
        data["id"].as_str().ok_or("Missing Gist ID")?.to_string(),
    ))
}

#[tauri::command]
pub async fn transfer_backup(
    app: AppHandle,
    mut options: Options,
) -> Result<Option<String>, String> {
    let password = std::mem::take(&mut options.password);
    if password.chars().count() < 10 {
        return Err("Use at least 10 characters".into());
    }
    let state = app.state::<ProfileState>();
    let config = app.state::<ConfigState>();
    let local = options.target == "local";
    let dialog = || rfd::AsyncFileDialog::new().add_filter("Clash Way", &["age"]);
    if !options.restore {
        let data = {
            let _guard = state.lock_mutations().await;
            state.recover_pending_transaction(&config)?;
            snapshot(&state, &config)?
        };
        let bytes = tokio::task::spawn_blocking(move || encrypt(data, password))
            .await
            .map_err(|_| "Encryption failed")??;
        if !local {
            return remote(&options, Some(bytes)).await.map(|(_, id)| Some(id));
        }
        let Some(file) = dialog().set_file_name("clash-way.age").save_file().await else {
            return Ok(None);
        };
        if file
            .path()
            .extension()
            .is_none_or(|ext| ext != "age" && !(cfg!(windows) && ext.eq_ignore_ascii_case("age")))
            || file.path().is_symlink()
        {
            return Err("Choose an .age file".into());
        }
        atomic_write(file.path(), &bytes)?;
    } else {
        let bytes = if local {
            let Some(file) = dialog().pick_file().await else {
                return Ok(None);
            };
            if !file.path().is_file() {
                return Err("Expected backup file".into());
            }
            let mut bytes = Vec::new();
            fs::File::open(file.path())
                .and_then(|f| f.take(LIMIT as u64 + 1).read_to_end(&mut bytes))
                .map_err(|e| e.to_string())?;
            if bytes.len() > LIMIT {
                return Err("Backup exceeds 32 MiB".into());
            }
            bytes
        } else {
            remote(&options, None).await?.0
        };
        let (changes, runtime) =
            tokio::task::spawn_blocking(move || decrypt(&bytes, password)?.stage())
                .await
                .map_err(|_| "Invalid backup")??;
        let _guard = state.lock_mutations().await;
        state.recover_pending_transaction(&config)?;
        let core = app.state::<CoreState>();
        let proxy = app.state::<SystemProxyState>().snapshot().await;
        if core.is_closing()
            || !matches!(core.snapshot().await?.status, CoreStatus::Stopped)
            || proxy.enabled
            || proxy.recovering
            || config.app_config()?["sysProxy"]["enable"] == true
        {
            return Err("Disable system proxy and stop Mihomo before restoring".into());
        }
        let staged = core.stage_runtime_config(runtime).await?;
        core.discard_staged_runtime_config(&staged);
        config.commit_restore(|| publish_restore(&state.root, changes))?;
        crate::desktop::quit_app(app.clone());
    }
    Ok(Some(String::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Archive {
        Archive {
            version: 1,
            app: json!({"sysProxy":{"enable":true}}),
            mihomo: json!({"tun":{"enable":true}}),
            index: json!({"items":[{"type":"local","id":"p"}],"current":"p"}),
            overrides: json!({"items":[{"id":"danger","ext":"js","trusted":true,"file":"throw Error()","global":true}]}),
            profiles: BTreeMap::from([("p".into(), "proxies: []".into())]),
            base: None,
        }
    }
    #[test]
    fn encrypted_roundtrip_and_safe_defaults() {
        let password = "backup test password";
        let bytes = encrypt(sample(), password.into()).unwrap();
        let (changes, _) = decrypt(&bytes, password.into()).unwrap().stage().unwrap();
        assert!(changes["overrides/index.yaml"]
            .as_ref()
            .unwrap()
            .contains("trusted: false"));
        for key in ["config/app.yaml", "config/mihomo.yaml"] {
            assert!(changes[key].as_ref().unwrap().contains("enable: false"))
        }
        let mut damaged = bytes;
        *damaged.last_mut().unwrap() ^= 1;
        assert!(decrypt(&damaged, password.into()).is_err())
    }
    #[test]
    fn rejects_invalid_profiles_before_publication() {
        let mut data = sample();
        data.index["items"][0]["id"] = json!("../evil");
        assert!(data.stage().is_err());
        let mut data = sample();
        data.profiles.insert("p".into(), "[".into());
        assert!(data.stage().is_err());
    }
    #[cfg(windows)]
    #[test]
    fn windows_restore_removes_only_replaced_profiles_and_rolls_back_deletions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let old = json!({"items":[{"id":"Old","type":"remote"},{"id":"P","type":"local"}],"current":"Old"});
        let before = serde_yaml::to_string(&old).unwrap();
        atomic_write(&root.join("profiles/index.yaml"), before.as_bytes()).unwrap();
        for path in [
            "profiles/Old.yaml",
            "rules/Old.yaml",
            "profiles/P.yaml",
            "profiles/notes.yaml",
            "rules/notes.yaml",
        ] {
            atomic_write(&root.join(path), b"original").unwrap();
        }
        let (mut planned, _) = sample().stage().unwrap();
        include_replaced_profiles(root, &mut planned).unwrap();
        assert!(!planned.contains_key("profiles/P.yaml"));
        assert!(publish_with(root, &planned, |root, changes| {
            apply(root, changes)?;
            assert!(!root.join("profiles/Old.yaml").exists());
            assert!(!root.join("rules/Old.yaml").exists());
            Err("interrupted restore".into())
        })
        .is_err());
        for path in ["profiles/Old.yaml", "rules/Old.yaml", "profiles/P.yaml"] {
            assert_eq!(fs::read(root.join(path)).unwrap(), b"original");
        }
        assert_eq!(
            fs::read_to_string(root.join("profiles/index.yaml")).unwrap(),
            before
        );
        let (changes, _) = sample().stage().unwrap();
        publish_restore(root, changes).unwrap();
        assert!(!root.join("profiles/Old.yaml").exists());
        assert!(!root.join("rules/Old.yaml").exists());
        assert!(root.join("profiles/p.yaml").exists());
        for path in ["profiles/notes.yaml", "rules/notes.yaml"] {
            assert_eq!(fs::read(root.join(path)).unwrap(), b"original");
        }
        assert!(!root.join(JOURNAL).exists());
    }

    #[test]
    fn publish_rolls_back_an_interrupted_write() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        atomic_write(&root.join("profiles/p.yaml"), b"before").unwrap();
        let changes = Changes::from([
            ("profiles/p.yaml".into(), Some("modified".into())),
            ("profiles/q.yaml".into(), Some("new".into())),
        ]);
        assert!(publish_with(root, &changes, |root, changes| {
            apply(root, changes)?;
            Err("simulated disk error".into())
        })
        .is_err());
        assert!(!root.join(JOURNAL).exists());
        assert_eq!(
            read_optional(root, "profiles/p.yaml").unwrap().unwrap(),
            "before"
        );
        assert!(!root.join("profiles/q.yaml").exists());
    }

    #[tokio::test]
    async fn rejects_insecure_remote_targets_without_leaking_credentials() {
        for (target, location) in [
            ("webdav", "http://example.test/"),
            ("webdav", "https://a:private@example.test/"),
            ("gist", "../not-a-gist"),
        ] {
            let options = Options {
                target: target.into(),
                location: location.into(),
                user: "a".into(),
                token: "private".into(),
                password: String::new(),
                restore: true,
            };
            let error = remote(&options, None).await.unwrap_err();
            assert!(!error.contains("private"));
        }
    }

    #[test]
    fn recovers_interrupted_restore() {
        let tmp = tempfile::tempdir().unwrap();
        let old = Changes::from([
            ("profiles/p.yaml".into(), Some("before".into())),
            ("profiles/q.yaml".into(), None),
        ]);
        atomic_write(
            &tmp.path().join(JOURNAL),
            &serde_json::to_vec(&old).unwrap(),
        )
        .unwrap();
        for name in old.keys() {
            atomic_write(&tmp.path().join(name), b"after").unwrap();
        }
        recover(tmp.path()).unwrap();
        assert_eq!(
            read_optional(tmp.path(), "profiles/p.yaml")
                .unwrap()
                .unwrap(),
            "before"
        );
        assert_eq!(read_optional(tmp.path(), "profiles/q.yaml").unwrap(), None);
    }
}
