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

使用 `pnpm tauri build --no-sign` 构建本机测试包。发布工作流在检查通过后生成双架构未签名 DMG；Developer ID 签名、公证与完整功能验收尚需单独完成。

在 GitHub Actions 的 Release 工作流中选择分支并留空 tag，可对本次提交运行检查，分别生成 arm64 与 x86_64 的 DMG。工作流只上传验证通过的构建产物，保留 14 天。推送版本标签或手动填写现有标签才会创建 Release 草稿。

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
