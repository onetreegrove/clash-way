use super::{validate_profile_id, ProfileState};
use serde_json::{json, Value};
use std::{collections::HashSet, fs, io::Read};

const MAX_SOURCE: usize = 1024 * 1024;

fn merge(target: &mut Value, patch: Value) -> Result<(), String> {
    let Value::Object(fields) = patch else {
        return Err("YAML override must be a mapping".into());
    };
    if !target.is_object() {
        *target = json!({});
    }
    for (key, value) in fields {
        let prepend = value.is_array() && key.starts_with('+');
        let append = value.is_array() && key.ends_with('+');
        let replace = value.is_object() && key.ends_with('!');
        let raw = if prepend {
            &key[1..]
        } else if append || replace {
            &key[..key.len() - 1]
        } else {
            &key
        };
        let name = raw
            .strip_prefix('<')
            .and_then(|s| s.strip_suffix('>'))
            .unwrap_or(raw);
        if name.is_empty() {
            return Err("An override key is empty".into());
        }
        let dest = &mut target[name];
        if prepend || append {
            if dest.is_null() {
                *dest = json!([]);
            }
            let values = dest
                .as_array_mut()
                .ok_or_else(|| format!("{name} is not an array"))?;
            let Value::Array(items) = value else {
                unreachable!()
            };
            if prepend {
                values.splice(0..0, items);
            } else {
                values.extend(items);
            }
        } else if value.is_object() && !replace {
            merge(dest, value)?;
        } else {
            *dest = value;
        }
    }
    Ok(())
}

#[derive(Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RulePatch {
    prepend: Vec<String>,
    append: Vec<String>,
    delete: HashSet<String>,
}

fn apply_rules(profile: &mut Value, patch: &Value) -> Result<(), String> {
    let patch: RulePatch =
        serde_json::from_value(patch.clone()).map_err(|e| format!("Invalid rule list: {e}"))?;
    if patch.prepend.is_empty() && patch.append.is_empty() && patch.delete.is_empty() {
        return Ok(());
    }
    if profile["rules"].is_null() {
        profile["rules"] = json!([]);
    }
    let rules = profile["rules"]
        .as_array_mut()
        .ok_or("rules must be an array")?;
    for (append, lines) in [(false, patch.prepend), (true, patch.append)] {
        let mut plain = Vec::new();
        for line in lines {
            if let Some((offset, rule)) = line
                .split_once(',')
                .and_then(|(n, r)| Some((n.trim().parse::<usize>().ok()?, r)))
            {
                let pos = if append {
                    rules.len().saturating_sub(offset)
                } else {
                    offset.min(rules.len())
                };
                rules.insert(pos, json!(rule));
            } else {
                plain.push(json!(line));
            }
        }
        if append {
            rules.extend(plain);
        } else {
            rules.splice(0..0, plain);
        }
    }
    rules.retain(|value| {
        !value
            .as_str()
            .is_some_and(|rule| patch.delete.contains(rule))
    });
    Ok(())
}

impl ProfileState {
    fn legacy_source(&self, folder: &str, id: &str, ext: &str) -> Result<Option<String>, String> {
        validate_profile_id(id)?;
        if !matches!(ext, "yaml" | "js") {
            return Err("Unsupported override extension".into());
        }
        let dir = self.root.join(folder);
        let path = dir.join(format!("{id}.{ext}"));
        if fs::symlink_metadata(&dir).is_ok_and(|m| m.is_symlink()) {
            return Err("Invalid override directory".into());
        }
        let metadata = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
            Ok(m) => m,
        };
        if !metadata.is_file() || metadata.len() > MAX_SOURCE as u64 {
            return Err(format!("Invalid override file {id}"));
        }
        let mut contents = String::new();
        fs::File::open(path)
            .and_then(|f| f.take(MAX_SOURCE as u64 + 1).read_to_string(&mut contents))
            .map_err(|e| e.to_string())?;
        if contents.len() > MAX_SOURCE {
            return Err("Override exceeds 1 MiB".into());
        }
        Ok(Some(contents))
    }

    fn override_source(&self, item: &Value) -> Result<String, String> {
        let id = item["id"].as_str().ok_or("Missing override ID")?;
        validate_profile_id(id)?;
        if let Some(source) = item["file"].as_str() {
            if source.len() > MAX_SOURCE {
                return Err("Override exceeds 1 MiB".into());
            }
            return Ok(source.into());
        }
        self.legacy_source("overrides", id, item["ext"].as_str().unwrap_or("js"))?
            .ok_or_else(|| format!("Missing override {id}"))
    }

    pub(crate) fn editable_overrides(
        &self,
        mut catalog: Value,
        profile: Option<&str>,
    ) -> Result<Value, String> {
        for item in catalog["items"]
            .as_array_mut()
            .ok_or("Missing override list")?
        {
            if !item["file"].is_string() {
                match self.override_source(item) {
                    Ok(source) => item["file"] = json!(source),
                    Err(error) => item["loadError"] = json!(error),
                }
            }
        }
        let id = profile.unwrap_or("default");
        if catalog["ruleSets"][id].is_null() {
            if let Ok(Some(text)) = self.legacy_source("rules", id, "yaml") {
                catalog["ruleSets"][id] = serde_yaml::from_str(&text).unwrap_or_default();
            }
        }
        Ok(catalog)
    }

    #[cfg(windows)]
    pub(crate) fn prune_override_links(
        &self,
        mut index: Value,
        catalog: &Value,
    ) -> Result<(Value, bool), String> {
        let ids: HashSet<_> = catalog["items"]
            .as_array()
            .ok_or("Invalid overrides")?
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect();
        let mut changed = false;
        for profile in index["items"]
            .as_array_mut()
            .ok_or("Invalid profile index")?
        {
            if let Some(links) = profile.get_mut("override").and_then(Value::as_array_mut) {
                let count = links.len();
                links.retain(|link| link.as_str().is_some_and(|id| ids.contains(id)));
                changed |= count != links.len();
            }
        }
        Ok((index, changed))
    }

    #[cfg(windows)]
    pub(super) fn check_override_links(
        &self,
        item: &Value,
        config: &crate::config::ConfigState,
    ) -> Result<(), String> {
        if let Some(links) = item["override"]
            .as_array()
            .filter(|links| !links.is_empty())
        {
            let catalog = config.override_index()?;
            let items = catalog["items"].as_array().ok_or("Invalid overrides")?;
            if links
                .iter()
                .any(|link| !items.iter().any(|entry| entry["id"] == *link))
            {
                return Err("profileChanged".into());
            }
        }
        Ok(())
    }

    pub(crate) fn validate_catalog(&self, catalog: &Value) -> Result<(), String> {
        let items = catalog["items"]
            .as_array()
            .ok_or("Expected an override list")?;
        let mut seen = HashSet::new();
        if items.len() > 128 || catalog.to_string().len() > 16 * 1024 * 1024 {
            return Err("Override catalog too large".into());
        }
        for item in items {
            let id = item["id"].as_str().ok_or("Missing override ID")?;
            validate_profile_id(id)?;
            if !seen.insert(id) {
                return Err("Duplicate override ID".into());
            }
            let source = self.override_source(item)?;
            match item["ext"].as_str() {
                Some("yaml") => merge(
                    &mut json!({}),
                    serde_yaml::from_str(&source).map_err(|e| e.to_string())?,
                )?,
                Some("js") if !source.trim().is_empty() => {}
                _ => return Err("Expected a YAML or JavaScript override".into()),
            }
        }
        if let Some(sets) = catalog.get("ruleSets") {
            for (id, rules) in sets.as_object().ok_or("Expected rule sets")? {
                validate_profile_id(id)?;
                apply_rules(&mut json!({}), rules)?;
            }
        }
        Ok(())
    }

    fn apply_item(&self, profile: &mut Value, item: &Value) -> Result<(), String> {
        if item["ext"] == "js" && item["trusted"] != true {
            return Ok(());
        }
        let source = self.override_source(item)?;
        match item["ext"].as_str() {
            Some("yaml") => merge(
                profile,
                serde_yaml::from_str(&source).map_err(|e| e.to_string())?,
            ),
            Some("js") => {
                *profile = crate::override_js::run(&source, profile)?;
                Ok(())
            }
            _ => Err("Unknown override format".into()),
        }
    }

    pub(super) fn apply_overrides(
        &self,
        profile: &mut Value,
        catalog: &Value,
        selected: Option<&Value>,
    ) -> Result<(), String> {
        let items = catalog["items"]
            .as_array()
            .ok_or("Expected an override list")?;
        let global = items.iter().filter(|v| v["global"] == true);
        let linked = selected
            .and_then(|p| p["override"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|id| items.iter().find(|i| i["id"] == *id));
        let mut seen = HashSet::new();
        let mut smart = None;
        let start = std::time::Instant::now();
        for item in global.chain(linked) {
            let id = item["id"].as_str().ok_or("Invalid override ID")?;
            if !seen.insert(id) {
                continue;
            }
            if start.elapsed() > std::time::Duration::from_secs(5) {
                return Err("Override chain timed out".into());
            }
            if id == "smart-core-override" {
                smart = Some(item);
                continue;
            }
            self.apply_item(profile, item)
                .map_err(|e| format!("Override {id}: {e}"))?;
        }
        let id = selected.and_then(|p| p["id"].as_str()).unwrap_or("default");
        if !catalog["ruleSets"][id].is_null() {
            apply_rules(profile, &catalog["ruleSets"][id])?;
        } else if let Some(text) = self.legacy_source("rules", id, "yaml")? {
            apply_rules(
                profile,
                &serde_yaml::from_str(&text).map_err(|e| e.to_string())?,
            )?;
        }
        if let Some(item) = smart {
            self.apply_item(profile, item)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn merge_supports_array_operators_and_object_replacement() {
        let mut target = json!({"a":[2],"dns":{"old":1},"nested":{"a":true}});
        merge(
            &mut target,
            json!({"+<a>":[1],"a+":[3],"dns!":{"new":2},"nested":{"b":true}}),
        )
        .unwrap();
        assert_eq!(
            target,
            json!({"a":[1,2,3],"dns":{"new":2},"nested":{"a":true,"b":true}})
        );
        assert!(merge(&mut target, json!({"+dns":[3]})).is_err());
    }
    #[test]
    fn legacy_global_then_linked_then_rule_offsets_and_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let state = ProfileState::new(dir.path().into());
        fs::create_dir(dir.path().join("overrides")).unwrap();
        fs::write(
            dir.path().join("overrides/g.yaml"),
            "'+rules': ['DOMAIN,a,DIRECT']",
        )
        .unwrap();
        let catalog = json!({"items":[{"id":"g","ext":"yaml","global":true},{"id":"local","ext":"yaml","file":"rules+: ['MATCH,DIRECT']"},{"id":"unused","ext":"js","file":"throw Error()","global":true}],
        "ruleSets":{"p":{"prepend":["1,DOMAIN,b,DIRECT"],"append":["1,DOMAIN,c,REJECT"],"delete":["DOMAIN,d,REJECT"]}}});
        let mut profile = json!({"rules":["DOMAIN,d,REJECT"]});
        state
            .apply_overrides(
                &mut profile,
                &catalog,
                Some(&json!({"id":"p","override":["g","local"]})),
            )
            .unwrap();
        assert_eq!(
            profile["rules"],
            json!([
                "DOMAIN,a,DIRECT",
                "DOMAIN,b,DIRECT",
                "DOMAIN,c,REJECT",
                "MATCH,DIRECT"
            ])
        );
        assert!(state.legacy_source("rules", "../config", "yaml").is_err());
    }
}
