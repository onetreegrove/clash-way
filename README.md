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

## 当前架构与进度

- `src/renderer/src/`：React 页面、组件、状态与领域桥接。
- `src-tauri/src/`：配置、订阅、内核、Controller、系统代理、TUN 和迁移。
- `clash-party/`：Electron 行为参考。
- [优化方案](docs/optimization_plan_2026-09-08.md)：阶段范围和验收要求。
- [执行记录](docs/implementation_progress.md)：已验证结果与剩余工作。

旧架构分析和 `todo_write.md` 属于历史记录，其完成标记不能代表当前迁移功能已验收。
