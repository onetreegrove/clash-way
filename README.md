# Clash Way

Clash Party / Mihomo Party 的 Tauri 2 迁移项目。使用 React 19、TypeScript、HeroUI、Rust 和 Mihomo sidecar。macOS 13+ 支持 Apple Silicon 与 Intel。Windows 基础版面向 Windows 10/11 x64，原生验收状态以 Windows x64 工作流为准。

## Windows x64 基础版与 TUN 预览

使用普通用户权限运行。可管理订阅、节点、规则、连接、日志、流量、系统代理和 PAC。左键点击托盘图标可恢复主窗口，右键菜单可切换系统代理、TUN 或退出。关闭主窗口只会隐藏窗口。

Windows 暂不提供 Sub-Store 或旧版数据迁移。系统代理和 PAC 仅修改当前用户的 WinINet 局域网代理设置，不改写 WinHTTP 或独立拨号连接。

开启系统代理时，任务管理器中会出现一个额外的 Clash Way 进程。它以当前用户权限等待主程序退出，主程序崩溃时会尝试恢复仍属于本次会话的代理设置。正常退出由主程序负责恢复。如果整个进程树被强制结束或机器断电，重开应用会先处理遗留记录，再按已保存的开关状态启动代理。要恢复原有设置，请关闭应用内的系统代理或正常退出。

如果拿到的是 Windows x64 测试 ZIP，请先确认系统已安装 WebView2 Runtime，再完整解压并运行 `Clash Way.exe`。保留同目录的 `mihomo.exe` 和 `WebView2Loader.dll`。配置保存在 `%APPDATA%\com.clash-way.app`。首次启动默认使用混合端口 `7890`。若端口由其他程序占用，请释放端口或修改混合端口后重启内核。应用会在内核启动和启用系统代理时检查端口归属。

### Windows TUN 预览

1. 正常启动应用。在“虚拟网卡”页点击“安装服务”，核对程序来源后确认 Windows 管理员授权。服务按需启动，仅授予发起安装的 Windows 账户日常控制权限。已安装服务的情况下，主程序无需以管理员身份运行。
2. 确认用户内核、混合端口和 Mihomo DNS 已开启。首次使用建议先关闭其他 VPN 和系统代理，避免路由冲突。切换时会重启内核，远程连接可能中断。
3. 开启 Windows TUN。等待网卡和路由就绪。第一次可能需要安装驱动。服务负责虚拟网卡，通过本机 SOCKS5 把流量交给用户内核处理。服务端只接受限定的网卡参数，不加载订阅或覆写。任务管理器出现两个 Mihomo 进程属正常现象。
4. 从侧栏、虚拟网卡页或托盘菜单开关 TUN。退出会释放网卡，下次启动按上次成功保存的状态恢复。手动关闭 TUN 或停止内核可取消恢复。开关和参数保存在当前用户的 `windows-tun.json`，独立于订阅和备份。
5. 服务模式下，切换网络后应用会检测 IPv4 默认出口。连续两次检测到相同的新网卡或网关后，自动重新绑定。重启内核期间连接会短暂中断。更改混合端口前请先关闭 TUN。
6. 在“高级设置”中选择 Mixed、System 或 gVisor，调整 MTU（1280–9000）、严格路由、DNS 劫持和排除路由。排除项每行一个 IPv4 或 IPv6 CIDR，最多 32 条，不能包含默认路由或用于路由检查的 `203.0.113.254`。开启期间保存会重新应用设置，失败时尝试恢复之前的配置。
7. 使用新版安装包覆盖升级时，会同步已安装的服务。首次安装应用不会自行开启服务。升级遇到 Windows 授权提示时请确认来源，取消后可在虚拟网卡页重试。卸载应用时会移除属于当前账户的服务。也可先关闭 TUN，单独卸载服务。

服务安装在 `%ProgramFiles%\Clash Way TUN`，注册名为 `ClashWayTun`。服务关闭时不保留运行中的网卡进程。服务模式下用户内核的 `tun.enable` 保持关闭，界面根据实际网卡和路由显示接管状态。没有安装服务时仍可使用系统代理和 PAC，也保留手动以管理员身份启动应用的直接 TUN 模式。两种模式均默认关闭严格路由。

### Windows 应用内更新

- 在「设置」中手动检查更新，或打开自动检查。应用启动后会检查一次，之后每 6 小时检查一次。新版提示只针对高于当前版本的 Windows x64 稳定包。没有 Windows 更新清单的旧版发布不会触发提示。
- 点击新版提示，确认「下载、安装并重启」。下载时可取消。下载中断、版本变更、文件名与签名不匹配或验签失败时保持应用运行。验签通过后才开始恢复代理、停止 TUN 和内核。退出清理失败或超时会取消安装。升级已安装的 TUN 服务时可能出现 UAC 提示。
- 未内置发布公钥的测试包只能前往 GitHub Releases 手动下载。使用 PowerShell 执行 `Get-FileHash -Algorithm SHA256 .\安装包文件名.exe`，与同一发布页的 `SHA256SUMS-windows` 对照。旧版应用和无公钥测试包首次升级到内置正式公钥的版本，需要手动覆盖安装。请先备份个人配置。
- Windows 正式更新使用独立的 Tauri 签名密钥。GitHub Actions 变量为 `CLASH_WAY_WINDOWS_UPDATER_PUBKEY`，Secrets 为 `WINDOWS_TAURI_SIGNING_PRIVATE_KEY` 和 `WINDOWS_TAURI_SIGNING_PRIVATE_KEY_PASSWORD`。本地构建 Windows 时将对应公钥内容传入 `CLASH_WAY_UPDATER_PUBKEY`。私钥和密码需要分别备份，切勿提交到仓库。
- 匹配版本标签的 Release 工作流将 Windows 安装包、独立签名、`latest-windows.json` 与 `SHA256SUMS-windows` 附加到同一份草稿。发布前确认 Windows 附件上传成功，macOS 仍使用 `latest.json`。Tauri 更新签名和 Windows Authenticode 代码签名相互独立，目前未配置 Authenticode。

### Windows 开发与构建

安装 Visual Studio 2022 Build Tools 的 C++ 桌面开发组件和 Windows SDK、WebView2 Runtime、Rust stable MSVC x64、Node.js 22.12+ 与 pnpm 10.27.0。使用 PowerShell 在项目根目录运行以下命令。

```powershell
pnpm install --frozen-lockfile
./scripts/download-mihomo-windows.ps1
./scripts/build-windows-service.ps1
pnpm tauri dev
```

服务由系统自带的 .NET Framework 4.x C# 编译器构建，修改服务代码后需重新运行构建脚本。开发模式管理服务时，将 `bin/ClashWayTun.exe` 复制到应用可执行文件旁。下载脚本校验官方 Mihomo 1.19.35 amd64-compatible 压缩包和可执行文件的 SHA-256。Tauri 将该文件复制为主程序旁的 `mihomo.exe`，应用在启动前再次校验。退出开发程序后可运行检查并构建当前用户安装包。

```powershell
pnpm check
cargo test --locked --manifest-path src-tauri/Cargo.toml
pnpm tauri build --bundles nsis
```

安装包位于 `src-tauri/target/release/bundle/nsis/`。推送分支、提交 PR 或手动运行 [Windows x64 工作流](.github/workflows/windows.yml) 会执行 Windows 原生测试，验证手动代理、PAC 切换、回滚及重启恢复。TUN 测试仅接管文档地址 `203.0.113.254/32`，验证开关、再次开启和退出清理。接着静默安装并检查本地 Controller、HTTP 和 SOCKS5 转发、TUN 关闭状态及子进程退出。通过后上传未签名的 `clash-way-windows-x64` 测试包，保留 14 天。真实代理写入测试仅在临时 GitHub 托管环境运行。

### Windows 手动验收

1. 建议使用干净的测试账户。记录原有的手动代理、绕过列表、PAC 和自动检测设置。
2. 导入本地配置和远程订阅，切换、刷新并删除非当前配置。用损坏的订阅复测刷新，确认上次有效配置仍能转发请求。
3. 用两个可区分出口的节点测试单节点和分组延迟、选择节点、固定和取消固定。分别在规则、全局、直连模式下发起新请求，核对实际出口。Mihomo 返回 HTTP 204 时，界面应更新选中状态且不报错。
4. 保持一个持续下载，核对连接、日志和流量。关闭最后一条连接后，确认活动计数归零，已关闭列表出现该连接。
5. 修改当前订阅的规则，验证 YAML 和已信任的 JavaScript 覆写，测试无效覆写回滚。重启内核后核对分流和 DNS、嗅探配置。确认未安装服务的普通用户看到安装提示，订阅中的 TUN 配置无法改变开关。
6. 将加密备份保存到含中文的路径。在测试账户中更改配置，确认错误密码不会修改数据，再使用正确密码恢复。重启后检查当前订阅、规则和实际出口，恢复的 JavaScript 覆写应等待重新授权。
7. 依次启用手动代理和 PAC，确认实际请求经过所选节点。关闭代理后核对原有设置。代理开启期间从系统设置切换到其他代理，确认退出应用不会覆盖新的代理地址。
8. 从含空格的路径启动应用，测试登录自启开关、窗口隐藏、托盘恢复、悬浮窗拖动与穿透、快捷键和正常退出，检查 Mihomo 无残留。强制结束测试进程后，重新启动应用并关闭代理，核对最初的系统设置。
9. 记录路由和 DNS 基线。安装服务后以普通权限开启 TUN，检查网卡、路由、DNS 和实际出站。确认退出时释放网卡，重新启动后恢复开关。手动关闭后再次启动应保持关闭。

## macOS 开发环境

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

下载脚本按本机架构获取 Mihomo 1.19.35，并在安装前验证固定 SHA-256。提权运行路径使用相同 hash，不应自行替换内核后跳过校验。

`pnpm dev` 只启动 Vite；真实命令、系统代理和 TUN 需要 Tauri 宿主。不要将浏览器中的 mock 测试结果视为原生网络功能验收。

## macOS 检查与构建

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

## macOS 发布和更新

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
