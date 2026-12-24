use super::*;
use serde_json::json;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_BYTES: usize = 10 * 1024 * 1024;

pub(super) fn url(item: &Map<String, Value>) -> Result<url::Url, String> {
    if item.get("substore") == Some(&Value::Bool(true)) {
        return Err("Sub-Store requires a local session".into());
    }
    item.get("url")
        .and_then(Value::as_str)
        .and_then(|raw| url::Url::parse(raw.trim()).ok())
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
        })
        .ok_or_else(|| "Expected an HTTP(S) subscription URL without embedded credentials".into())
}

fn validate_body(body: &str) -> Result<(), String> {
    let profile = parse_profile_yaml(body, "subscription")
        .map_err(|_| "Invalid subscription YAML".to_string())?;
    if profile["proxies"].as_array().is_none_or(|v| v.is_empty())
        && profile["proxy-providers"]
            .as_object()
            .is_none_or(|v| v.is_empty())
    {
        return Err("Subscription contains no proxies or proxy providers".into());
    }
    Ok(())
}

pub(super) async fn download(
    item: &mut Map<String, Value>,
    config: &ConfigState,
    app: Option<&AppHandle>,
) -> Result<String, String> {
    // Usage and expiry are scoped to this response, including a missing header.
    #[cfg(windows)]
    item.remove("extra");
    let body = if item.get("substore") == Some(&Value::Bool(true)) {
        let path = item.get("url").and_then(Value::as_str).unwrap_or_default();
        let target = crate::substore::resolve(app.ok_or("Missing session")?, path).await?;
        let mut session = Map::new();
        let content = request_text(&mut session, config, target, true).await?;
        for field in ["updated", "extra"] {
            if let Some(value) = session.remove(field) {
                item.insert(field.into(), value);
            }
        }
        content
    } else {
        fetch_text(item, config).await?
    };
    validate_body(&body)?;
    Ok(body)
}

pub(super) async fn fetch_text(
    item: &mut Map<String, Value>,
    config: &ConfigState,
) -> Result<String, String> {
    let target = url(item)?;
    request_text(item, config, target, false).await
}

async fn request_text(
    item: &mut Map<String, Value>,
    config: &ConfigState,
    url: url::Url,
    local: bool,
) -> Result<String, String> {
    let app = config.app_config()?;
    let timeout = item
        .get("updateTimeout")
        .and_then(Value::as_u64)
        .filter(|v| *v > 0)
        .map(|s| s.saturating_mul(1000))
        .unwrap_or_else(|| app["subscriptionTimeout"].as_u64().unwrap_or(30000));
    let agent = item
        .get("userAgent")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| app["userAgent"].as_str().filter(|s| !s.is_empty()))
        .unwrap_or(concat!(
            "mihomo.party/v",
            env!("CARGO_PKG_VERSION"),
            " (clash.meta)"
        ));
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(timeout.clamp(1000, 300_000)))
        .user_agent(agent)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5
                || (attempt.url().scheme() == "http"
                    && attempt.previous().iter().any(|u| u.scheme() == "https"))
            {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }));
    if local {
        builder = builder.redirect(reqwest::redirect::Policy::none());
    }
    if item
        .get("useProxy")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let port = config.controlled_mihomo_config()?["mixed-port"]
            .as_u64()
            .filter(|p| (1..=65535).contains(p))
            .ok_or("Invalid mixed port")?;
        builder = builder.proxy(
            reqwest::Proxy::all(format!("http://127.0.0.1:{port}"))
                .map_err(|_| "Invalid proxy settings")?,
        );
    }
    let mut request = builder
        .build()
        .map_err(|_| "Invalid subscription client settings")?
        .get(url.clone())
        .header("Accept-Encoding", "identity");
    if let Some(token) = item
        .get("authToken")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
    {
        request = request.header("Authorization", token);
    }
    // URLs routinely contain access tokens. Do not surface reqwest errors containing them.
    let mut response = request.send().await.map_err(|e| {
        if e.is_timeout() {
            "Subscription download timed out"
        } else {
            "Subscription download failed"
        }
    })?;
    if !response.status().is_success() {
        return Err(format!(
            "Subscription returned HTTP {}",
            response.status().as_u16()
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Subscription read failed")?
    {
        if bytes.len() + chunk.len() > MAX_BYTES {
            return Err("Subscription exceeds 10 MiB".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let body = String::from_utf8(bytes).map_err(|_| "Expected UTF-8 subscription YAML")?;
    if item
        .get("name")
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().is_empty())
    {
        item.insert(
            "name".into(),
            json!(url.host_str().unwrap_or("Subscription")),
        );
    }
    if let Some(header) = response
        .headers()
        .get("subscription-userinfo")
        .and_then(|h| h.to_str().ok())
    {
        let mut extra = Map::new();
        for part in header.split(';') {
            if let Some((key, value)) = part.trim().split_once('=') {
                let key = key.trim();
                if matches!(key, "upload" | "download" | "total" | "expire") {
                    if let Ok(n) = value.trim().parse::<u64>() {
                        extra.insert(key.into(), json!(n));
                    }
                }
            }
        }
        if !extra.is_empty() {
            item.insert("extra".into(), Value::Object(extra));
        }
    }
    item.insert(
        "updated".into(),
        json!(SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()),
    );
    Ok(body)
}

#[cfg(windows)]
pub(super) fn source_changed(item: &Map<String, Value>, expected: &Value) -> bool {
    item.get("type").and_then(Value::as_str) == Some("remote")
        && item.get("substore") != Some(&Value::Bool(true))
        && ["url", "authToken", "userAgent"].iter().any(|key| {
            item.get(*key).and_then(Value::as_str).unwrap_or_default()
                != expected[*key].as_str().unwrap_or_default()
        })
}

pub(super) async fn refresh(
    app: Option<&AppHandle>,
    state: &ProfileState,
    config: &ConfigState,
    core: &CoreState,
    id: &str,
    edit: Option<(Map<String, Value>, Value)>,
) -> Result<Value, String> {
    let (previous, old_content) = {
        let _lock = state.lock_mutations().await;
        state.recover_pending_transaction(config)?;
        (
            profile_item(&config.profile_index()?, id)?.clone(),
            state.read_profile(id)?,
        )
    };
    if previous["type"] != "remote" {
        return Err("Only remote profiles can be refreshed".into());
    }
    let mut item = if let Some((item, expected)) = edit {
        if expected != previous || item.get("id").and_then(Value::as_str) != Some(id) {
            return Err("profileChanged".into());
        }
        item
    } else {
        previous.as_object().cloned().ok_or("Invalid profile")?
    };
    // Downloads run outside the lifecycle lock. Recheck both sources before publishing.
    let content = download(&mut item, config, app).await?;
    let _lock = state.lock_mutations().await;
    state.recover_pending_transaction(config)?;
    let index = config.profile_index()?;
    if core.is_closing()
        || profile_item(&index, id)? != &previous
        || state.read_profile(id)? != old_content
    {
        return Err("Profile changed while downloading. Retry the update.".into());
    }
    let parsed = parse_profile_yaml(&content, id)?;
    let normalized = serialize_profile_yaml(parsed.clone(), id)?;
    let same_overrides = item.get("override") == previous.get("override");
    if normalized == old_content && same_overrides {
        return state.update_profile_metadata(config, item);
    }
    let next = state.metadata_candidate(config, item)?;
    if index["current"] != id {
        state
            .validate_candidate(config, core, &content, id, &next)
            .await?;
    }
    #[cfg(windows)]
    {
        if index["current"] != id {
            config.publish_profile_pair(&next, format!("profiles/{id}.yaml"), normalized)?;
            return Ok(next);
        }
        let preferences = config.app_config()?;
        let runtime = state.compose_profile(
            parsed,
            Some(profile_item(&next, id)?),
            config.controlled_mihomo_config()?,
            &preferences,
            &config.override_index()?,
        )?;
        crate::config::runtime::commit_with_policy(core, runtime, Some(&preferences), || {
            config.publish_profile_pair(&next, format!("profiles/{id}.yaml"), normalized)?;
            Ok(next)
        })
        .await
    }
    #[cfg(not(windows))]
    {
        state
            .set_profile_str_locked(id, &content, config, core)
            .await?;
        ProfileState::update_index(config, next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_invalid_subscriptions() {
        for body in [
            "proxies: [",
            "<html>login</html>",
            "error: expired",
            "proxies: []",
        ] {
            assert!(validate_body(body).is_err());
        }
        assert!(validate_body("proxy-providers: {example: {type: http}}").is_ok());
        assert!(url(json!({"url":"file:///tmp/config"}).as_object().unwrap()).is_err());
    }

    #[tokio::test]
    async fn fetches_yaml_and_usage_from_loopback() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut item = json!({"type":"remote","url":format!("http://{address}/profile")})
            .as_object()
            .unwrap()
            .clone();
        let dir = tempfile::tempdir().unwrap();
        let config = ConfigState::new(dir.path().to_owned());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 4096];
            stream.read_exact(&mut buffer[..3]).await.unwrap();
            let _ = stream.read(&mut buffer).await.unwrap();
            stream.write_all(b"HTTP/1.1 200 OK\r\nSubscription-Userinfo: upload=11; total=99\r\nConnection: close\r\n\r\nproxies: [{name: example, type: direct}]\n").await.unwrap();
        });
        let result = download(&mut item, &config, None).await.unwrap();
        server.await.unwrap();
        assert!(result.contains("example"));
        assert_eq!(item["extra"]["upload"], 11);
        assert!(item["updated"].is_number());
    }
}
