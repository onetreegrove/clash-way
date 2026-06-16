# Clash Party macOS Tauri 迁移实施计划 (Plan)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将 Clash Party 重构为纯 macOS 平台的 Tauri 2.0 应用，去除 Node.js 依赖，实现轻量化订阅解析。

**Architecture:** 前端 React 19 配合 Tauri IPC。后台 Rust 调起 Mihomo Core Sidecar，并通过 Axum 托管 PAC 脚本，通过 Rust 侧处理订阅过滤与合并。

**Tech Stack:** Tauri v2.0, Rust, React, TailwindCSS, HeroUI, Axum, reqwest, sysproxy

---

### Task 1: 初始化 Tauri 项目与前端迁移

**Files:**
- Create: `src-tauri/Cargo.toml`
- Create: `src-tauri/src/main.rs`
- Modify: `package.json`

- [ ] **Step 1: 运行初始化命令**

运行：
```bash
npm install @tauri-apps/cli@next --save-dev
npx tauri init --ci --app-name "clash-party" --window-title "Clash Party" --dist-dir "../dist" --dev-path "http://localhost:5173"
```
Expected: 生成 `src-tauri` 目录及基础配置文件。

- [ ] **Step 2: 配置 macOS 专属依赖**

编辑 `src-tauri/Cargo.toml`，确保包含以下依赖：
```toml
[dependencies]
tauri = { version = "2.0.0-rc", features = ["tray-icon"] }
tauri-plugin-shell = "2.0.0-rc"
tauri-plugin-autostart = "2.0.0-rc"
sysproxy = "0.7"
axum = "0.7"
tokio = { version = "1", features = ["full"] }
reqwest = { version = "0.11", features = ["json"] }
regex = "1"
serde = { version = "1.0", features = ["derive"] }
serde_yaml = "0.9"
cocoa = "0.25"
objc = "0.2"
```

- [ ] **Step 3: 检查 `auto_commit` 设置**
检查 `.agent/config.yml` 配置文件以确定是否进行自动提交。若 `auto_commit: true` 则执行：
```bash
git add src-tauri package.json
git commit -m "chore: initialize tauri for macos"
```

---

### Task 2: Rust 侧订阅下载与过滤解析器实现

**Files:**
- Create: `src-tauri/src/sub/mod.rs`
- Create: `src-tauri/src/sub/parser.rs`
- Create: `src-tauri/src/sub/filter.rs`

- [ ] **Step 1: 编写订阅解析与过滤的 Rust 代码**

在 `src-tauri/src/sub/filter.rs` 中实现节点匹配与重命名规则：
```rust
use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone)]
pub struct FilterRule {
    pub include_keywords: Vec<String>,
    pub exclude_keywords: Vec<String>,
    pub rename_regex: String,
    pub rename_replace: String,
}

pub fn filter_nodes(nodes: Vec<serde_yaml::Value>, rule: &FilterRule) -> Vec<serde_yaml::Value> {
    let re = Regex::new(&rule.rename_regex).unwrap();
    nodes.into_iter().filter(|node| {
        let name = node.get("name").and_then(|v| v.as_str()).unwrap_or("");
        // 包含性检查
        let matches_include = rule.include_keywords.is_empty() || rule.include_keywords.iter().any(|k| name.contains(k));
        // 排除性检查
        let matches_exclude = !rule.exclude_keywords.is_empty() && rule.exclude_keywords.iter().any(|k| name.contains(k));
        matches_include && !matches_exclude
    }).map(|mut node| {
        if let Some(name_val) = node.get_mut("name") {
            if let Some(name_str) = name_val.as_str() {
                let new_name = re.replace_all(name_str, &rule.rename_replace).to_string();
                *name_val = serde_yaml::Value::String(new_name);
            }
        }
        node
    }).collect()
}
```

- [ ] **Step 2: 编写下载合并逻辑**

在 `src-tauri/src/sub/parser.rs` 中：
```rust
use reqwest::Client;
use std::error::Error;

pub async fn fetch_subscription(url: &str) -> Result<String, Box<dyn Error>> {
    let client = Client::new();
    let res = client.get(url)
        .header("User-Agent", "clash-party/tauri")
        .send()
        .await?
        .text()
        .await?;
    Ok(res)
}
```

- [ ] **Step 3: 检查 `auto_commit` 设置**
若 `auto_commit: true` 则执行：
```bash
git add src-tauri/src/sub/
git commit -m "feat: implement rust subscription downloader and filter"
```

---

### Task 3: macOS 原生 NSWindow 流量悬浮窗实现

**Files:**
- Create: `src-tauri/src/sys/window.rs`
- Modify: `src-tauri/src/main.rs`

- [ ] **Step 1: 编写 macOS 原生置顶悬浮窗控制代码**

在 `src-tauri/src/sys/window.rs` 中：
```rust
use tauri::{AppHandle, Manager};
use cocoa::appkit::{NSWindow, NSWindowCollectionBehavior, NSWindowLevel};
use cocoa::base::{id, nil};

pub fn setup_floating_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("widget") {
        let ns_window = window.ns_window().unwrap() as id;
        unsafe {
            // 设置窗口层级为置顶浮动层
            ns_window.setLevel_(NSWindowLevel::NSFloatingWindowLevel as i64);
            // 设置窗口跨 Space 显示
            ns_window.setCollectionBehavior_(
                NSWindowCollectionBehavior::NSWindowCollectionBehaviorCanJoinAllSpaces
            );
            // 忽略鼠标穿透事件
            ns_window.setIgnoresMouseEvents_(true);
        }
    }
}
```

- [ ] **Step 2: 在 App 初始化时调用配置**
修改 `src-tauri/src/main.rs`：
```rust
mod sys;

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            sys::window::setup_floating_window(&app.handle());
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
```

- [ ] **Step 3: 检查 `auto_commit` 设置**
若 `auto_commit: true` 则执行：
```bash
git add src-tauri/src/sys/window.rs src-tauri/src/main.rs
git commit -m "feat: implement macos native floating window setup"
```

---

### Task 4: Axum PAC Web 服务与系统代理控制

**Files:**
- Create: `src-tauri/src/sys/proxy.rs`
- Create: `src-tauri/src/server/pac.rs`

- [ ] **Step 1: 实现 macOS 系统代理开关**

在 `src-tauri/src/sys/proxy.rs` 中使用 `sysproxy` crate：
```rust
use sysproxy::Sysproxy;

pub fn set_system_proxy(enable: bool, host: &str, port: u16) {
    let mut proxy = Sysproxy {
        enable,
        host: host.to_string(),
        port,
        bypass: "localhost,127.0.0.1".to_string(),
    };
    proxy.write_to_system().unwrap();
}
```

- [ ] **Step 2: 建立轻量级 Axum PAC HTTP 服务**

在 `src-tauri/src/server/pac.rs` 中：
```rust
use axum::{routing::get, Router};
use std::net::SocketAddr;

async fn get_pac_script() -> &'static str {
    r#"function FindProxyForURL(url, host) {
        if (shExpMatch(host, "10.*") || shExpMatch(host, "127.*") || shExpMatch(host, "localhost")) {
            return "DIRECT";
        }
        return "SOCKS5 127.0.0.1:7890; DIRECT";
    }"#
}

pub async fn start_pac_server(port: u16) {
    let app = Router::new().route("/pac", get(get_pac_script));
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    axum::Server::bind(&addr)
        .serve(app.into_make_service())
        .await
        .unwrap();
}
```

- [ ] **Step 3: 检查 `auto_commit` 设置**
若 `auto_commit: true` 则执行：
```bash
git add src-tauri/src/sys/proxy.rs src-tauri/src/server/pac.rs
git commit -m "feat: implement system proxy control and local pac server"
```

---

### Task 5: Mihomo Core Sidecar 进程生命周期与提权管理

**Files:**
- Modify: `src-tauri/src/main.rs`
- Create: `src-tauri/src/core/mod.rs`

- [ ] **Step 1: 通过 tauri-plugin-shell 启动 Mihomo 内核**

在 `src-tauri/src/core/mod.rs` 中管理守护进程：
```rust
use tauri_plugin_shell::ShellExt;
use tauri::AppHandle;

pub fn start_mihomo_core(app: &AppHandle) {
    let shell = app.shell();
    let sidecar = shell.sidecar("mihomo").unwrap();
    let (_rx, _tx) = sidecar.spawn().expect("failed to spawn mihomo sidecar");
}
```

- [ ] **Step 2: 处理 macOS 提权**
在 `start_mihomo_core` 中加入在启用 TUN 时唤起提权授权的代码：
```rust
use std::process::Command;

pub fn run_with_elevation() {
    // macOS 专属 AppleScript 提权
    let status = Command::new("osascript")
        .args(&["-e", "do shell script \"chmod +x /usr/local/bin/mihomo && chown root /usr/local/bin/mihomo\" with administrator privileges"])
        .status()
        .expect("failed to run elevation dialog");
    assert!(status.success());
}
```

- [ ] **Step 3: 检查 `auto_commit` 设置**
若 `auto_commit: true` 则执行：
```bash
git add src-tauri/src/core/
git commit -m "feat: implement sidecar core manager and elevation script"
```

---

### Task 6: 自动化构建、公证签名与打包

**Files:**
- Create: `src-tauri/tauri.conf.json`
- Create: `.github/workflows/release.yml`

- [ ] **Step 1: 配置 macOS 打包公证签名**

在 `src-tauri/tauri.conf.json` 中配置 Bundle 属性：
```json
{
  "bundle": {
    "active": true,
    "category": "DeveloperTool",
    "copyright": "Copyright 2026 Clash Party",
    "macOS": {
      "signingIdentity": "Developer ID Application: Your Name (TeamID)",
      "entitlements": "Entitlements.plist",
      "minimumSystemVersion": "12.0"
    }
  }
}
```

- [ ] **Step 2: 配置 GitHub Release Action**
在 `.github/workflows/release.yml` 中配置自动化打包公证流程，集成 `notarytool` 保证通过 macOS Gatekeeper。

- [ ] **Step 3: 检查 `auto_commit` 设置**
若 `auto_commit: true` 则执行：
```bash
git add src-tauri/tauri.conf.json .github/workflows/release.yml
git commit -m "chore: configure release and macos codesign/notarization"
```
