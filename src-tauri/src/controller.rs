use crate::{
    config::ConfigState,
    core::{ActiveController, CoreState},
};
use reqwest::{Client, Method, Url};
use serde_json::{Map, Value};
use std::time::Duration;
use tauri::State;

const CONTROLLER_TIMEOUT: Duration = Duration::from_secs(3);
const DEFAULT_DELAY_TEST_URL: &str = "https://www.gstatic.com/generate_204";
const DEFAULT_DELAY_TEST_TIMEOUT_MS: u64 = 5_000;
const DELAY_CONTROLLER_TIMEOUT_MARGIN_MS: u64 = 250;
const MAX_DELAY_TIMEOUT_MS: u64 = 60_000;
const STALE_CONTROLLER_ERROR: &str =
    "Mihomo controller changed during the request; retry the operation";
const MIHOMO_PROXY_TYPES: &[&str] = &[
    "Direct",
    "Reject",
    "RejectDrop",
    "Pass",
    "Dns",
    "Compatible",
    "Socks5",
    "Http",
    "Ssh",
    "Shadowsocks",
    "ShadowsocksR",
    "Snell",
    "Vmess",
    "Vless",
    "Trojan",
    "Hysteria",
    "Hysteria2",
    "Tuic",
    "WireGuard",
    "Mieru",
    "AnyTLS",
    "Sudoku",
    "Masque",
    "TrustTunnel",
];

struct ControllerClient {
    base_url: Url,
    client: Client,
    secret: Option<String>,
}

impl ControllerClient {
    #[cfg(test)]
    fn with_timeout(base_url: String, request_timeout: Duration) -> Result<Self, String> {
        Self::with_auth(base_url, None, request_timeout)
    }

    fn with_auth(
        base_url: String,
        secret: Option<String>,
        request_timeout: Duration,
    ) -> Result<Self, String> {
        let base_url = Url::parse(&base_url)
            .map_err(|error| format!("invalid Mihomo controller URL: {error}"))?;
        if base_url.scheme() != "http" || base_url.host_str() != Some("127.0.0.1") {
            return Err("Mihomo controller URL must use the loopback HTTP endpoint".into());
        }
        let client = Client::builder()
            .no_proxy()
            .connect_timeout(request_timeout)
            .timeout(request_timeout)
            .build()
            .map_err(|error| format!("failed to initialize Mihomo controller client: {error}"))?;
        Ok(Self {
            base_url,
            client,
            secret: secret.filter(|secret| !secret.is_empty()),
        })
    }

    fn endpoint(&self, segments: &[&str], query: &[(&str, String)]) -> Result<Url, String> {
        let mut endpoint = self.base_url.clone();
        endpoint.set_path("");
        {
            let mut path = endpoint.path_segments_mut().map_err(|_| {
                "failed to construct Mihomo controller endpoint from a non-hierarchical URL"
                    .to_string()
            })?;
            path.clear();
            for segment in segments {
                path.push(segment);
            }
        }
        if !query.is_empty() {
            endpoint
                .query_pairs_mut()
                .extend_pairs(query.iter().cloned());
        }
        Ok(endpoint)
    }

    fn with_request_timeout(&self, request_timeout: Duration) -> Result<Self, String> {
        Self::with_auth(
            self.base_url.to_string(),
            self.secret.clone(),
            request_timeout,
        )
    }

    async fn request_json(
        &self,
        method: Method,
        segments: &[&str],
        query: &[(&str, String)],
        body: Option<Value>,
    ) -> Result<Value, String> {
        Ok(self
            .request_optional_json(method, segments, query, body)
            .await?
            .unwrap_or(Value::Null))
    }

    // Keep HTTP 204 distinct from a missing or null payload on a 200 response.
    async fn request_optional_json(
        &self,
        method: Method,
        segments: &[&str],
        query: &[(&str, String)],
        body: Option<Value>,
    ) -> Result<Option<Value>, String> {
        let endpoint = self.endpoint(segments, query)?;
        let endpoint_label = endpoint.path().to_string();
        let mut request = self.client.request(method.clone(), endpoint);
        if let Some(secret) = self.secret.as_deref() {
            request = request.bearer_auth(secret);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|error| {
            format!("Mihomo controller {method} {endpoint_label} failed: {error}")
        })?;
        let status = response.status();
        if status == reqwest::StatusCode::NO_CONTENT {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(format!(
                "Mihomo controller {method} {endpoint_label} returned HTTP {}",
                status.as_u16()
            ));
        }
        let response = response.text().await.map_err(|error| {
            format!("Mihomo controller {method} {endpoint_label} response read failed: {error}")
        })?;
        if response.trim().is_empty() {
            return Ok(Some(Value::Null));
        }
        serde_json::from_str(&response).map(Some).map_err(|error| {
            format!("Mihomo controller {method} {endpoint_label} returned invalid JSON: {error}")
        })
    }

    async fn get_json(&self, path: &str) -> Result<Value, String> {
        let segments = path.trim_matches('/').split('/').collect::<Vec<_>>();
        self.request_json(Method::GET, &segments, &[], None).await
    }
}

struct ControllerReader {
    client: ControllerClient,
}

struct ControllerWriter {
    client: ControllerClient,
}

impl ControllerWriter {
    fn new(client: ControllerClient) -> Self {
        Self { client }
    }

    async fn change_proxy(&self, group: &str, proxy: &str) -> Result<Value, String> {
        self.mutate_proxy(
            Method::PUT,
            group,
            Some(serde_json::json!({ "name": proxy })),
        )
        .await
    }

    async fn unfixed_proxy(&self, group: &str) -> Result<Value, String> {
        self.mutate_proxy(Method::DELETE, group, None).await
    }

    async fn mutate_proxy(
        &self,
        method: Method,
        group: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        match self
            .client
            .request_optional_json(method, &["proxies", group], &[], body)
            .await?
        {
            Some(value) => validate_proxy_response(value),
            None => Ok(Value::Null),
        }
    }

    async fn close_connection(&self, id: &str) -> Result<(), String> {
        self.client
            .request_json(Method::DELETE, &["connections", id], &[], None)
            .await
            .map(|_| ())
    }

    async fn close_all_connections(&self) -> Result<(), String> {
        self.client
            .request_json(Method::DELETE, &["connections"], &[], None)
            .await
            .map(|_| ())
    }

    async fn rules_disable(&self, rules: Map<String, Value>) -> Result<(), String> {
        self.client
            .request_json(
                Method::PATCH,
                &["rules", "disable"],
                &[],
                Some(Value::Object(rules)),
            )
            .await
            .map(|_| ())
    }

    async fn proxy_delay(&self, proxy: &str, url: &str, timeout: u64) -> Result<Value, String> {
        let client = self
            .client
            .with_request_timeout(delay_controller_timeout(timeout))?;
        let result = client
            .request_json(
                Method::GET,
                &["proxies", proxy, "delay"],
                &delay_query(url, timeout),
                None,
            )
            .await?;
        validate_proxy_delay_response(result)
    }

    async fn group_delay(&self, group: &str, url: &str, timeout: u64) -> Result<Value, String> {
        let client = self
            .client
            .with_request_timeout(delay_controller_timeout(timeout))?;
        let result = client
            .request_json(
                Method::GET,
                &["group", group, "delay"],
                &delay_query(url, timeout),
                None,
            )
            .await?;
        validate_group_delay_response(result)
    }
}

fn delay_query(url: &str, timeout: u64) -> Vec<(&'static str, String)> {
    vec![("url", url.to_string()), ("timeout", timeout.to_string())]
}

fn delay_controller_timeout(timeout: u64) -> Duration {
    Duration::from_millis(timeout.saturating_add(DELAY_CONTROLLER_TIMEOUT_MARGIN_MS))
}

fn validate_proxy_delay_response(value: Value) -> Result<Value, String> {
    let response = value
        .as_object()
        .ok_or_else(|| "Mihomo proxy delay response must be a JSON object".to_string())?;
    let has_delay = response.get("delay").is_some_and(Value::is_number);
    let has_message = response.get("message").is_some_and(Value::is_string);
    if response.get("delay").is_some() && !has_delay {
        return Err("Mihomo proxy delay response delay field must be a number".into());
    }
    if response.get("message").is_some() && !has_message {
        return Err("Mihomo proxy delay response message field must be a string".into());
    }
    if !has_delay && !has_message {
        return Err("Mihomo proxy delay response must include a numeric delay or message".into());
    }
    Ok(value)
}

fn validate_proxy_response(value: Value) -> Result<Value, String> {
    let response = value
        .as_object()
        .ok_or_else(|| "Mihomo proxy mutation response must be a JSON object".to_string())?;
    for (field, valid) in [
        (
            "alive",
            response.get("alive").is_some_and(Value::is_boolean),
        ),
        ("extra", response.get("extra").is_some_and(Value::is_object)),
        (
            "history",
            response.get("history").is_some_and(Value::is_array),
        ),
        ("id", response.get("id").is_some_and(Value::is_string)),
        ("name", response.get("name").is_some_and(Value::is_string)),
        ("tfo", response.get("tfo").is_some_and(Value::is_boolean)),
        ("type", response.get("type").is_some_and(Value::is_string)),
        ("udp", response.get("udp").is_some_and(Value::is_boolean)),
        ("uot", response.get("uot").is_some_and(Value::is_boolean)),
        ("xudp", response.get("xudp").is_some_and(Value::is_boolean)),
        (
            "mptcp",
            response.get("mptcp").is_some_and(Value::is_boolean),
        ),
        ("smux", response.get("smux").is_some_and(Value::is_boolean)),
    ] {
        if !valid {
            return Err(format!(
                "Mihomo proxy mutation response is missing a valid {field} field"
            ));
        }
    }

    let history = response
        .get("history")
        .and_then(Value::as_array)
        .expect("history is verified as an array above");
    validate_proxy_history(history, "history")?;

    let extra = response
        .get("extra")
        .and_then(Value::as_object)
        .expect("extra is verified as an object above");
    for (name, extra_record) in extra {
        let label = format!("extra.{name}");
        let extra_record = extra_record
            .as_object()
            .ok_or_else(|| format!("Mihomo proxy mutation response {label} must be an object"))?;
        if !extra_record.get("alive").is_some_and(Value::is_boolean) {
            return Err(format!(
                "Mihomo proxy mutation response {label}.alive field must be a boolean"
            ));
        }
        let history = extra_record
            .get("history")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                format!("Mihomo proxy mutation response {label}.history field must be an array")
            })?;
        validate_proxy_history(history, &format!("{label}.history"))?;
    }

    let proxy_type = response
        .get("type")
        .and_then(Value::as_str)
        .expect("type is verified as a string above");
    if !MIHOMO_PROXY_TYPES.contains(&proxy_type) {
        return Err(
            "Mihomo proxy mutation response type field is not a supported Mihomo proxy type".into(),
        );
    }
    Ok(value)
}

fn validate_proxy_history(history: &[Value], label: &str) -> Result<(), String> {
    for (index, record) in history.iter().enumerate() {
        let record_label = format!("{label}[{index}]");
        let record = record.as_object().ok_or_else(|| {
            format!("Mihomo proxy mutation response {record_label} must be an object")
        })?;
        if !record.get("time").is_some_and(Value::is_string) {
            return Err(format!(
                "Mihomo proxy mutation response {record_label}.time field must be a string"
            ));
        }
        if !record.get("delay").is_some_and(Value::is_number) {
            return Err(format!(
                "Mihomo proxy mutation response {record_label}.delay field must be a number"
            ));
        }
    }
    Ok(())
}

fn validate_group_delay_response(value: Value) -> Result<Value, String> {
    let response = value
        .as_object()
        .ok_or_else(|| "Mihomo group delay response must be a JSON object".to_string())?;
    if response.is_empty() {
        return Err("Mihomo group delay response must not be empty".into());
    }
    for (name, delay) in response {
        if !delay.is_number() {
            return Err(format!(
                "Mihomo group delay response value for {name} must be a number"
            ));
        }
    }
    Ok(value)
}

fn required_identifier(label: &str, value: String) -> Result<String, String> {
    let value = value.trim().to_string();
    if value.is_empty() {
        return Err(format!("Mihomo {label} must not be empty"));
    }
    Ok(value)
}

fn validated_timeout(timeout: Option<u64>) -> Result<Option<u64>, String> {
    if let Some(timeout) = timeout {
        if timeout == 0 || timeout > MAX_DELAY_TIMEOUT_MS {
            return Err(format!(
                "Mihomo delay timeout must be between 1 and {MAX_DELAY_TIMEOUT_MS} milliseconds"
            ));
        }
    }
    Ok(timeout)
}

fn configured_delay_url(app_config: &Value) -> Option<String> {
    app_config
        .get("delayTestUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(ToOwned::to_owned)
}

fn configured_delay_timeout(app_config: &Value) -> Option<u64> {
    app_config
        .get("delayTestTimeout")
        .and_then(Value::as_u64)
        .filter(|timeout| (1..=MAX_DELAY_TIMEOUT_MS).contains(timeout))
}

fn resolve_delay_settings(
    app_config: &Value,
    url: Option<String>,
    timeout: Option<u64>,
) -> Result<(String, u64), String> {
    let url = configured_delay_url(app_config)
        .or_else(|| {
            url.map(|url| url.trim().to_string())
                .filter(|url| !url.is_empty())
        })
        .unwrap_or_else(|| DEFAULT_DELAY_TEST_URL.to_string());
    let timeout = validated_timeout(timeout)?
        .or_else(|| configured_delay_timeout(app_config))
        .unwrap_or(DEFAULT_DELAY_TEST_TIMEOUT_MS);
    Ok((url, timeout))
}

impl ControllerReader {
    fn new(client: ControllerClient) -> Self {
        Self { client }
    }

    async fn version(&self) -> Result<Value, String> {
        let version = self.client.get_json("/version").await?;
        if !matches!(version.get("version"), Some(Value::String(_))) {
            return Err(
                "Mihomo controller GET /version response is missing a string version field".into(),
            );
        }
        if !matches!(version.get("meta"), Some(Value::Bool(_))) {
            return Err(
                "Mihomo controller GET /version response is missing a boolean meta field".into(),
            );
        }
        Ok(version)
    }

    async fn rules(&self) -> Result<Value, String> {
        let rules = self.client.get_json("/rules").await?;
        if !matches!(rules.get("rules"), Some(Value::Array(_))) {
            return Err("Mihomo controller GET /rules response is missing a rules array".into());
        }
        Ok(rules)
    }

    async fn groups(&self, mode: &str, runtime_config: &Value) -> Result<Vec<Value>, String> {
        if mode == "direct" {
            return Ok(Vec::new());
        }
        let response = self.client.get_json("/proxies").await?;
        let proxies = response
            .get("proxies")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                "Mihomo controller GET /proxies response is missing proxies object".to_string()
            })?;
        let runtime_groups = runtime_proxy_groups(runtime_config)?;
        let global = proxies
            .get("GLOBAL")
            .filter(|proxy| proxy.is_object())
            .ok_or_else(|| {
                "Mihomo controller GET /proxies response is missing GLOBAL proxy".to_string()
            })?;
        let runtime_has_global = runtime_groups.iter().any(|group| group.name == "GLOBAL");
        let mut groups = runtime_groups
            .iter()
            .filter_map(|runtime_group| {
                proxies.get(&runtime_group.name).and_then(|proxy| {
                    resolve_visible_group(proxy, proxies, runtime_group.test_url.as_deref())
                })
            })
            .collect::<Vec<_>>();
        if !runtime_has_global {
            if let Some(global) = resolve_visible_group(global, proxies, None) {
                groups.push(global);
            }
        }

        if mode == "global" {
            if let Some(index) = groups
                .iter()
                .position(|group| group.get("name") == Some(&Value::String("GLOBAL".into())))
            {
                let global = groups.remove(index);
                groups.insert(0, global);
            }
        }
        Ok(groups)
    }
}

struct RuntimeProxyGroup {
    name: String,
    test_url: Option<String>,
}

fn runtime_proxy_groups(runtime_config: &Value) -> Result<Vec<RuntimeProxyGroup>, String> {
    let Some(groups) = runtime_config.get("proxy-groups") else {
        return Ok(Vec::new());
    };
    let groups = groups
        .as_array()
        .ok_or_else(|| "Mihomo runtime configuration proxy-groups must be an array".to_string())?;
    Ok(groups
        .iter()
        .filter_map(Value::as_object)
        .filter_map(|group| {
            let name = group.get("name")?.as_str()?.to_string();
            let test_url = group.get("url").and_then(Value::as_str).map(str::to_string);
            Some(RuntimeProxyGroup { name, test_url })
        })
        .collect())
}

fn resolve_visible_group(
    proxy: &Value,
    proxies: &Map<String, Value>,
    test_url: Option<&str>,
) -> Option<Value> {
    let group = proxy.as_object()?;
    if group.get("hidden").and_then(Value::as_bool) == Some(true)
        || !matches!(group.get("name"), Some(Value::String(_)))
        || !matches!(group.get("type"), Some(Value::String(_)))
    {
        return None;
    }
    let all = group.get("all")?.as_array()?;
    let resolved_all = all
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|name| proxies.get(name))
        .filter(|proxy| proxy.is_object())
        .cloned()
        .collect();
    let mut resolved_group = group.clone();
    resolved_group.insert("all".into(), Value::Array(resolved_all));
    if let Some(test_url) = test_url {
        resolved_group.insert("testUrl".into(), Value::String(test_url.to_string()));
    }
    Some(Value::Object(resolved_group))
}

async fn controller_reader(core: &CoreState) -> Result<ControllerReader, String> {
    let ActiveController {
        url,
        secret,
        generation: _,
    } = core.active_controller().await?;
    Ok(ControllerReader::new(ControllerClient::with_auth(
        url,
        secret,
        CONTROLLER_TIMEOUT,
    )?))
}

async fn controller_writer(
    core: &CoreState,
) -> Result<(ControllerWriter, ActiveController), String> {
    let controller = core.active_controller().await?;
    let writer = ControllerWriter::new(ControllerClient::with_auth(
        controller.url.clone(),
        controller.secret.clone(),
        CONTROLLER_TIMEOUT,
    )?);
    Ok((writer, controller))
}

async fn ensure_controller_generation(
    core: &CoreState,
    controller: &ActiveController,
) -> Result<(), String> {
    let current = core
        .active_controller()
        .await
        .map_err(|_| STALE_CONTROLLER_ERROR.to_string())?;
    if current.generation != controller.generation {
        return Err(STALE_CONTROLLER_ERROR.into());
    }
    Ok(())
}

fn validate_rule_patch(rules: &Map<String, Value>) -> Result<(), String> {
    for (rule, disabled) in rules {
        if rule.trim().is_empty() {
            return Err("Mihomo rule identifier must not be empty".into());
        }
        if !disabled.is_boolean() {
            return Err(format!(
                "Mihomo rule {rule} disabled value must be a boolean"
            ));
        }
    }
    Ok(())
}

fn configured_mode(config: &ConfigState) -> Result<String, String> {
    let config = config.controlled_mihomo_config()?;
    Ok(config
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("rule")
        .to_string())
}

fn provider_kind(kind: &str) -> Result<&str, String> {
    match kind {
        "proxies" | "rules" => Ok(kind),
        _ => Err("Unknown provider type".into()),
    }
}

#[tauri::command]
pub async fn list_providers(state: State<'_, CoreState>, kind: String) -> Result<Value, String> {
    let (writer, active) = controller_writer(&state).await?;
    let result = writer
        .client
        .request_json(
            Method::GET,
            &["providers", provider_kind(&kind)?],
            &[],
            None,
        )
        .await?;
    ensure_controller_generation(&state, &active).await?;
    let providers = result["providers"]
        .as_object()
        .ok_or("Expected a provider map")?;
    let mut rows = Vec::new();
    for (name, info) in providers {
        let count = info["ruleCount"]
            .as_u64()
            .or_else(|| info["proxies"].as_array().map(|rows| rows.len() as u64));
        rows.push(serde_json::json!({"name":name,"count":count,"vehicle":info["vehicleType"],"updated":info["updatedAt"]}));
    }
    Ok(Value::Array(rows))
}

#[tauri::command]
pub async fn update_resource(
    state: State<'_, CoreState>,
    kind: String,
    name: Option<String>,
) -> Result<(), String> {
    let (writer, active) = controller_writer(&state).await?;
    let client = writer
        .client
        .with_request_timeout(Duration::from_secs(90))?;
    if kind == "geo" && name.is_none() {
        client
            .request_json(Method::POST, &["configs", "geo"], &[], None)
            .await?;
    } else {
        let name = required_identifier("provider", name.unwrap_or_default())?;
        if matches!(name.as_str(), "." | "..") {
            return Err("Invalid provider name".into());
        }
        client
            .request_json(
                Method::PUT,
                &["providers", provider_kind(&kind)?, &name],
                &[],
                None,
            )
            .await?;
    }
    ensure_controller_generation(&state, &active).await
}

#[tauri::command]
pub async fn mihomo_version(state: State<'_, CoreState>) -> Result<Value, String> {
    controller_reader(&state).await?.version().await
}

#[tauri::command]
pub async fn mihomo_groups(
    config: State<'_, ConfigState>,
    state: State<'_, CoreState>,
) -> Result<Vec<Value>, String> {
    let mode = configured_mode(&config)?;
    let reader = controller_reader(&state).await?;
    let runtime_config = if mode == "direct" {
        Value::Null
    } else {
        state.runtime_config()?
    };
    reader.groups(&mode, &runtime_config).await
}

#[tauri::command]
pub async fn mihomo_rules(state: State<'_, CoreState>) -> Result<Value, String> {
    controller_reader(&state).await?.rules().await
}

#[tauri::command]
pub async fn mihomo_change_proxy(
    state: State<'_, CoreState>,
    group: String,
    proxy: String,
) -> Result<Value, String> {
    let group = required_identifier("proxy group", group)?;
    let proxy = required_identifier("proxy", proxy)?;
    let (writer, controller) = controller_writer(&state).await?;
    let result = writer.change_proxy(&group, &proxy).await;
    ensure_controller_generation(&state, &controller).await?;
    let result = result?;
    state.emit_controller_resource_invalidation("mihomo://groups-changed");
    Ok(result)
}

#[tauri::command]
pub async fn mihomo_unfixed_proxy(
    state: State<'_, CoreState>,
    group: String,
) -> Result<Value, String> {
    let group = required_identifier("proxy group", group)?;
    let (writer, controller) = controller_writer(&state).await?;
    let result = writer.unfixed_proxy(&group).await;
    ensure_controller_generation(&state, &controller).await?;
    let result = result?;
    state.emit_controller_resource_invalidation("mihomo://groups-changed");
    Ok(result)
}

#[tauri::command]
pub async fn mihomo_close_connection(
    state: State<'_, CoreState>,
    id: String,
) -> Result<(), String> {
    let id = required_identifier("connection identifier", id)?;
    let (writer, controller) = controller_writer(&state).await?;
    let result = writer.close_connection(&id).await;
    ensure_controller_generation(&state, &controller).await?;
    result
}

async fn close_all_connections(state: &CoreState) -> Result<(), String> {
    let (writer, controller) = controller_writer(state).await?;
    let result = writer.close_all_connections().await;
    ensure_controller_generation(state, &controller).await?;
    result
}

#[tauri::command]
pub async fn mihomo_close_all_connections(state: State<'_, CoreState>) -> Result<(), String> {
    close_all_connections(&state).await
}

#[tauri::command]
pub async fn mihomo_rules_disable(
    state: State<'_, CoreState>,
    rules: Map<String, Value>,
) -> Result<(), String> {
    validate_rule_patch(&rules)?;
    let (writer, controller) = controller_writer(&state).await?;
    let result = writer.rules_disable(rules).await;
    ensure_controller_generation(&state, &controller).await?;
    result?;
    state.emit_controller_resource_invalidation("mihomo://rules-changed");
    Ok(())
}

#[tauri::command]
pub async fn mihomo_proxy_delay(
    config: State<'_, ConfigState>,
    state: State<'_, CoreState>,
    proxy: String,
    url: Option<String>,
    timeout: Option<u64>,
) -> Result<Value, String> {
    let proxy = required_identifier("proxy", proxy)?;
    let (url, timeout) = resolve_delay_settings(&config.app_config()?, url, timeout)?;
    let (writer, controller) = controller_writer(&state).await?;
    let result = writer.proxy_delay(&proxy, &url, timeout).await;
    ensure_controller_generation(&state, &controller).await?;
    result
}

#[tauri::command]
pub async fn mihomo_group_delay(
    config: State<'_, ConfigState>,
    state: State<'_, CoreState>,
    group: String,
    url: Option<String>,
    timeout: Option<u64>,
) -> Result<Value, String> {
    let group = required_identifier("proxy group", group)?;
    let (url, timeout) = resolve_delay_settings(&config.app_config()?, url, timeout)?;
    let (writer, controller) = controller_writer(&state).await?;
    let result = writer.group_delay(&group, &url, timeout).await;
    ensure_controller_generation(&state, &controller).await?;
    result
}

#[cfg(test)]
mod tests {
    use super::{
        close_all_connections, controller_reader, controller_writer, delay_controller_timeout,
        ensure_controller_generation, required_identifier, resolve_delay_settings,
        validate_proxy_response, validated_timeout, ControllerClient, ControllerReader,
        ControllerWriter, Url, DEFAULT_DELAY_TEST_TIMEOUT_MS, DEFAULT_DELAY_TEST_URL,
        STALE_CONTROLLER_ERROR,
    };
    use crate::core::CoreState;
    use serde_json::{json, Value};
    use std::{collections::HashMap, time::Duration};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        task::JoinHandle,
    };

    async fn start_server(
        responses: HashMap<String, (u16, String, Duration)>,
    ) -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let response_count = responses.len();
        let task = tokio::spawn(async move {
            for _ in 0..response_count {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0_u8; 2048];
                let bytes = stream.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..bytes]);
                let path = request.split_whitespace().nth(1).unwrap_or("/");
                let (status, body, delay) = responses.get(path).unwrap();
                tokio::time::sleep(*delay).await;
                let reason = if *status == 200 {
                    "OK"
                } else {
                    "Service Unavailable"
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (format!("http://{address}"), task)
    }

    async fn start_capturing_server(
        status: u16,
        body: String,
        delay: Duration,
    ) -> (
        String,
        tokio::sync::oneshot::Receiver<String>,
        JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (request_tx, request_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = vec![0_u8; 8192];
            let bytes = stream.read(&mut request).await.unwrap();
            request.truncate(bytes);
            let _ = request_tx.send(String::from_utf8_lossy(&request).into_owned());
            tokio::time::sleep(delay).await;
            let reason = if status == 200 {
                "OK"
            } else {
                "Service Unavailable"
            };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        });
        (format!("http://{address}"), request_rx, task)
    }

    fn proxy_response(name: &str) -> Value {
        json!({
            "alive": true,
            "extra": {},
            "history": [],
            "id": name,
            "name": name,
            "tfo": false,
            "type": "Shadowsocks",
            "udp": true,
            "uot": false,
            "xudp": false,
            "mptcp": false,
            "smux": false
        })
    }

    #[test]
    fn proxy_mutation_responses_reject_invalid_nested_fields_and_proxy_types() {
        let invalid_history_time = json!({
            "alive": true,
            "extra": {},
            "history": [{ "time": 123, "delay": 15 }],
            "id": "Proxy A",
            "name": "Proxy A",
            "tfo": false,
            "type": "Shadowsocks",
            "udp": true,
            "uot": false,
            "xudp": false,
            "mptcp": false,
            "smux": false
        });
        assert!(validate_proxy_response(invalid_history_time)
            .unwrap_err()
            .contains("history[0].time"));

        let invalid_extra = json!({
            "alive": true,
            "extra": {
                "https://example.test": {
                    "alive": "yes",
                    "history": [{ "time": "2026-07-15T12:00:00Z", "delay": "slow" }]
                }
            },
            "history": [],
            "id": "Proxy A",
            "name": "Proxy A",
            "tfo": false,
            "type": "Shadowsocks",
            "udp": true,
            "uot": false,
            "xudp": false,
            "mptcp": false,
            "smux": false
        });
        assert!(validate_proxy_response(invalid_extra)
            .unwrap_err()
            .contains("extra.https://example.test.alive"));

        let invalid_extra_history = json!({
            "alive": true,
            "extra": {
                "https://example.test": {
                    "alive": true,
                    "history": [{ "time": "2026-07-15T12:00:00Z", "delay": "slow" }]
                }
            },
            "history": [],
            "id": "Proxy A",
            "name": "Proxy A",
            "tfo": false,
            "type": "Shadowsocks",
            "udp": true,
            "uot": false,
            "xudp": false,
            "mptcp": false,
            "smux": false
        });
        assert!(validate_proxy_response(invalid_extra_history)
            .unwrap_err()
            .contains("extra.https://example.test.history[0].delay"));

        let invalid_type = json!({
            "alive": true,
            "extra": {},
            "history": [],
            "id": "Proxy A",
            "name": "Proxy A",
            "tfo": false,
            "type": "NotAProxyType",
            "udp": true,
            "uot": false,
            "xudp": false,
            "mptcp": false,
            "smux": false
        });
        assert!(validate_proxy_response(invalid_type)
            .unwrap_err()
            .contains("type field"));
    }

    async fn start_authorized_version_server(secret: &str) -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let expected_authorization = format!("Authorization: Bearer {secret}");
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 2048];
            let bytes = stream.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..bytes]);
            let (status, body) = if request.lines().any(|line| {
                line.split_once(':').is_some_and(|(name, value)| {
                    name.eq_ignore_ascii_case("authorization")
                        && value.trim()
                            == expected_authorization
                                .strip_prefix("Authorization: ")
                                .unwrap()
                })
            }) {
                (
                    200,
                    json!({ "version": "v1.19.0", "meta": true }).to_string(),
                )
            } else {
                (401, json!({ "message": "unauthorized" }).to_string())
            };
            let reason = if status == 200 { "OK" } else { "Unauthorized" };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        });
        (format!("http://{address}"), task)
    }

    #[tokio::test]
    async fn sends_runtime_controller_secret_as_bearer_auth_without_exposing_it_in_snapshots() {
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("mihomo"),
        );
        state
            .set_active_controller_for_test(43210, Some("test-controller-secret".into()), 1)
            .await;

        let controller = state.active_controller().await.unwrap();
        assert_eq!(controller.secret.as_deref(), Some("test-controller-secret"));
        assert_eq!(controller.generation, 1);
        let snapshot = state.snapshot_for_test().await.unwrap();
        assert!(!serde_json::to_string(&snapshot)
            .unwrap()
            .contains("test-controller-secret"));
    }

    #[tokio::test]
    async fn uses_bearer_auth_only_when_the_active_runtime_secret_is_nonempty() {
        let (unauthorized_url, unauthorized_server) =
            start_authorized_version_server("test-controller-secret").await;
        let unauthorized = ControllerReader::new(
            ControllerClient::with_auth(
                unauthorized_url,
                Some("wrong-secret".into()),
                Duration::from_secs(1),
            )
            .unwrap(),
        );

        assert!(unauthorized
            .version()
            .await
            .unwrap_err()
            .contains("HTTP 401"));
        unauthorized_server.await.unwrap();

        let (authorized_url, authorized_server) =
            start_authorized_version_server("test-controller-secret").await;
        let authorized = ControllerReader::new(
            ControllerClient::with_auth(
                authorized_url,
                Some("test-controller-secret".into()),
                Duration::from_secs(1),
            )
            .unwrap(),
        );

        assert_eq!(authorized.version().await.unwrap()["version"], "v1.19.0");
        authorized_server.await.unwrap();
    }

    #[tokio::test]
    async fn controller_reader_uses_the_active_core_runtime_secret() {
        let (url, server) = start_authorized_version_server("test-controller-secret").await;
        let port = Url::parse(&url).unwrap().port().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("mihomo"),
        );
        state
            .set_active_controller_for_test(port, Some("test-controller-secret".into()), 1)
            .await;

        assert_eq!(
            controller_reader(&state)
                .await
                .unwrap()
                .version()
                .await
                .unwrap()["version"],
            "v1.19.0"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn active_controller_never_mixes_url_and_secret_across_restart_generations() {
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("mihomo"),
        );
        state
            .set_active_controller_for_test(41001, Some("old-secret".into()), 7)
            .await;
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let reader_state = state.clone();
        let reader_barrier = barrier.clone();
        let reader = tokio::spawn(async move {
            reader_barrier.wait().await;
            let old = reader_state.active_controller().await.unwrap();
            reader_barrier.wait().await;
            reader_barrier.wait().await;
            let new = reader_state.active_controller().await.unwrap();
            (old, new)
        });

        barrier.wait().await;
        barrier.wait().await;
        state
            .set_active_controller_for_test(41002, Some("new-secret".into()), 8)
            .await;
        barrier.wait().await;

        let (old, new) = reader.await.unwrap();
        assert_eq!(
            (old.url, old.secret, old.generation),
            (
                "http://127.0.0.1:41001".into(),
                Some("old-secret".into()),
                7
            )
        );
        assert_eq!(
            (new.url, new.secret, new.generation),
            (
                "http://127.0.0.1:41002".into(),
                Some("new-secret".into()),
                8
            )
        );
    }

    #[tokio::test]
    async fn reads_version_groups_and_rules_from_the_controller() {
        let (url, server) = start_server(HashMap::from([
            (
                "/version".into(),
                (200, json!({ "version": "v1.19.0", "meta": true }).to_string(), Duration::ZERO),
            ),
            (
                "/proxies".into(),
                (
                    200,
                    json!({
                        "proxies": {
                            "Proxy A": { "name": "Proxy A", "type": "Shadowsocks", "alive": true },
                            "Group A": { "name": "Group A", "type": "Selector", "hidden": false, "all": ["Proxy A", "Missing"] },
                            "Unconfigured": { "name": "Unconfigured", "type": "Selector", "hidden": false, "all": ["Proxy A"] },
                            "Hidden": { "name": "Hidden", "type": "Selector", "hidden": true, "all": ["Proxy A"] },
                            "GLOBAL": { "name": "GLOBAL", "type": "Selector", "hidden": false, "all": ["Proxy A"] }
                        }
                    })
                    .to_string(),
                    Duration::ZERO,
                ),
            ),
            (
                "/rules".into(),
                (200, json!({ "rules": [{ "type": "MATCH", "payload": "", "proxy": "GLOBAL", "size": 1, "index": 0 }] }).to_string(), Duration::ZERO),
            ),
        ]))
        .await;
        let reader = ControllerReader::new(
            ControllerClient::with_timeout(url, Duration::from_secs(1)).unwrap(),
        );

        assert_eq!(reader.version().await.unwrap()["version"], "v1.19.0");
        let runtime_config = json!({
            "proxy-groups": [
                { "name": "Group A", "url": "https://example.test/health" },
                { "name": "GLOBAL" },
                { "name": "Not in controller" }
            ]
        });
        let groups = reader.groups("rule", &runtime_config).await.unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0]["name"], "Group A");
        assert_eq!(groups[0]["testUrl"], "https://example.test/health");
        assert_eq!(groups[1]["name"], "GLOBAL");
        assert!(!groups.iter().any(|group| group["name"] == "Unconfigured"));
        assert_eq!(
            groups[0]["all"],
            json!([{ "name": "Proxy A", "type": "Shadowsocks", "alive": true }])
        );
        assert_eq!(reader.rules().await.unwrap()["rules"][0]["type"], "MATCH");

        server.await.unwrap();
    }

    #[tokio::test]
    async fn refuses_a_controller_request_when_the_core_is_not_running() {
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("mihomo"),
        );

        let Err(error) = state.active_controller().await else {
            panic!("stopped core unexpectedly exposed an active controller");
        };
        assert!(error.contains("not running"));
    }

    #[tokio::test]
    async fn reports_unhealthy_controller_responses() {
        let (url, server) = start_server(HashMap::from([(
            "/version".into(),
            (
                503,
                json!({ "message": "not ready" }).to_string(),
                Duration::ZERO,
            ),
        )]))
        .await;
        let reader = ControllerReader::new(
            ControllerClient::with_timeout(url, Duration::from_secs(1)).unwrap(),
        );

        assert!(reader.version().await.unwrap_err().contains("HTTP 503"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_a_version_response_without_its_required_version_field() {
        let (url, server) = start_server(HashMap::from([(
            "/version".into(),
            (200, json!({ "meta": true }).to_string(), Duration::ZERO),
        )]))
        .await;
        let reader = ControllerReader::new(
            ControllerClient::with_timeout(url, Duration::from_secs(1)).unwrap(),
        );

        assert!(reader
            .version()
            .await
            .unwrap_err()
            .contains("version field"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_a_version_response_without_a_boolean_meta_field() {
        let (url, server) = start_server(HashMap::from([(
            "/version".into(),
            (
                200,
                json!({ "version": "v1.19.0", "meta": "true" }).to_string(),
                Duration::ZERO,
            ),
        )]))
        .await;
        let reader = ControllerReader::new(
            ControllerClient::with_timeout(url, Duration::from_secs(1)).unwrap(),
        );

        assert!(reader.version().await.unwrap_err().contains("meta field"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_rules_response_without_a_rules_array() {
        let (url, server) = start_server(HashMap::from([(
            "/rules".into(),
            (200, json!({ "rules": {} }).to_string(), Duration::ZERO),
        )]))
        .await;
        let reader = ControllerReader::new(
            ControllerClient::with_timeout(url, Duration::from_secs(1)).unwrap(),
        );

        assert!(reader.rules().await.unwrap_err().contains("rules array"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn refuses_non_direct_groups_when_the_controller_has_no_global_proxy() {
        let (url, server) = start_server(HashMap::from([(
            "/proxies".into(),
            (
                200,
                json!({
                    "proxies": {
                        "Proxy A": { "name": "Proxy A", "type": "Shadowsocks" },
                        "Group A": { "name": "Group A", "type": "Selector", "all": ["Proxy A"] }
                    }
                })
                .to_string(),
                Duration::ZERO,
            ),
        )]))
        .await;
        let reader = ControllerReader::new(
            ControllerClient::with_timeout(url, Duration::from_secs(1)).unwrap(),
        );

        assert!(reader
            .groups("rule", &json!({ "proxy-groups": [{ "name": "Group A" }] }))
            .await
            .unwrap_err()
            .contains("GLOBAL"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn direct_mode_returns_no_groups_without_requesting_the_controller() {
        let reader = ControllerReader::new(
            ControllerClient::with_timeout("http://127.0.0.1:1".into(), Duration::from_secs(1))
                .unwrap(),
        );

        assert!(reader
            .groups("direct", &json!({ "proxy-groups": [] }))
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn bounds_controller_request_timeouts() {
        let (url, server) = start_server(HashMap::from([(
            "/version".into(),
            (
                200,
                json!({ "version": "v1.19.0" }).to_string(),
                Duration::from_millis(100),
            ),
        )]))
        .await;
        let reader = ControllerReader::new(
            ControllerClient::with_timeout(url, Duration::from_millis(10)).unwrap(),
        );

        assert!(reader.version().await.unwrap_err().contains("timed out"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn controller_mutations_use_encoded_paths_json_and_bearer_auth() {
        let (url, request, server) =
            start_capturing_server(200, proxy_response("Proxy A").to_string(), Duration::ZERO)
                .await;
        let writer = ControllerWriter::new(
            ControllerClient::with_auth(
                url,
                Some("controller-secret".into()),
                Duration::from_secs(1),
            )
            .unwrap(),
        );

        assert_eq!(
            writer.change_proxy("Group / A", "Proxy A").await.unwrap()["name"],
            "Proxy A"
        );
        let request = request.await.unwrap();
        assert!(request.starts_with("PUT /proxies/Group%20%2F%20A HTTP/1.1\r\n"));
        assert!(request.lines().any(|line| {
            line.split_once(':').is_some_and(|(name, value)| {
                name.eq_ignore_ascii_case("authorization")
                    && value.trim() == "Bearer controller-secret"
            })
        }));
        assert!(request.lines().any(|line| {
            line.split_once(':').is_some_and(|(name, value)| {
                name.eq_ignore_ascii_case("content-type") && value.trim() == "application/json"
            })
        }));
        assert!(request.ends_with("{\"name\":\"Proxy A\"}"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn controller_mutation_operations_accept_successful_responses() {
        let (url, server) = start_server(HashMap::from([
            (
                "/proxies/Group%20A".into(),
                (200, proxy_response("Proxy A").to_string(), Duration::ZERO),
            ),
            (
                "/connections/connection%2Fone".into(),
                (200, String::new(), Duration::ZERO),
            ),
            (
                "/connections".into(),
                (200, String::new(), Duration::ZERO),
            ),
            (
                "/rules/disable".into(),
                (200, String::new(), Duration::ZERO),
            ),
            (
                "/proxies/Proxy%20A/delay?url=https%3A%2F%2Fexample.test%2Fcheck&timeout=2500"
                    .into(),
                (200, json!({ "delay": 23 }).to_string(), Duration::ZERO),
            ),
            (
                "/group/Group%20A/delay?url=https%3A%2F%2Fwww.gstatic.com%2Fgenerate_204&timeout=5000"
                    .into(),
                (200, json!({ "Proxy A": 25 }).to_string(), Duration::ZERO),
            ),
            ("/unused".into(), (200, String::new(), Duration::ZERO)),
        ]))
        .await;
        let writer = ControllerWriter::new(
            ControllerClient::with_timeout(url, Duration::from_secs(1)).unwrap(),
        );

        assert_eq!(
            writer.change_proxy("Group A", "Proxy A").await.unwrap()["name"],
            "Proxy A"
        );
        assert_eq!(
            writer.unfixed_proxy("Group A").await.unwrap()["name"],
            "Proxy A"
        );
        writer.close_connection("connection/one").await.unwrap();
        writer.close_all_connections().await.unwrap();
        writer
            .rules_disable(serde_json::from_value(json!({ "0": true })).unwrap())
            .await
            .unwrap();
        assert_eq!(
            writer
                .proxy_delay("Proxy A", "https://example.test/check", 2500)
                .await
                .unwrap()["delay"],
            23
        );
        assert_eq!(
            writer
                .group_delay(
                    "Group A",
                    DEFAULT_DELAY_TEST_URL,
                    DEFAULT_DELAY_TEST_TIMEOUT_MS
                )
                .await
                .unwrap()["Proxy A"],
            25
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn proxy_mutations_accept_no_content_but_reject_missing_proxy_on_ok() {
        for (status, body) in [(204, ""), (200, ""), (200, "null"), (400, "")] {
            for change in [true, false] {
                let (url, server) = start_server(HashMap::from([(
                    "/proxies/Group".into(),
                    (status, body.into(), Duration::ZERO),
                )]))
                .await;
                let writer = ControllerWriter::new(
                    ControllerClient::with_timeout(url, Duration::from_secs(1)).unwrap(),
                );
                let result = if change {
                    writer.change_proxy("Group", "Proxy").await
                } else {
                    writer.unfixed_proxy("Group").await
                };
                if status == 204 {
                    assert_eq!(result.unwrap(), Value::Null);
                } else {
                    assert!(result.is_err(), "accepted HTTP {status} with body {body:?}");
                }
                server.await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn proxy_mutations_reject_responses_without_all_required_proxy_fields() {
        let (change_url, change_server) = start_server(HashMap::from([(
            "/proxies/Group".into(),
            (200, json!({ "name": "Proxy" }).to_string(), Duration::ZERO),
        )]))
        .await;
        let change_writer = ControllerWriter::new(
            ControllerClient::with_timeout(change_url, Duration::from_secs(1)).unwrap(),
        );
        assert!(change_writer
            .change_proxy("Group", "Proxy")
            .await
            .unwrap_err()
            .contains("alive field"));
        change_server.await.unwrap();

        let (unfixed_url, unfixed_server) = start_server(HashMap::from([(
            "/proxies/Group".into(),
            (200, json!({ "name": "Proxy" }).to_string(), Duration::ZERO),
        )]))
        .await;
        let unfixed_writer = ControllerWriter::new(
            ControllerClient::with_timeout(unfixed_url, Duration::from_secs(1)).unwrap(),
        );
        assert!(unfixed_writer
            .unfixed_proxy("Group")
            .await
            .unwrap_err()
            .contains("alive field"));
        unfixed_server.await.unwrap();
    }

    #[tokio::test]
    async fn controller_mutations_report_http_errors_and_timeouts() {
        let (failed_url, failed_server) = start_server(HashMap::from([(
            "/connections/connection".into(),
            (
                503,
                json!({ "message": "not ready" }).to_string(),
                Duration::ZERO,
            ),
        )]))
        .await;
        let failed_writer = ControllerWriter::new(
            ControllerClient::with_timeout(failed_url, Duration::from_secs(1)).unwrap(),
        );
        assert!(failed_writer
            .close_connection("connection")
            .await
            .unwrap_err()
            .contains("HTTP 503"));
        failed_server.await.unwrap();

        let (slow_url, slow_server) = start_server(HashMap::from([(
            "/proxies/Proxy/delay?url=https%3A%2F%2Fwww.gstatic.com%2Fgenerate_204&timeout=1"
                .into(),
            (
                200,
                json!({ "delay": 10 }).to_string(),
                Duration::from_millis(300),
            ),
        )]))
        .await;
        let slow_writer = ControllerWriter::new(
            ControllerClient::with_timeout(slow_url, Duration::from_millis(10)).unwrap(),
        );
        assert!(slow_writer
            .proxy_delay("Proxy", DEFAULT_DELAY_TEST_URL, 1)
            .await
            .unwrap_err()
            .contains("timed out"));
        slow_server.await.unwrap();
    }

    #[tokio::test]
    async fn controller_delay_responses_require_their_typed_shapes() {
        let (proxy_url, proxy_server) = start_server(HashMap::from([(
            "/proxies/Proxy/delay?url=https%3A%2F%2Fwww.gstatic.com%2Fgenerate_204&timeout=5000"
                .into(),
            (200, json!({ "delay": "slow" }).to_string(), Duration::ZERO),
        )]))
        .await;
        let proxy_writer = ControllerWriter::new(
            ControllerClient::with_timeout(proxy_url, Duration::from_secs(1)).unwrap(),
        );
        assert!(proxy_writer
            .proxy_delay(
                "Proxy",
                DEFAULT_DELAY_TEST_URL,
                DEFAULT_DELAY_TEST_TIMEOUT_MS
            )
            .await
            .unwrap_err()
            .contains("delay field must be a number"));
        proxy_server.await.unwrap();

        let (group_url, group_server) = start_server(HashMap::from([(
            "/group/Group/delay?url=https%3A%2F%2Fwww.gstatic.com%2Fgenerate_204&timeout=5000"
                .into(),
            (200, json!({ "Proxy": "slow" }).to_string(), Duration::ZERO),
        )]))
        .await;
        let group_writer = ControllerWriter::new(
            ControllerClient::with_timeout(group_url, Duration::from_secs(1)).unwrap(),
        );
        assert!(group_writer
            .group_delay(
                "Group",
                DEFAULT_DELAY_TEST_URL,
                DEFAULT_DELAY_TEST_TIMEOUT_MS
            )
            .await
            .unwrap_err()
            .contains("must be a number"));
        group_server.await.unwrap();

        let (message_url, message_server) = start_server(HashMap::from([(
            "/group/Group/delay?url=https%3A%2F%2Fwww.gstatic.com%2Fgenerate_204&timeout=5000"
                .into(),
            (
                200,
                json!({ "message": "unavailable" }).to_string(),
                Duration::ZERO,
            ),
        )]))
        .await;
        let message_writer = ControllerWriter::new(
            ControllerClient::with_timeout(message_url, Duration::from_secs(1)).unwrap(),
        );
        assert!(message_writer
            .group_delay(
                "Group",
                DEFAULT_DELAY_TEST_URL,
                DEFAULT_DELAY_TEST_TIMEOUT_MS
            )
            .await
            .unwrap_err()
            .contains("must be a number"));
        message_server.await.unwrap();
    }

    #[tokio::test]
    async fn generation_changes_make_a_mutation_retryable_after_the_request() {
        let (url, request, server) = start_capturing_server(
            200,
            proxy_response("Proxy A").to_string(),
            Duration::from_millis(30),
        )
        .await;
        let port = Url::parse(&url).unwrap().port().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("mihomo"),
        );
        state.set_active_controller_for_test(port, None, 1).await;
        let (writer, controller) = controller_writer(&state).await.unwrap();
        let task_state = state.clone();
        let task = tokio::spawn(async move {
            let result = writer.change_proxy("Group", "Proxy").await;
            ensure_controller_generation(&task_state, &controller).await?;
            result
        });

        let request = request.await.unwrap();
        assert!(request.starts_with("PUT /proxies/Group HTTP/1.1\r\n"));
        state.set_active_controller_for_test(port, None, 2).await;
        assert_eq!(task.await.unwrap().unwrap_err(), STALE_CONTROLLER_ERROR);
        server.await.unwrap();
    }

    #[test]
    fn delay_settings_prefer_configured_url_then_explicit_timeout_then_defaults() {
        let app_config = json!({
            "delayTestUrl": "https://configured.test/delay",
            "delayTestTimeout": 4200,
        });
        assert_eq!(
            resolve_delay_settings(
                &app_config,
                Some(" https://explicit.test/delay ".into()),
                Some(2500),
            )
            .unwrap(),
            ("https://configured.test/delay".into(), 2500)
        );
        assert_eq!(
            resolve_delay_settings(&app_config, Some("  ".into()), None).unwrap(),
            ("https://configured.test/delay".into(), 4200)
        );
        assert_eq!(
            resolve_delay_settings(
                &json!({ "delayTestUrl": "", "delayTestTimeout": 60_001 }),
                None,
                None,
            )
            .unwrap(),
            (DEFAULT_DELAY_TEST_URL.into(), DEFAULT_DELAY_TEST_TIMEOUT_MS)
        );
        assert!(resolve_delay_settings(&app_config, None, Some(0)).is_err());
        assert_eq!(delay_controller_timeout(2500), Duration::from_millis(2750),);
    }

    #[tokio::test]
    async fn delay_request_uses_its_selected_timeout_instead_of_writer_default() {
        let (url, server) = start_server(HashMap::from([(
            "/proxies/Proxy/delay?url=https%3A%2F%2Fexample.test%2Fdelay&timeout=75".into(),
            (
                200,
                json!({ "delay": 25 }).to_string(),
                Duration::from_millis(100),
            ),
        )]))
        .await;
        let writer = ControllerWriter::new(
            ControllerClient::with_timeout(url, Duration::from_millis(10)).unwrap(),
        );

        assert_eq!(
            writer
                .proxy_delay("Proxy", "https://example.test/delay", 75)
                .await
                .unwrap()["delay"],
            25
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn close_all_connections_uses_the_authenticated_collection_endpoint() {
        let (url, request, server) =
            start_capturing_server(200, String::new(), Duration::ZERO).await;
        let port = Url::parse(&url).unwrap().port().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("mihomo"),
        );
        state
            .set_active_controller_for_test(port, Some("controller-secret".into()), 1)
            .await;

        let request_task = tokio::spawn({
            let state = state.clone();
            async move { close_all_connections(&state).await }
        });
        let request = request.await.unwrap();
        assert!(request.starts_with("DELETE /connections HTTP/1.1\r\n"));
        assert!(request.lines().any(|line| {
            line.split_once(':').is_some_and(|(name, value)| {
                name.eq_ignore_ascii_case("authorization")
                    && value.trim() == "Bearer controller-secret"
            })
        }));
        request_task.await.unwrap().unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn close_all_connections_reports_controller_errors_and_generation_changes() {
        let (error_url, error_server) = start_server(HashMap::from([(
            "/connections".into(),
            (
                503,
                json!({ "message": "not ready" }).to_string(),
                Duration::ZERO,
            ),
        )]))
        .await;
        let error_port = Url::parse(&error_url).unwrap().port().unwrap();
        let error_dir = tempfile::tempdir().unwrap();
        let error_state = CoreState::for_test(
            error_dir.path().join("runtime"),
            error_dir.path().join("mihomo"),
        );
        error_state
            .set_active_controller_for_test(error_port, None, 1)
            .await;
        assert!(close_all_connections(&error_state)
            .await
            .unwrap_err()
            .contains("HTTP 503"));
        error_server.await.unwrap();

        let (stale_url, request, stale_server) =
            start_capturing_server(200, String::new(), Duration::from_millis(30)).await;
        let stale_port = Url::parse(&stale_url).unwrap().port().unwrap();
        let stale_dir = tempfile::tempdir().unwrap();
        let stale_state = CoreState::for_test(
            stale_dir.path().join("runtime"),
            stale_dir.path().join("mihomo"),
        );
        stale_state
            .set_active_controller_for_test(stale_port, None, 1)
            .await;
        let request_task = tokio::spawn({
            let state = stale_state.clone();
            async move { close_all_connections(&state).await }
        });
        let request = request.await.unwrap();
        assert!(request.starts_with("DELETE /connections HTTP/1.1\r\n"));
        stale_state
            .set_active_controller_for_test(stale_port, None, 2)
            .await;
        assert_eq!(
            request_task.await.unwrap().unwrap_err(),
            STALE_CONTROLLER_ERROR
        );
        stale_server.await.unwrap();
    }

    #[test]
    fn mutation_arguments_reject_blank_identifiers_and_unbounded_timeouts() {
        assert!(required_identifier("proxy", "  ".into()).is_err());
        assert_eq!(validated_timeout(Some(1)).unwrap(), Some(1));
        assert_eq!(validated_timeout(Some(60_000)).unwrap(), Some(60_000));
        assert!(validated_timeout(Some(0)).is_err());
        assert!(validated_timeout(Some(60_001)).is_err());
    }
}
