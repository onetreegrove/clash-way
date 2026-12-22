use crate::{config::ConfigState, core::CoreState, network::bounded};
#[cfg(target_os = "macos")]
use serde_json::json;
use serde_json::Value;
use std::{net::TcpListener, process::Stdio, time::Duration};
use tauri::{AppHandle, Manager};
use tokio::{
    process::{Child, Command},
    sync::Mutex,
};

struct Running {
    child: Child,
    url: url::Url,
    client: reqwest::Client,
}

impl Running {
    async fn list(&self, kind: &str) -> Result<Vec<Value>, String> {
        let response = self
            .client
            .get(format!("{}/api/{kind}", self.url))
            .send()
            .await
            .map_err(|_| "Sub-Store unavailable")?;
        let mut body: Value = serde_json::from_slice(&bounded(response, 2 * 1024 * 1024).await?)
            .map_err(|_| "Invalid Sub-Store response")?;
        serde_json::from_value(body["data"].take()).map_err(|_| "Invalid Sub-Store list".into())
    }

    async fn start(app: &AppHandle) -> Result<Self, String> {
        let dir = app
            .path()
            .resource_dir()
            .map_err(|e| e.to_string())?
            .join("substore");
        #[cfg(debug_assertions)]
        let dir = if dir.exists() {
            dir
        } else {
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("substore-runtime")
        };
        let data = app
            .path()
            .app_data_dir()
            .map_err(|e| e.to_string())?
            .join("substore");
        std::fs::create_dir_all(&data).map_err(|e| e.to_string())?;
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|s| s.local_addr())
            .map_err(|e| e.to_string())?
            .port();
        let base = format!("http://127.0.0.1:{port}");
        let mut secret = [0_u8; 24];
        getrandom::getrandom(&mut secret).map_err(|e| e.to_string())?;
        use base64::Engine;
        let route = format!(
            "/{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret)
        );
        let url = url::Url::parse(&format!("{base}{route}")).map_err(|e| e.to_string())?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|_| "Client initialization failed")?;
        let child = Command::new(dir.join("node"))
            .env_clear()
            .current_dir(&data)
            .env("HOME", &data)
            .env("CW_PARENT", std::process::id().to_string())
            .env("SUB_STORE_BACKEND_MERGE", "1")
            .env("SUB_STORE_FRONTEND_BACKEND_PATH", route)
            .env("SUB_STORE_DATA_BASE_PATH", &data)
            .env("SUB_STORE_FRONTEND_PATH", dir.join("web"))
            .env("SUB_STORE_BACKEND_API_HOST", "127.0.0.1")
            .env("SUB_STORE_BACKEND_API_PORT", port.to_string())
            .env("SUB_STORE_CORS_ALLOWED_ORIGINS", base)
            .arg("--permission")
            .arg(format!("--allow-fs-read={}", dir.display()))
            .arg(format!("--allow-fs-read={}", data.display()))
            .arg(format!("--allow-fs-write={}", data.display()))
            .arg("--require")
            .arg(dir.join("parent.cjs"))
            .arg(dir.join("backend.cjs"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("Sub-Store launch failed: {e}"))?;
        let mut run = Self { child, url, client };
        let ready = tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                if run.child.try_wait().ok() != Some(None) {
                    return false;
                }
                if run.list("subs").await.is_ok() {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        })
        .await
        .unwrap_or(false);
        if !ready {
            let _ = run.child.kill().await;
            return Err("Sub-Store did not become ready".into());
        }
        Ok(run)
    }
}

#[derive(Default)]
pub struct Service(Mutex<Option<Running>>);
impl Service {
    pub async fn stop(&self) {
        let mut guard = self.0.lock().await;
        if let Some(mut running) = guard.take() {
            let _ = running.child.kill().await;
        }
    }
    async fn ensure<'a>(
        &self,
        app: &AppHandle,
        slot: &'a mut Option<Running>,
    ) -> Result<&'a Running, String> {
        if cfg!(windows)
            || app.state::<CoreState>().is_closing()
            || app.state::<ConfigState>().app_config()?["useSubStore"] == false
        {
            return Err("Sub-Store disabled".into());
        }
        if let Some(run) = slot {
            if run.child.try_wait().ok() != Some(None) || run.list("subs").await.is_err() {
                let _ = run.child.kill().await;
                *slot = None;
            }
        }
        if slot.is_none() {
            *slot = Some(match Running::start(app).await {
                Ok(run) => run,
                Err(_) => Running::start(app).await?,
            });
        }
        slot.as_ref().ok_or_else(|| "Sub-Store unavailable".into())
    }
}

#[tauri::command]
pub async fn stop_substore(app: AppHandle) {
    app.state::<Service>().stop().await;
}

#[cfg(target_os = "macos")]
#[tauri::command]
pub async fn open_substore(app: AppHandle) -> Result<Value, String> {
    let service = app.state::<Service>();
    let mut guard = service.0.lock().await;
    let run = service.ensure(&app, &mut guard).await?;
    let mut entries = vec![];
    for (kind, path) in [
        ("subs", "/download/"),
        ("collections", "/download/collection/"),
    ] {
        for entry in run.list(kind).await? {
            if let Some(name) = entry["name"].as_str() {
                let item = format!("{path}{name}");
                if validate(&item).is_ok() {
                    entries.push(json!({"name":name,"path":item}));
                }
            }
        }
    }
    let mut ui = run.url.clone();
    ui.set_path("/");
    ui.query_pairs_mut().append_pair("api", run.url.as_str());
    Ok(json!({"url":ui.as_str(),"entries":entries}))
}

pub fn validate(path: &str) -> Result<&str, String> {
    path.strip_prefix("/download/collection/")
        .or_else(|| path.strip_prefix("/download/"))
        .filter(|name| {
            !matches!(*name, "" | "." | "..")
                && name.len() <= 512
                && !name.contains(['/', '\\', '%', '?', '#'])
                && !name.chars().any(char::is_control)
        })
        .ok_or_else(|| "Invalid Sub-Store subscription name".into())
}

pub async fn resolve(app: &AppHandle, path: &str) -> Result<url::Url, String> {
    let name = validate(path)?;
    let service = app.state::<Service>();
    let mut guard = service.0.lock().await;
    let mut url = service.ensure(app, &mut guard).await?.url.clone();
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| "Bad Sub-Store address")?;
        segments.push("download");
        if path.starts_with("/download/collection/") {
            segments.push("collection");
        }
        segments.push(name);
    }
    url.query_pairs_mut().append_pair("target", "ClashMeta");
    Ok(url)
}

#[test]
fn subscription_paths_are_relative_and_confined() {
    for path in [
        "/download/..",
        "/download/%2f",
        "/download/../api",
        "/download/a?url=b",
        "https://evil",
    ] {
        assert!(validate(path).is_err())
    }
    assert_eq!(validate("/download/collection/测试 1").unwrap(), "测试 1");
}
