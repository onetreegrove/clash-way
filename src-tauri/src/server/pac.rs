use axum::{
    extract::State,
    http::{header, HeaderValue},
    response::IntoResponse,
    routing::get,
    Router,
};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
use tokio::net::TcpListener;

#[derive(Clone)]
pub struct PacState {
    pub pac_port: Arc<AtomicU16>,
    pub socks_port: Arc<AtomicU16>,
}

async fn get_pac_script(State(state): State<PacState>) -> impl IntoResponse {
    let socks_port = state.socks_port.load(Ordering::Relaxed);
    let body = format!(
        r#"function FindProxyForURL(url, host) {{
        if (isPlainHostName(host) ||
            shExpMatch(host, "10.*") || 
            shExpMatch(host, "127.*") || 
            shExpMatch(host, "172.16.*") || 
            shExpMatch(host, "172.17.*") || 
            shExpMatch(host, "172.18.*") || 
            shExpMatch(host, "172.19.*") || 
            shExpMatch(host, "172.20.*") || 
            shExpMatch(host, "172.21.*") || 
            shExpMatch(host, "172.22.*") || 
            shExpMatch(host, "172.23.*") || 
            shExpMatch(host, "172.24.*") || 
            shExpMatch(host, "172.25.*") || 
            shExpMatch(host, "172.26.*") || 
            shExpMatch(host, "172.27.*") || 
            shExpMatch(host, "172.28.*") || 
            shExpMatch(host, "172.29.*") || 
            shExpMatch(host, "172.30.*") || 
            shExpMatch(host, "172.31.*") || 
            shExpMatch(host, "192.168.*") || 
            shExpMatch(host, "*.local") || 
            shExpMatch(host, "localhost")) {{
            return "DIRECT";
        }}
        return "SOCKS5 127.0.0.1:{}; DIRECT";
    }}"#,
        socks_port
    );
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-ns-proxy-autoconfig"),
        )],
        body,
    )
}

pub async fn start_pac_server(
    port: u16,
    state: PacState,
) -> Result<u16, Box<dyn std::error::Error + Send + Sync>> {
    let app = Router::new()
        .route("/pac", get(get_pac_script))
        .with_state(state.clone());
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = TcpListener::bind(&addr).await?;
    let bound_port = listener.local_addr()?.port();
    state.pac_port.store(bound_port, Ordering::Relaxed);
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            log::error!("PAC server running error: {}", e);
        }
    });
    Ok(bound_port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_pac_server() {
        let state = PacState {
            pac_port: Arc::new(AtomicU16::new(0)),
            socks_port: Arc::new(AtomicU16::new(7891)),
        };

        // Start server on port 0 for dynamic port allocation
        let bound_port = start_pac_server(0, state.clone())
            .await
            .expect("Failed to start PAC server");

        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        let url = format!("http://127.0.0.1:{}/pac", bound_port);
        let resp = reqwest::get(&url).await.expect("Failed to send request");
        assert!(resp.status().is_success());

        let headers = resp.headers();
        assert_eq!(
            headers.get(reqwest::header::CONTENT_TYPE).unwrap(),
            "application/x-ns-proxy-autoconfig"
        );

        let body = resp.text().await.expect("Failed to get body");
        assert!(body.contains("FindProxyForURL"));
        assert!(body.contains("isPlainHostName(host)"));
        assert!(body.contains("SOCKS5 127.0.0.1:7891; DIRECT"));
        assert_eq!(state.pac_port.load(Ordering::Relaxed), bound_port);
    }
}
