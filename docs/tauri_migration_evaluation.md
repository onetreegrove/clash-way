# Clash Party (Mihomo Party) Tauri 迁移评估报告 (聚焦 macOS 平台)

## 一、 评估背景与核心结论

本评估报告**不考虑跨平台影响，仅聚焦于最新 macOS 系统（如 macOS Sequoia / Sonoma 等，默认 Apple Silicon 架构环境）**。

Clash Party 目前是一个基于 **Electron + React + TypeScript** 的跨平台代理客户端，其包含复杂的系统底层交互（如系统代理设置、TUN 模式网卡接管、管理员提权、开机自启等）和后台服务（嵌入的 Node.js Worker 运行 Sub-Store、内置 Express HTTP/PAC 服务器）。

经评估，**如果仅聚焦于 macOS 平台，使用 Tauri (v2) 重构的技术可行性极高，重写意义显著，且风险大幅降低**。

*   **核心收益**：安装包可从 **~150MB+ (dmg) 缩减至 8-12MB 左右**；运行时内存占用可减少 60% 以上；可深度集成 macOS 系统级能力（如 `NSWindow` 原生特效、`SMAppService` 现代化自启等），且在 M 芯片上功耗极低。
*   **重写难点**：Sub-Store 的 Node.js 依赖依然是主要瓶颈，需在 macOS 上采用轻量级桥接或用 Rust 重新解析订阅。

---

## 二、 macOS 专属模块迁移与替换方案分析

| 模块名称 | 原 Electron 实现 (macOS 侧) | Tauri (Rust) 替换方案 (仅限 macOS) | 迁移难度 |
| :--- | :--- | :--- | :--- |
| **内核生命周期管理** | `child_process.spawn` 启动 `mihomo-darwin` | 使用 Rust 的 `std::process::Command` 调起侧载的 Darwin 架构二进制 | **易** |
| **内核 API 通信 (流数据)** | `ws` 链接本地 Unix Domain Socket | Rust 侧使用 `tokio-tungstenite` 通过 Unix Socket 读取并推送至前端 | **中等** |
| **系统代理设置** | 加载 Node 原生模块 `sysproxy-rs` (.node) | 直接在 Rust 引入 `sysproxy` crate，无縫调用 macOS 系统 `scutil` / `networksetup` 底层 API | **易** |
| **开机自启** | 通过 `app.setLoginItemSettings` 或 LaunchAgent | 使用 `tauri-plugin-autostart` 或直接在 Rust 中通过 `SMAppService`（macOS 13+ 官方推荐）进行注册 | **易** |
| **系统提权 (TUN模式)** | 通过 `osascript -e` 授权执行 shell 脚本修改网卡路由 | 使用 Rust 执行 `osascript` 授权，或在 `/Library/PrivilegedHelperTools` 下注册常驻提权 Helper 服务 | **中等** |
| **Sub-Store 后台服务** | Node.js `worker_threads` | **方案A**：将 macOS 版的极简 Node 编译为 Sidecar 随包分发（增加约 25MB 体积）<br>**方案B**：在 Rust 侧重新实现核心订阅转换逻辑（首选，彻底剥离 Node） | **极难** |
| **PAC 脚本本地托管** | 内置 `express` HTTP 服务器 | 在 Rust 侧使用 `axum` / `warp` 启动轻量级本地 HTTP 服务（绑定 127.0.0.1） | **易** |
| **备份与云同步** | `adm-zip` 压缩 + `axios` 提交 WebDAV / Gist | Rust 的 `zip` 库 + `reqwest` 异步 HTTP 库 | **易** |
| **悬浮窗 / 流量挂件** | 半透明、无边框的子 `BrowserWindow` | Tauri 多窗口支持。通过 Rust 底层调用 `NSWindow`（设置 `level` 为 `NSFloatingWindowLevel`，设置 `collectionBehavior` 跨 Space 显示） | **中等** |
| **配置文件加密** | `age-encryption` (JS 版) | 直接使用 Rust 的 `age` crate 进行加密 | **易** |

---

## 三、 聚焦 macOS 平台的重写收益 (Significance)

1.  **极致的轻量化与能效比**：
    *   **包体积**：Electron 需要打包整个 Chromium。在 Mac 上，由于必须同时支持 Intel/ARM 双架构（Universal Binary），dmg 包往往在 150MB+ 以上。Tauri 直接使用 macOS 内置的 WebKit 框架，打包出的二进制仅有 **8-12MB** 左右。
    *   **能耗与内存**：Electron 应用在 macOS 上是著名的“电池杀手”。Tauri 使用系统 WebKit，在闲置时 Rust 后台和渲染进程的内存占用可控制在 **40-60MB**，且得益于 Rust 对系统资源的极低占用，能耗指数（Energy Impact）接近 0，显著延长 Mac 的续航。
2.  **更原生的 macOS 视觉与交互体验**：
    *   **毛玻璃效果**：在 macOS 上，Tauri 能够通过 `tauri-plugin-effect` (或在 Rust 侧直接修改 `NSWindow` 的 `visualEffectView`)，完美实现苹果原生的 **Vibrancy (Mica / Acrylic)** 材质毛玻璃背景，视觉高级感远超 Electron 自带的简单透明度设置。
    *   **悬浮窗体验**：利用 Rust 对 `cocoa` API 的直接操作，可以精细控制悬浮流量挂件的交互——支持完美的鼠标穿透、背景模糊、跨虚拟桌面（Spaces）吸附、以及排除在 Exposé（调度中心）之外，达到原生 Mac 挂件的级别。
    *   **通知中心**：原生调用 macOS Notification Center，无需 Electron 复杂的桥接，支持富文本通知与操作按钮。
3.  **安全性提升**：
    *   在 macOS 环境下，Electron 应用常因 IPC Preload 暴露导致提权执行任意命令的隐患。Tauri 拥有精细化的命令白名单和沙箱限制，可大大降低被恶意配置文件攻击的风险。

---

## 四、 macOS 环境下的特有挑战与风险 (Risks & Challenges)

1.  **Monaco Editor 在 WebKit 下的兼容性**：
    *   Electron 自带 Chromium，而 Tauri 在 Mac 上使用的是系统内置的 WebKit（Safari 内核）。
    *   虽然 WebKit 近年对现代 JS 的支持非常完善，但在高频文字输入、代码补全（特别是 Monaco Editor 渲染数千行 YAML 配置文件时），WebKit 可能会出现特定于 macOS 的渲染延迟、输入法（尤其是中文拼音输入法）候选框位置偏移或选词抖动等问题，需要进行专门的前端性能调优。
2.  **Sub-Store JavaScript 运行瓶颈**：
    *   Sub-Store 是该项目的核心痛点。作为纯 Node.js 服务，如果仅保留 Mac 平台，也必须面对 Node 依赖。
    *   如果使用 Sidecar 模式打包 Node.js 运行时，在 Apple Silicon 芯片上需要处理 Universal 编译架构（确保 Node 二进制也是 arm64 架构），这会导致体积增加 ~25MB。如果用 Rust 重写其核心订阅解析算法，虽然最纯粹，但开发周期会被极大拉长。
3.  **App Store 与 macOS 签名认证机制 (Gatekeeper)**：
    *   macOS 对外置的可执行二进制（Sidecar 模式下的 `mihomo` 内核）有极其严格的公证（Notarization）要求。
    *   在 Electron 中，打包工具会递归对 sidecars 进行签名。在 Tauri 中，由于侧载二进制会被打包进 App Bundle 的 `Resources` 目录，必须在构建脚本中对 `mihomo` 内核单独进行签名和公证，否则用户在双击启动时会遭遇 Gatekeeper 报错（“无法确认开发者”或“已被损坏”）。

---

## 五、 聚焦 macOS 的迁移路线图

### 阶段 1：构建 macOS 专属脚手架与基础代理功能 (1.5 人月)
1.  **框架初始化**：搭建 Tauri 2.0 脚手架，通过 Cargo 引入 `cocoa`、`objc` 等 macOS 底层开发 crate。
2.  **前端适配**：将 React 代码迁移至 WebKit 渲染环境，全面对接 `tauri-plugin-effect`，实现毛玻璃背景。
3.  **代理控制**：在 Rust 侧集成 `sysproxy` crate，实现一键开关 macOS 系统代理。
4.  **内核拉起**：实现 Apple Silicon 原生侧载 `mihomo`，通过 UDS (Unix Domain Socket) 完成后台数据通信。

### 阶段 2：系统特性与悬浮挂件原生化 (1 人月)
1.  **流量悬浮窗**：利用 Rust 对 `NSWindow` 的修改，实现具备苹果原生 Vibrancy 模糊、跨 Space 吸附、鼠标穿透的流量挂件。
2.  **提权与自启**：利用 `SMAppService` 注册轻量级自启；编写 macOS 提权逻辑，引导用户授权 TUN 网卡接管。
3.  **本地 PAC**：用 Rust 的 `axum` 跑一个极简本地服务，取代 Express。

### 阶段 3：Sub-Store macOS 桥接与打包公证 (0.5 人月)
1.  **订阅方案选型**：
    *   若追求快速交付，侧载 arm64 版 Node 运行 Sub-Store 后台。
    *   若追求极致体积，用 Rust 重写订阅解析（或前端 Web 侧由 iframe 代理处理逻辑）。
2.  **公证与发布**：配置 `tauri-action` 自动化打包，完成 macOS 开发者证书签名与 Apple Gatekeeper 公证。

---

## 六、 总结与建议

*   **工作量估算**：
    *   如果只针对 macOS 平台，跨平台兼容的测试与代码分支维护成本降为零。
    *   核心迁移与 macOS 原生体验打磨仅需 **2.5 - 3 人月** 即可完成（前提是不重写 Sub-Store 后端，而是采用 Node.js Mac 版作为 Sidecar 运行）。
*   **行动建议**：
    *   **强烈建议迁移**。相比于跨平台客户端，Tauri 与 macOS 的结合度最高。重写后能极大改善 Clash Party 在 Mac 上的“发热量大”、“包体庞大”、“悬浮窗非原生”等顽疾，用户体验将有质的提升。
