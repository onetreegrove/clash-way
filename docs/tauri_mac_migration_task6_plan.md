# Clash Party macOS Tauri 迁移 - Task 6 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 配置 macOS 应用沙箱权限声明（Entitlements.plist），调整 tauri.conf.json 打包配置，并建立支持渐进式代码签名与公证的 GitHub Actions 自动化发布工作流。

**Architecture:** 
1. 编写 `src-tauri/Entitlements.plist`，声明应用的网络客户端和服务器监听特权；
2. 在 `tauri.conf.json` 引入 entitlements 权限声明并配置目标平台；
3. 创建 `.github/workflows/release.yml` 实现基于 `tauri-apps/tauri-action` 的自动化打包流，整合多平台 macOS sidecar 二进制自动下载与渐进式代码签名环境。

**Tech Stack:** Tauri v2.0, GitHub Actions, Apple Codesign & Notarization

---

### Task 1: macOS 沙箱权限声明与打包配置

**Files:**
- Create: `src-tauri/Entitlements.plist`
- Modify: `src-tauri/tauri.conf.json`

- [ ] **Step 1: 创建 `Entitlements.plist` 权限配置文件**
在 `src-tauri/` 目录下创建 `Entitlements.plist`：

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>com.apple.security.app-sandbox</key>
    <false/>
    <key>com.apple.security.network.client</key>
    <true/>
    <key>com.apple.security.network.server</key>
    <true/>
</dict>
</plist>
```

- [ ] **Step 2: 在 `tauri.conf.json` 中配置 macOS 打包参数**
修改 `src-tauri/tauri.conf.json`，在 `bundle` 节点下增加 `macOS` 配置：

```json
{
  "$schema": "../node_modules/@tauri-apps/cli/config.schema.json",
  "productName": "clash-party",
  "version": "0.1.0",
  "identifier": "com.tauri.dev",
  "build": {
    "frontendDist": "../dist",
    "devUrl": "http://localhost:5173",
    "beforeDevCommand": "npm run dev",
    "beforeBuildCommand": "npm run build"
  },
  "app": {
    "windows": [
      {
        "title": "Clash Party",
        "width": 800,
        "height": 600,
        "resizable": true,
        "fullscreen": false
      },
      {
        "label": "widget",
        "title": "Clash Party Widget",
        "width": 180,
        "height": 45,
        "resizable": false,
        "decorations": false,
        "transparent": true,
        "alwaysOnTop": true,
        "visible": false,
        "fullscreen": false
      }
    ],
    "security": {
      "csp": null
    }
  },
  "bundle": {
    "active": true,
    "targets": ["dmg"],
    "externalBin": [
      "bin/mihomo"
    ],
    "macOS": {
      "signingIdentity": null,
      "entitlements": "Entitlements.plist",
      "minimumSystemVersion": "13.0"
    },
    "icon": [
      "icons/32x32.png",
      "icons/128x128.png",
      "icons/128x128@2x.png",
      "icons/icon.icns",
      "icons/icon.ico"
    ]
  }
}
```

- [ ] **Step 3: 本地编译运行校验**
在 `src-tauri` 目录下运行 `cargo check` 确认没有任何配置解析或编译冲突错误。

运行命令：
```bash
cargo check
```
Expected: 提示 `Finished dev profile [unoptimized + debuginfo] target(s) in ...`，编译成功无警告或报错。

- [ ] **Step 4: 检查 `auto_commit` 设置**
检查 `.agent/config.yml` 以确认是否开启 `auto_commit`。由于本项目中 `auto_commit: false`，跳过提交，仅在命令行打印：
`"Skipping commit (auto_commit: false)."`

---

### Task 2: 配置 GitHub Actions 自动构建与发布流水线

**Files:**
- Create: `.github/workflows/release.yml`

- [ ] **Step 1: 创建 GitHub Actions 工作流配置文件**
在项目根目录下创建 `.github/workflows/release.yml`：

```yaml
name: Release

on:
  push:
    tags:
      - 'v*'
  workflow_dispatch:

jobs:
  release:
    permissions:
      contents: write
    runs-on: macos-latest
    
    steps:
      - name: Checkout repository
        uses: actions/checkout@v4

      - name: Install Node.js
        uses: actions/setup-node@v4
        with:
          node-version: 20
          cache: 'npm'

      - name: Install Rust
        uses: dtolnay/rust-toolchain@stable
        with:
          targets: aarch64-apple-darwin, x86_64-apple-darwin

      - name: Install dependencies
        run: npm ci

      - name: Download Mihomo Sidecars
        run: |
          mkdir -p src-tauri/bin
          # 下载 x86_64 平台内核
          curl -L -o src-tauri/bin/mihomo-x86_64-apple-darwin.gz https://github.com/MetaCubeX/mihomo/releases/download/v1.18.9/mihomo-darwin-amd64-compatible-v1.18.9.gz
          gunzip -f src-tauri/bin/mihomo-x86_64-apple-darwin.gz
          chmod +x src-tauri/bin/mihomo-x86_64-apple-darwin

          # 下载 aarch64 平台内核
          curl -L -o src-tauri/bin/mihomo-aarch64-apple-darwin.gz https://github.com/MetaCubeX/mihomo/releases/download/v1.18.9/mihomo-darwin-arm64-v1.18.9.gz
          gunzip -f src-tauri/bin/mihomo-aarch64-apple-darwin.gz
          chmod +x src-tauri/bin/mihomo-aarch64-apple-darwin

      - name: Build Tauri Application
        uses: tauri-apps/tauri-action@v0
        env:
          GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}
          APPLE_CERTIFICATE: ${{ secrets.APPLE_CERTIFICATE }}
          APPLE_CERTIFICATE_PASSWORD: ${{ secrets.APPLE_CERTIFICATE_PASSWORD }}
          APPLE_SIGNING_IDENTITY: ${{ secrets.APPLE_SIGNING_IDENTITY }}
          APPLE_ID: ${{ secrets.APPLE_ID }}
          APPLE_PASSWORD: ${{ secrets.APPLE_PASSWORD }}
        with:
          tagName: ${{ github.ref_name }}
          releaseName: 'Clash Party v__VERSION__'
          releaseBody: 'Clash Party macOS Tauri release.'
          releaseDraft: true
          prerelease: false
          args: '--target universal-apple-darwin'
```

- [ ] **Step 2: 本地校验构建工作流的 Sidecar 下载脚本**
在 `/Users/justonetree/wwwroot/clash-party-tuari/.worktrees/tauri-mac-migration` 下手动运行 `Download Mihomo Sidecars` 步骤，验证内核下载与解压脚本是否能够正确运行。

运行命令：
```bash
mkdir -p src-tauri/bin
curl -L -o src-tauri/bin/mihomo-x86_64-apple-darwin.gz https://github.com/MetaCubeX/mihomo/releases/download/v1.18.9/mihomo-darwin-amd64-compatible-v1.18.9.gz
gunzip -f src-tauri/bin/mihomo-x86_64-apple-darwin.gz
chmod +x src-tauri/bin/mihomo-x86_64-apple-darwin
curl -L -o src-tauri/bin/mihomo-aarch64-apple-darwin.gz https://github.com/MetaCubeX/mihomo/releases/download/v1.18.9/mihomo-darwin-arm64-v1.18.9.gz
gunzip -f src-tauri/bin/mihomo-aarch64-apple-darwin.gz
chmod +x src-tauri/bin/mihomo-aarch64-apple-darwin
```
Expected: 脚本运行成功，无网络失败报错，且在 `src-tauri/bin` 下生成了大小约 10MB+ 的真实的 `mihomo-x86_64-apple-darwin` 和 `mihomo-aarch64-apple-darwin` 可执行二进制文件。

- [ ] **Step 3: 检查 `auto_commit` 设置**
检查 `.agent/config.yml` 以确认是否开启 `auto_commit`。由于本项目中 `auto_commit: false`，跳过提交，仅在命令行打印：
`"Skipping commit (auto_commit: false)."`
