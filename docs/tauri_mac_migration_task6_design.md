# Clash Party macOS Tauri 迁移 - Task 6 设计规格说明书

## 1. 任务概述
本设计说明书针对 Task 6 (自动化构建、公证签名与打包) 进行详细规划。目标是建立一个稳定、可扩展的 macOS 应用编译与发布流水线，同时支持本地和 CI/CD 环境。

## 2. 方案设计：渐进式签名与公证机制 (Scheme B)
为了在不强求配置 Apple 开发者凭证的情况下成功编译与发布，我们将流水线设计为具有“渐进式签名与公证”的能力：
1. **未配置 Secrets (默认自签名)**：工作流将跳过正式的 Apple Keychain 导入和 `notarytool` 上传，直接利用 macOS SDK 的 Ad-hoc 签名方式生成 `.dmg` 包，并在 GitHub Draft Release 中发布。
2. **已配置 Secrets (自动公证)**：一旦在 GitHub 项目的 Settings -> Secrets 中录入 `APPLE_CERTIFICATE`、`APPLE_ID` 等环境变量，工作流将自动激活正式的 Developer ID 代码签名，并调用 Apple 的公证服务器进行公证，确保打包出来的 dmg 在其他 macOS 设备上不会被 Gatekeeper 拦截。

---

## 3. 详细配置文件与结构

### 3.1 `Entitlements.plist` (沙箱与网络权限配置)
创建 `src-tauri/Entitlements.plist`，为应用授予网络连接和本地监听权限：

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <!-- 允许应用连接外部网络（如获取订阅、连接 API） -->
    <key>com.apple.security.network.client</key>
    <true/>
    <!-- 允许应用监听端口（本地 PAC Web 服务及 SOCKS5 端口监听） -->
    <key>com.apple.security.network.server</key>
    <true/>
</dict>
</plist>
```

### 3.2 `tauri.conf.json` 配置调整
在 `src-tauri/tauri.conf.json` 中配置 macOS 构建相关的属性，特别声明 entitlements 和最低系统版本：

```json
{
  "bundle": {
    "active": true,
    "targets": ["dmg"],
    "macOS": {
      "signingIdentity": null,
      "entitlements": "Entitlements.plist",
      "minimumSystemVersion": "13.0"
    }
  }
}
```

### 3.3 GitHub Actions 工作流配置 (`.github/workflows/release.yml`)
在 `.github/workflows/release.yml` 中定义编译与打包流程：
*   在 `macos-latest` 平台构建。
*   安装 Apple Silicon (`aarch64`) 和 Intel (`x86_64`) 的 Rust 编译目标，支持 Universal Binary 的跨平台打包。
*   在打包前，自动从 MetaCubeX 官方仓库下载真实稳定的 macOS `mihomo` 核心二进制，并以正确的 Sidecar 命名规范放置到 `src-tauri/bin/` 中。
*   使用 `tauri-apps/tauri-action` 完成打包，并根据 Secrets 的存在状态执行渐进式签名与公证。

---

## 4. 验证与测试标准
1. **编译检查**：在本地运行 `cargo check` 和 `cargo test`，确保添加 entitlements 后没有编译冲突。
2. **本地模拟打包测试**：在本地运行 `npm run tauri build -- --target universal-apple-darwin`，检查是否能在 `src-tauri/target` 成功生成通用架构的未签名 dmg 包。
3. **YAML 语法检查**：确保 GitHub Workflows 配置语法正确。
