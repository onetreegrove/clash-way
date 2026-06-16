# Clash Party (Mihomo Party) macOS Tauri 迁移技术规格说明书 (Spec)

## 1. 项目概述

本规格说明书定义了将 Clash Party 客户端从 Electron 框架迁移至 Tauri (v2) 框架的技术细节。重构的目标是**仅支持 macOS 平台 (Apple Silicon & Intel 架构)**，剥离跨平台开销和重度 Node.js 依赖（如 Sub-Store 和 Express），实现一个极致轻量、低能耗、且深度融合 macOS 原生体验的代理客户端。

---

## 2. 架构设计

重构后的应用采用 **Tauri 双进程架构**：
1. **Frontend (渲染进程)**: 基于 React 19 + TailwindCSS + HeroUI。负责 UI 展现、配置文件编辑和交互逻辑。由于只适配 WebKit (Safari 核心)，可以使用 macOS 原生的透明/毛玻璃等 CSS 特性。
2. **Backend (Rust 主进程)**: 负责系统代理控制、Sidecar 守护进程管理 (Mihomo Core)、本地 PAC 服务以及高效的本地订阅解析与过滤。

### 核心架构图

```mermaid
graph TD
    subgraph Frontend (React in WebKit)
        UI[React App] --> Routes[页路由]
        Routes --> SubConfig[订阅过滤器配置 UI]
        Routes --> Configs[配置文件/节点面板]
    end

    subgraph Tauri IPC Bridge
        IPC[Tauri Commands / Events]
    end

    subgraph Backend (Rust Host Process)
        CoreMgr[Mihomo 内核管理器]
        SubMgr[订阅管理与解析引擎]
        SysProxy[macOS sysproxy 模块]
        PacServer[Axum 本地 HTTP 服务]
        CocoaWin[macOS NSWindow 控制]
    end

    subgraph macOS System
        OSProxy[系统网络代理设置 scutil]
        OSLaunch[SMAppService 自启]
        OSTUN[TUN 网络虚拟网卡]
    end

    subgraph External
        MihomoCore[Mihomo Core Sidecar]
    end

    UI -- IPC Invoke --> IPC
    IPC -- Commands --> Backend
    CoreMgr -- Spawns/Monitors --> MihomoCore
    SubMgr -- Writes YAML --> CoreMgr
    SysProxy -- scutil --> OSProxy
    PacServer -- Host PAC --> OSProxy
    CocoaWin -- Cocoa API --> OSWindow[原生毛玻璃/置顶悬浮窗]
```

---

## 3. 功能模块详细规格

### 3.1 订阅管理与本地解析器 (取代 Sub-Store)
为彻底剥离 Node.js 环境，客户端将不再内置运行整个 Sub-Store。取而代之的是一个由 **Rust (后端) + React (前端)** 组成的**本地订阅解析与过滤器**：
*   **前端 UI**：
    *   提供可视化节点过滤器界面，支持导入原始订阅 URL。
    *   支持配置：关键字过滤（保留/排除）、正则表达式重命名、排序规则（延迟/名称）、去重策略。
    *   支持输出为 Mihomo 兼容的 YAML `proxy-providers` 格式。
*   **后端 Rust 解析器**：
    *   使用 `reqwest` 下载原始订阅数据（支持 Base64、Clash YAML、JSON 格式）。
    *   执行多订阅合并，并在 Rust 侧高效执行前端配置的过滤与重命名规则（采用 Rust 正则表达式库 `regex`）。
    *   解析加密配置文件（采用 Rust `age` crate）。
    *   生成最终的 `config.yaml` 配置文件，并写入 macOS Application Support 目录。

### 3.2 macOS 原生窗口与悬浮挂件 (Cocoa 集成)
*   **主窗口**：
    *   支持系统原生 Vibrancy（毛玻璃）特效。
    *   支持标准的无边框窗口拖拽。
*   **流量悬浮挂件 (Widget)**：
    *   使用独立的无边框半透明子窗口。
    *   利用 Rust `cocoa` / `objc` 库，直接修改 `NSWindow` 属性：
        *   设置窗口层级：`level = NSFloatingWindowLevel` (确保置顶)。
        *   跨虚拟桌面展示：`collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces`。
        *   支持鼠标穿透：`ignoresMouseEvents = true`（可通过系统托盘或快捷键切换穿透状态）。
        *   排除在 Exposé（调度中心）之外。

### 3.3 系统底层交互
*   **系统代理控制**：
    *   集成 Rust 社区的 `sysproxy` 库，直接修改 macOS 系统的 `scutil` 网络代理设置。
*   **开机自启**：
    *   采用 macOS 13+ 推荐的 `SMAppService` API 进行进程自启注册，提供比传统 LaunchAgent 更优的用户授权体验。
*   **TUN 模式提权**：
    *   检测到启用 TUN 模式时，如无权限，通过 Rust 调起 `osascript` 唤起 macOS 系统级授权弹窗，将 mihomo 核心以 root 权限运行，或者配置本地 Privileged Helper Tool。

### 3.4 本地 PAC HTTP 服务
*   **目的**：向系统网络栈提供 PAC 脚本 URL。
*   **实现**：
    *   使用 Rust 的 `axum` 在 `127.0.0.1` 绑定一个随机空闲端口（Ephemeral Port）。
    *   提供端点 `GET /pac`，动态返回客户端配置生成的 PAC 脚本内容。

---

## 4. 技术栈选型

*   **框架**: Tauri v2.0 (Rust + HTML5 WebView)
*   **前端**: React 19, TailwindCSS 4, HeroUI (原 NextUI)
*   **Rust 后端关键 Crates**:
    *   `tauri` (v2.0) - 核心桌面框架
    *   `tauri-plugin-shell` - 内核 Sidecar 管理
    *   `tauri-plugin-autostart` - 自启插件
    *   `sysproxy` - 原生 macOS 代理控制
    *   `axum` + `tokio` - 本地 PAC Web 服务
    *   `reqwest` - 订阅下载 HTTP 客户端
    *   `regex` - 节点正则重命名与筛选
    *   `yaml-rust` / `serde_yaml` - 配置文件解析与合并
    *   `age` - 订阅非对称加解密
    *   `cocoa` & `objc` - macOS Cocoa 原生窗口控制

---

## 5. 项目构建与发布

*   **编译目标**: Universal Binary (`dmg` 包含 x86_64 和 arm64 架构)。
*   **签名与公证**:
    1. 使用 macOS Developer ID 应用证书对二进制（包括 `mihomo` Sidecar 内核）进行代码签名。
    2. 使用 Apple 公证服务 (`xcrun notarytool`) 对导出的 `.app` / `.dmg` 进行公证，确保通过 macOS Gatekeeper 检查。
