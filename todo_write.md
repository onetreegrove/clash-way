# Clash Party macOS Tauri 重写进度跟踪 (Todo)

- [x] **Task 1: 初始化 Tauri 项目与前端迁移** (创建 tauri 配置文件、初始化并迁移 React 前端代码，设置 macOS 专属依赖库)
- [x] **Task 2: Rust 侧订阅下载与过滤解析器实现** (实现 `filter_nodes` 和 `fetch_subscription` 逻辑，取代 Sub-Store 并支持本地解析)
- [x] **Task 3: macOS 原生 NSWindow 流量悬浮窗实现** (使用 Cocoa/ObjC API 完成鼠标穿透、跨 Space 置顶显示等原生悬浮流量挂件逻辑)
- [x] **Task 4: Axum PAC Web 服务与系统代理控制** (通过 `sysproxy` crate 切换 macOS 代理，并启动 Axum 托管 PAC 脚本)
- [x] **Task 5: Mihomo Core Sidecar 进程生命周期与提权管理** (侧载拉起 `mihomo` 二进制并进行 macOS AppleScript 提权以获取 TUN 模式权限)
- [x] **Task 6: 自动化构建、公证签名与打包** (配置 `tauri.conf.json` 下的 macOS 代码签名，设置公证流程，实现 Universal Binary 打包)
