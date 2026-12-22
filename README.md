# Clash Way

Clash Party / Mihomo Party 的 macOS Tauri 2 迁移项目。使用 React 19、TypeScript、HeroUI、Rust 和 Mihomo sidecar，支持 macOS 13+ 的 Apple Silicon 与 Intel。

## 开发环境

- macOS 13+、Xcode Command Line Tools。
- Node.js 22.12+、pnpm 10.27.0。
- Rust stable（当前依赖要求至少 1.88），安装 rustfmt 和 clippy。

```sh
pnpm install --frozen-lockfile
rustup component add rustfmt clippy
bash scripts/download-mihomo.sh
bash scripts/prepare-substore.sh src-tauri/substore-runtime
pnpm tauri dev
```

下载脚本按本机架构获取 Mihomo 1.18.9，并在安装前验证固定 SHA-256。提权运行路径使用相同 hash，不应自行替换内核后跳过校验。

`pnpm dev` 只启动 Vite；真实命令、系统代理和 TUN 需要 Tauri 宿主。不要将浏览器中的 mock 测试结果视为原生网络功能验收。

## 检查与构建

```sh
pnpm check
cd src-tauri
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

前端检查涵盖格式、ESLint、类型、测试和两个入口的构建。格式化范围不包含历史 Electron 源码、用户文档和 Rust 生成目录。

在 GitHub Actions 的 Release 工作流中选择分支并留空 tag，可对本次提交运行检查，分别生成 arm64 与 x86_64 的 DMG。工作流只上传通过验证的 DMG，保留 14 天。每个原生 runner 挂载镜像、校验架构和内核摘要、运行覆写和 Sub-Store 冒烟测试，并使用临时密钥验证更新归档签名和篡改拒绝。测试包没有 Developer ID 签名，也不会信任临时密钥。

## 网络、流量和 Sub-Store

网络拓扑使用 Mihomo 实时连接。点击查询公网 IP 或测延迟会向所选服务发起请求。流量历史按来源、域名、进程和出口在 WebView 的 IndexedDB 中记录，约每 5 秒合并写入。待写队列最多 1 万项，数据库最多保留最近 30 天内的 15 万条聚合记录。压力过大时会丢弃较早记录。可在设置中关闭采集并在流量页清空历史。

Sub-Store 使用随包附带的 Node.js 22 和固定版本的前后端，仅绑定回环地址。首次需手动启动，保存订阅或集合后点击刷新并选择导入。已导入的订阅可在订阅页刷新，刷新时服务会按需启动。关闭设置中的 Sub-Store 开关可停用服务。只运行可信的订阅脚本，脚本可以访问 Sub-Store 数据和网络。

## 备份与恢复

设置页支持本地 .age 文件、HTTPS WebDAV 文件地址和 GitHub Gist。三种方式都使用 age 密码加密。Gist 留空 ID 会新建不公开的 Gist，备份后请保存返回的 ID。密码和本次输入的远端凭据不持久化。归档上限 32 MiB，Gist 限 700 KiB。覆盖远端文件前请确认目标。

仅包含应用设置、受控内核配置、订阅文件及覆写。流量历史、运行态、独立 Sub-Store 工作目录和系统授权不在备份内。恢复前关闭系统代理并停止内核。应用会验证归档和候选配置，保留写入前的回滚记录，成功后退出。重新打开后请复核系统代理、TUN 和脚本信任设置。

## 发布和更新

正式构建只从版本号匹配的 v* 标签执行。可推送标签，或在 Release 工作流中选中该标签并填写同名 tag。两种方式均只创建 GitHub Release 草稿，需人工发布为最新正式版本后才可更新。正式构建缺少凭据时会失败。

- GitHub Actions Variables 需要 `APPLE_SIGNING_IDENTITY`、`APPLE_TEAM_ID` 和 `CLASH_WAY_UPDATER_PUBKEY`（Tauri 公钥文件内容）。
- Secrets 需要 `APPLE_CERTIFICATE`（Base64 编码的 Developer ID Application P12）、`APPLE_CERTIFICATE_PASSWORD`、`APPLE_ID`、`APPLE_PASSWORD`（应用专用密码）、`TAURI_SIGNING_PRIVATE_KEY` 和 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`。
- 流程先验证上游 Mihomo 摘要，再签名并固定签名后的内核摘要。应用与 DMG 分别公证并装订票据。两种架构都通过校验后生成 latest.json、更新归档、签名及 SHA256SUMS。
- 内置正式公钥的客户端定期检查最新版本，用户确认后下载、验签并安装，完成后退出。没有公钥时只允许手动查询 GitHub Release。

## 使用覆写和桌面功能

在「覆写」中新建本地内容，或输入 HTTP(S) 地址下载后检查并保存。全局项目按列表顺序执行，其他项目在订阅编辑页关联。同一 ID 只执行一次。YAML 支持 `+rules` 前插、`rules+` 追加和 `dns!` 整体替换。规则页可按订阅前插、追加和精确删除规则，刷新订阅会保留这些改动。旧版 Smart 覆写在规则之后执行。最后应用受控内核配置。关闭 DNS 或嗅探接管可使用订阅中的相应配置。

JavaScript 需要同步的 `function main(profile) { return profile }`。请先检查脚本再授权，脚本可读取订阅内容并影响流量路由。重新下载或编辑后需要再次授权。每次执行使用独立的 QuickJS 子进程，仅提供 ECMAScript 内建能力和空日志函数。未给脚本提供 Node、Tauri、文件或网络 API。脚本源文件上限 1 MiB，进程输入和输出各限 16 MiB，QuickJS 堆上限 96 MiB，解释器运行限时 1 秒，父进程在 3 秒后终止超时任务。当前不支持依赖 Node 模块、异步返回或加密内容的覆写。

在「设置」中管理登录自启、主窗口快捷键、悬浮窗显示和鼠标穿透。穿透关闭时可点击图标打开主窗口，拖动流量区域移动悬浮窗。关闭主窗口只隐藏窗口，退出请使用托盘或设置页的退出操作。

## 当前架构与进度

- `src/renderer/src/`：React 页面、组件、状态与领域桥接。
- `src-tauri/src/`：配置、订阅、内核、Controller、系统代理、TUN 和迁移。
- `clash-party/`：Electron 行为参考。
- [优化方案](docs/optimization_plan_2026-09-08.md)：阶段范围和验收要求。
- [执行记录](docs/implementation_progress.md)：已验证结果与剩余工作。

旧架构分析和 `todo_write.md` 属于历史记录，其完成标记不能代表当前迁移功能已验收。
