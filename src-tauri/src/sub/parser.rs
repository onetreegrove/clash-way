use reqwest::Client;
use std::error::Error;

pub async fn fetch_subscription(url: &str) -> Result<String, Box<dyn Error>> {
    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let res = client
        .get(url)
        .header("User-Agent", "clash-way/tauri")
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn test_fetch_subscription_success() {
        // Start a local dummy HTTP server to mock a subscription response
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_url = format!("http://{}", addr);

        let handle = tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                // Read request header
                let mut buf = [0; 1024];
                let _ = socket.read(&mut buf).await;

                let body = "proxypages: test-yaml-content-subscription\n";
                // Send a simple HTTP/1.1 response with mock clash YAML content
                let response = format!(
                    "HTTP/1.1 200 OK\r\n\
                     Content-Type: text/yaml\r\n\
                     Content-Length: {}\r\n\
                     Connection: close\r\n\r\n\
                     {}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
            }
        });

        let result = fetch_subscription(&server_url).await;
        assert!(result.is_ok());
        assert_eq!(
            result.unwrap(),
            "proxypages: test-yaml-content-subscription\n"
        );

        let _ = handle.await;
    }

    #[tokio::test]
    async fn test_fetch_subscription_failure() {
        // Fetch from an invalid url on a closed local port to guarantee connection failure
        let result = fetch_subscription("http://127.0.0.1:1").await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_fetch_subscription_status_error() {
        // Start a local dummy HTTP server to mock a 500 Internal Server Error
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_url = format!("http://{}", addr);

        let handle = tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                // Read request header
                let mut buf = [0; 1024];
                let _ = socket.read(&mut buf).await;

                // Send a 500 Internal Server Error response
                let response = "HTTP/1.1 500 Internal Server Error\r\n\
                                Content-Length: 0\r\n\
                                Connection: close\r\n\r\n";
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
            }
        });

        let result = fetch_subscription(&server_url).await;
        assert!(result.is_err());

        // Verify that the error is an HTTP status error
        let err_msg = format!("{:?}", result.err().unwrap());
        assert!(
            err_msg.contains("status") || err_msg.contains("Status") || err_msg.contains("500")
        );

        let _ = handle.await;
    }
}
