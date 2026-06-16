# Clash Party (Mihomo Party) 技术架构与功能模块分析文档

本项目是一个基于 Electron + React 的跨平台代理客户端（Mihomo/Clash Meta GUI）。以下是对其核心技术架构、功能模块以及核心流程的详细分析。

---

## 一、 技术栈与整体架构

Clash Party 采用典型的 **Electron 渲染进程 + 主进程** 双进程架构，并通过 `electron-vite` 进行构建。

*   **开发语言与工具**: TypeScript, Electron (v41+), Vite
*   **渲染进程 (Renderer)**: 
    *   **框架**: React (v19), React Router DOM (v7)
    *   **UI 组件库**: HeroUI (原 NextUI), React Icons, Framer Motion
    *   **样式**: TailwindCSS, Vanilla CSS (自定义主题)
    *   **特殊组件**: Monaco Editor (通过 Monaco Yaml 支持 YAML 语法高亮与校验)
*   **主进程 (Main)**:
    *   **核心管理器**: 负责调起、管理侧载 (Sidecar) 的 `mihomo` (Clash Meta) 或 `mihomo-smart` 二进制内核。
    *   **底层集成**: 通过 `sysproxy-rs` (原生 Rust 绑定) 管理系统代理，通过 Node.js Worker 线程运行 `Sub-Store` 服务。
    *   **安全加固**: 使用 `age-encryption` 提供订阅与配置密文存储。

---

## 二、 核心功能模块划分

```mermaid
graph TD
    subgraph 渲染进程 (Renderer)
        UI[React App] --> Routes[路由控制/子页面]
        Routes --> P_Proxies[节点选择]
        Routes --> P_Profiles[订阅管理]
        Routes --> P_Rules[规则查看]
        Routes --> P_Conns[连接监控]
        Routes --> P_Logs[日志面板]
        Routes --> P_SubStore[Sub-Store仪表盘]
        UI --> Sider[可拖拽侧边栏 @dnd-kit]
    end

    subgraph 桥接层 (Preload)
        IPC_Bridge[contextBridge.exposeInMainWorld]
    end

    subgraph 主进程 (Main Process)
        CoreMgr[Core Manager 内核管理]
        ConfigMgr[Config/Profile Manager 配置订阅管理]
        SysProxyMgr[SysProxy / SSID / AutoRun 系统交互]
        ResolveMgr[Tray / Backup / Server / Shortcut 辅助组件]
    end

    subgraph 外部核心与服务
        MihomoCore[Mihomo/Mihomo-Smart 内核]
        SubStore[Sub-Store Node Worker]
        WebDAV[WebDAV 备份云服务]
    end

    UI -- IPC Invokes --> IPC_Bridge
    IPC_Bridge -- IPC Handlers --> 主进程
    CoreMgr -- Spawns/Monitors --> MihomoCore
    ConfigMgr -- Age-Encrypt / YAML Parse --> WebDAV
    ResolveMgr -- Express Server --> SubStore
    MihomoCore -- UNIX Socket / Named Pipe --> 主进程
```

### 1. 内核生命周期与进程管理 (`src/main/core`)
*   **内核加载与监控 (`manager.ts`)**: 
    *   检测运行环境（如 Windows 平台强制要求 PowerShell >= 5.1，TUN 模式下请求管理员权限/提权）。
    *   通过 `child_process.spawn` 启动侧载的代理二进制文件（包括标准版 `mihomo` 和支持 AI 策略优化的 `mihomo-smart`）。
    *   监听内核的 `stdout` 和 `stderr`。捕获特定错误（如 Unix Socket/Named Pipe 冲突、TUN 权限不足），并触发状态反馈。
*   **内核 API 通信 (`mihomoApi.ts`)**:
    *   主进程与 `mihomo` 核心之间通过本地 **UNIX Domain Socket** (macOS/Linux) 或 **Named Pipe** (Windows) 建立 HTTP/WebSocket 连接。
    *   包含 4 个核心流数据监控器：Traffic（流量）、Memory（内存占用）、Logs（系统日志）和 Connections（活动连接）。将接收到的数据流通过 IPC 实时分发给渲染层。

### 2. 配置与订阅体系 (`src/main/config`)
*   **配置管理 (`app.ts` / `controledMihomo.ts`)**:
    *   管理 App 本身的基础配置（如语言、开机自启、主题颜色、WiFi SSID 切换）以及代理控制参数（如混合端口、DNS 接管、TUN 模式）。
*   **配置生成厂 (`factory.ts` / `override.ts` / `smartOverride.ts`)**:
    *   负责合并用户配置、节点配置以及 Overrides 覆写文件。
    *   **Smart Overrides**: 支持 AI 自动选择最优节点规则，对原有配置中的组策略重构为 Smart 类型代理组。
    *   针对 TUN 模式，自动将节点的服务器 IP 地址段写入路由表的排除列表（`route-exclude-address`），从物理层面避免路由环路。
*   **订阅获取与解密 (`profile.ts` / `profileUpdater.ts`)**:
    *   支持远程订阅的自动轮询更新，引入了基于 `age-encryption` 规范的配置文件非对称加解密逻辑。

### 3. 系统级调用与整合 (`src/main/sys`)
*   **系统代理 (`sysproxy.ts`)**:
    *   调用 C++ / Rust 编写的原生模块 `sysproxy-rs` 设置系统的 HTTP/HTTPS/SOCKS 代理。
    *   支持自动 PAC（Proxy Auto-Config）代理分流。
*   **WiFi 网络感知 (`ssid.ts`)**:
    *   检测当前连接 of WiFi 名称（SSID），允许用户配置“特定 WiFi 下自动关闭接管”（如在公司或高带宽网络自动直连）。
*   **开机自启 (`autoRun.ts`)**:
    *   在 Windows 平台注册系统计划任务（Task Scheduler）或注册表自启；在 macOS/Linux 注册 LaunchAgent。

### 4. 辅助服务模块 (`src/main/resolve`)
*   **内置 Express 服务器与后台 Worker (`server.ts`)**:
    *   运行本地 PAC 脚本托管服务。
    *   通过 Node.js `worker_threads` 在独立后台线程中拉起 `Sub-Store`（订阅管理工具）的后端及前端代理，实现开箱即用的本地订阅处理。
*   **云备份系统 (`backup.ts` / `gistApi.ts`)**:
    *   支持一键将本地配置文件、订阅、自定义主题和自定义覆写脚本，打包压缩为加密 Zip，通过 WebDAV 协议或 GitHub Gist 备份至云端。
*   **系统托盘 (`tray.ts`)**:
    *   管理状态栏/系统托盘菜单。支持在托盘中直接展示主代理组的节点状态并快捷切线，同时根据当前网速动态更新托盘图标。
*   **桌面悬浮窗 (`floatingWindow.ts`)**:
    *   一个精简的、半透明的无边框流量悬浮窗（Widget），直观展示上传/下载网速。

---

## 三、 主进程核心初始化生命周期

程序启动时的生命周期设计如下（`src/main/index.ts`）：

```
[程序启动]
   │
   ├─► 检查 Windows PowerShell 版本是否 < 5.1 (如果是则弹窗报警并直接退出)
   │
   ├─► 检查单实例锁 (Got Single Instance Lock?) ──► [否] ──► 退出 app
   │                                                 │
   │                                                [是]
   │                                                 ▼
   ├─► fixUserDataPermissions() (修复用户数据存储目录权限)
   │
   ├─► 初始化本地 i18n 多语言环境
   │
   ├─► 检查 UAC 管理员提权状态 ──► TUN 模式前置验证 (Windows)
   │
   ├─► [Electron 准备就绪 (app.whenReady)]
   │     ├─► 创建渲染进程主窗口 (createWindow)
   │     ├─► 注册 IPC 交互监听器 (registerIpcMainHandlers)
   │     ├─► 启动本地后台服务 (PAC Server, Sub-Store Background Worker)
   │     ├─► 启动代理内核 (startCore) ──► 启动流量网速监控进程 (startMonitor)
   │     └─► 加载托盘图标、全局快捷键与悬浮窗
   │
   └─► 系统休眠/挂起与退出事件处理
```

---

## 四、 进程间通信 (IPC) 架构

为了保证安全性，渲染进程处于沙箱环境。`src/preload/index.ts` 采用了白名单机制定义 IPC 通信管道：

*   **Mihomo 内核控制**: `restartCore`, `mihomoHotReloadConfig`, `mihomoUpgrade`, `mihomoSmartFlushCache`, `mihomoRulesDisable`
*   **配置交互**: `getAppConfig`/`patchAppConfig`, `getProfileConfig`/`setProfileConfig`, `getOverrideConfig`/`setOverrideConfig`
*   **文件系统读写**: `readTextFile`, `readImageFileDataURL`, `openFile`, `getFileStr`
*   **系统底层提权**: `checkTunPermissions`, `grantTunPermissions`, `checkAdminPrivileges`, `setupFirewall`, `openUWPTool`
*   **本地服务**: `startSubStoreBackendServer`, `stopSubStoreBackendServer`, `webdavBackup`, `webdavRestore`

渲染进程直接导入 `@renderer/utils/ipc` 暴露的包装函数，实现与主进程的无缝 Promise 化异步通信。
