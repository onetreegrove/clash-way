use serde_json::Value;
use std::time::{Duration, Instant};

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "Network unavailable".into())
}

pub(crate) async fn bounded(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, String> {
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "Response interrupted")? {
        if chunk.len() > limit - bytes.len() {
            return Err("Response too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[tauri::command]
pub async fn fetch_ip_info(url: String) -> Result<Value, String> {
    if !matches!(
        url.as_str(),
        "https://api.ip.sb/geoip" | "https://ipwho.is/" | "https://api.ipapi.is/"
    ) {
        return Err("Unknown IP provider".into());
    }
    let response = client()?
        .get(url)
        .send()
        .await
        .map_err(|_| "IP lookup failed")?;
    let data: Value = serde_json::from_slice(&bounded(response, 65536).await?)
        .map_err(|_| "Invalid IP response")?;
    data["ip"]
        .as_str()
        .and_then(|ip| ip.parse::<std::net::IpAddr>().ok())
        .ok_or("Missing IP")?;
    Ok(data)
}

#[tauri::command]
pub async fn measure_latency(url: String) -> Result<u64, String> {
    let target = url::Url::parse(&url).map_err(|_| "Invalid address")?;
    if !matches!(target.scheme(), "http" | "https")
        || !target.username().is_empty()
        || target.password().is_some()
    {
        return Err("Expected HTTP(S) without credentials".into());
    }
    let request = client()?.head(target);
    let start = Instant::now();
    request.send().await.map_err(|_| "Connection failed")?;
    Ok(start.elapsed().as_millis().max(1) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn restricts_network_probes() {
        assert!(fetch_ip_info("https://ipwho.is.evil/".into())
            .await
            .is_err());
        for target in ["file:///etc/passwd", "https://user@example.org"] {
            assert!(measure_latency(target.into()).await.is_err());
        }
    }
}
