# IPC 与功能接入矩阵

`src/renderer/src/platform/` 为已迁移领域接口，`src-tauri/src/lib.rs` 为实际命令注册入口。

| 使用位置 | 前端领域函数 | Rust 命令 | 参数 / 事件 | 当前状态 |
| --- | --- | --- | --- | --- |
| BootstrapGate | getAppInfo | get_app_info | 无参数；version/platform | 已接通 |
| MainBootstrap | getLegacyMigrationState / discoverLegacyData | get_legacy_migration_state / discover_legacy_data | 无参数 | 已接通 |
| 迁移决策 | runLegacyMigration / skipLegacyMigration | run_legacy_migration / skip_legacy_migration | `{ source }` / 无参数；migration://state-changed | 已接通；原生迁移待验收 |
| 配置 Providers | get/patchAppConfig、get/patchControledMihomoConfig | get/patch_app_config、get/patch_controled_mihomo_config | `{ patch }`；config://app-changed、config://mihomo-changed | 已接通；普通 patch 只持久化，不能代替运行时事务 |
| 配置页 | add/get/update/removeProfileItem、setProfileStr、changeCurrentProfile | 对应 snake_case 命令 | `{ item }`、`{ id }`、`{ id, content }`；config://profiles-changed | 本地配置及 HTTP(S) YAML 订阅已接通 |
| 远程订阅 | refreshProfileItem | refresh_profile_item | `{ id }`；config://profiles-changed | 手动刷新与定时刷新共用 |
| 核心页 | getCoreState / startCore / stopCore / restartCore | get_core_state / start_core / stop_core / restart_core | 无参数；mihomo://state-changed | 已接通 |
| 模式切换 | setOutboundMode | set_outbound_mode | `{ mode }`；config://mihomo-changed | 已接通；提交与回滚测试通过 |
| 节点、规则、连接 | platform/mihomo | controller.rs 中注册的 mihomo_* | 命名参数；mihomo://traffic、memory、connections、logs | 已接通；真实内核冒烟待完成 |
| 系统代理 | saveSystemProxySettings / triggerSysProxy | save_system_proxy_settings / trigger_system_proxy | `{ settings }` / `{ enable }`；system-proxy://state-changed、error | 已接通；原生接管恢复待验收 |
| TUN | getTunState / authorizeTunSession / setTunEnabled / applyTunSettings / recoverTunOnWebviewReady | 对应 snake_case 命令 | `{ enable }` / `{ settings }`；tun://state-changed、state-error | 已接通；管理员授权与原生验收待完成 |
| 主窗、设置、悬浮窗 | platform/desktop | desktop.rs 中注册的命令 | `{ theme }`、`{ alwaysOnTop }` 等明确参数 | 已接通；原生窗口验收待完成 |
| DNS、嗅探、内核选项 | applyRuntimeSettings / setSectionControl | apply_runtime_settings / set_section_control | `{ patch }`、`{ section, enabled }` | 校验候选配置，运行中热重载，持久化失败回滚 |
| 资源管理 | listProviders / updateResource | list_providers / update_resource | `{ kind, name? }` | 读取资源统计，按名称刷新 HTTP 提供者或更新 Geo 数据 |
| 覆写与规则 | getOverrideConfig / setOverrideConfig / downloadOverride | get_override_config / set_override_config / download_override | `{ config }`、`{ url }` | 本地编辑、远程预览、按订阅关联、修订号冲突检测 |
| 桌面集成 | loginItem / setWindowShortcut / setWidgetPassthrough | login_item / set_window_shortcut / set_widget_mouse_passthrough | `{ enabled? }`、`{ shortcut }`、`{ ignore }` | 读取登录项实际状态，支持主窗口快捷键和鼠标穿透 |
| 运行配置查看器 | getRuntimeConfig / getRuntimeConfigStr | get_runtime_config / get_runtime_config_str | 无参数，移除控制器 secret | 已接通，按需加载 |

## 当前未开放

- 网络拓扑、历史流量页面、Sub-Store、备份和自动更新。
- 原生进程名称和图标查询、隧道文件编辑、外部打开配置文件。
- 自定义主题文件、内核升级、主窗口以外的全局快捷键。

历史流量记录逻辑仍保留，历史流量页面尚未开放；存储改进属于阶段 F。

`platform/features.ts` 限制当前侧栏，路由只加载已接通页面。旧页面源码保留供后续逐项迁移。`utils/ipc.ts` 的剩余动态方法只会明确拒绝调用，不能据此认定功能已迁移。
