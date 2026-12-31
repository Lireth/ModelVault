# ModelVault Tauri 2 架构说明

> 本文档描述 Electron 迁移完成后的正式架构：桌面壳、IPC 契约、Rust 业务核心、渲染层兼容层与构建/发布链路。Electron 运行时与主进程代码已移除，应用不再依赖 Electron。

## 1. 分层总览

```
┌──────────────────────────────────────────────────────────────┐
│ 渲染层（Vue 3，src/renderer）                                  │
│  ├─ store / components / composables                         │
│  └─ api/ Tauri 兼容层：window.api、invoke/event、fs、窗口控件   │
├──────────────────────────────────────────────────────────────┤
│ Tauri 2 桥接（@tauri-apps/api → Tauri command / event）        │
├──────────────────────────────────────────────────────────────┤
│ 桌面壳（Rust，src-tauri）                                      │
│  ├─ lib.rs 启动编排、命令注册、单实例、退出落盘                  │
│  ├─ commands/ 应用/存储/设置/扫描/元数据/封面/文件/备份/更新…     │
│  ├─ ipc/wrapper.rs 来源校验、schema 校验、取消令牌、错误收敛      │
│  ├─ media/ mvimg / civimg 自定义协议 + 媒体运行时                │
│  ├─ platform/ 对话框、剪贴板、Shell、进程、安全边界、系统信息      │
│  ├─ window/ 无边框窗口、状态持久化、导航与外链拦截                │
│  ├─ tasks.rs 目录监控、自动备份、哈希预热、渲染层看门狗            │
│  ├─ logger.rs 按天分片日志                                      │
│  └─ smoke.rs 发布产物启动冒烟（MODELVAULT_SMOKE=1）              │
├──────────────────────────────────────────────────────────────┤
│ IPC 契约与校验（crates/modelvault-ipc）                         │
│  channels / contract / events / schema / errors + 契约导出      │
├──────────────────────────────────────────────────────────────┤
│ 业务核心（crates/modelvault-core）                              │
│  scan / store(meta) / settings / files / transfer / backup /   │
│  media(mvimg/civimg/cache/thumbs) / net / update / overview /  │
│  paths / archive / fs 服务                                     │
└──────────────────────────────────────────────────────────────┘
```

## 2. 进程与运行时

| 组件     | 技术                      | 说明                                                                                                           |
| -------- | ------------------------- | -------------------------------------------------------------------------------------------------------------- |
| 桌面壳   | Tauri 2.13（Rust）        | 单可执行文件，内嵌 `dist-tauri/renderer` 资源；系统 WebView2 渲染                                              |
| 渲染层   | Vue 3.5 + Vite 8          | 构建产物位于 `dist-tauri/renderer/`，`base: './'` 适配内嵌协议                                                 |
| 业务核心 | Rust（`modelvault-core`） | 扫描/元数据/封面/备份/文件操作/网络/媒体协议/更新校验等                                                        |
| 契约层   | Rust（`modelvault-ipc`）  | 58 个旧通道 + 11 个 `fs:*` 命令 + 14 个事件 + payload schema + 错误码，导出 `ipc-contract.json` 供前端生成映射 |
| 测试     | vitest + cargo test       | 渲染层 65 文件 / 876 用例；Rust 238 用例（含真实磁盘验收）                                                     |

## 3. 启动流程

1. `logger::install_panic_hook()` 安装 panic 日志钩子；
2. 解析 `--wait-for-pid=<pid>`（应用内更新拉起新实例时等待旧实例退出，最长 15s）；
3. 初始化 Tauri `Builder`：注册 `mvimg`/`civimg` 自定义协议、单实例插件（聚焦已有窗口）、官方 dialog/clipboard 插件（仅 Rust 侧调用）、全局状态与命令处理器；
4. `setup`：创建主窗口（恢复上次窗口状态与主题底色，隐藏至就绪后显示）、同步媒体运行时设置、启动更新检查/自动备份/看门狗调度；
5. 事件循环：`RunEvent::ExitRequested` 拦截用户关窗，执行退出落盘（停止监控/清空队列/元数据 flush/窗口状态保存，上限 5s）后退出；
6. 冒烟模式（`MODELVAULT_SMOKE=1`）：页面加载完成后注入检查脚本，结果回传后写出 `MODELVAULT_SMOKE_RESULT` 并退出。

## 4. IPC 与命令约定

- **唯一入口**：渲染层经 `window.api`（`src/renderer/src/api/index.js`）→ `invokeChannel` → `src/shared/generated/ipc-contract.js` 映射的 command 名；
- **来源限制**：`ipc/wrapper.rs` 仅接受 `main` 窗口调用，拒绝其它 WebView；
- **参数校验**：`modelvault-ipc::schema` 对 58 个旧通道与 `fs:*` 命令执行 payload 白名单/类型/长度校验；
- **返回形状**：成功返回业务对象；业务失败 `{ error, code }`；取消 `{ canceled, code }`（`ApiResult` 使用 untagged 序列化，兼容旧调用方 `res.error` 判定）；
- **取消令牌**：顶层 `opId` 由 wrapper 剥离并登记（≤128 字符），驱动可取消操作；
- **错误码**：与 `src/shared/error-codes.js` 对齐（`E_VALIDATION` / `E_OFFLINE` / `E_BUSY` / `E_CONFLICT` / `E_IO` / `E_SECURITY` 等）。

新增/调整通道流程：修改 `crates/modelvault-ipc` → 重新导出契约：

```bash
cargo run -p modelvault-ipc --bin export-contract > src/shared/generated/ipc-contract.json
```

## 5. 数据目录与配置

| 路径                                     | 内容                                                                                                                               |
| ---------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| `%APPDATA%\modelvault\settings.json`     | 引导层设置（`modelsFolder` / `modelsFolders` / `proxyMode` / `proxyUrl` / `toolDir`）                                              |
| `%APPDATA%\modelvault\window-state.json` | 窗口位置/尺寸/最大化（与旧版字段一致）                                                                                             |
| `%APPDATA%\modelvault\logs\`             | 按天日志 `modelvault-YYYY-MM-DD.log`（5MB 分片、保留 14 天）                                                                       |
| `%APPDATA%\modelvault\update\`           | 更新包下载缓存（`ModelVault-{version}.exe` / `.download.part`）                                                                    |
| `<模型库>\.modelvault\`                  | 库设置 `settings.json`、元数据 `store.json`、增量日志 `journal/`、索引 `index.json`、`covers/`、`thumbs/`、`civcache/`、`backups/` |

**关键约束**：应用数据目录固定为 `%APPDATA%\modelvault`，不使用 Tauri identifier（`com.modelvault.app`）目录；测试/冒烟可通过 `MODELVAULT_USER_DATA` 或隔离 `APPDATA` 覆盖。详见 [data-compatibility.md](data-compatibility.md)。

## 6. 安全边界

- **权限最小化**：`src-tauri/capabilities/main.json` 仅授予 `main` 窗口事件监听（`core:event:allow-listen/unlisten`）与标题栏控制（最小化/最大化/关闭/拖动）；不授予 fs/http/shell/dialog/clipboard 插件权限，相关能力全部经 Rust 命令按需执行；
- **窗口**：`decorations(false)`、`devtools(is_dev)`、`browser_accelerator_keys(false)`、权限请求一律 Deny、导航仅允许 `tauri://localhost` / `http://tauri.localhost`（开发为 `http://localhost:5173`）、新窗口请求拒绝且仅白名单外链交系统浏览器；
- **图片协议**：`mvimg` 仅允许当前库根与关联存储内图片（realpath 校验防 junction 逃逸、魔数校验、条件请求缓存）；`civimg` 仅代理 Civitai 官方 CDN 域名（https 强制）；
- **CSP**：生产环境 `default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data: mvimg: civimg: http://mvimg.localhost http://civimg.localhost; ...`（`scripts/csp.mjs` 在构建期移除 dev 的内联样式许可）；
- **破坏性操作**：删除移入回收站；路径归属按 realpath 判定；更新包强制 SHA256 + 可选 Authenticode 指纹校验；开发类快捷键/命令在生产构建拒绝。

## 7. 构建与发布链路

```
npm run dist
  └─ scripts/build-release.mjs
       ├─ 校验版本三处一致（package.json / tauri.conf.json / Cargo.toml）
       ├─ node @tauri-apps/cli tauri build --bundles nsis
       │    ├─ beforeBuildCommand: vite build → dist-tauri/renderer
       │    ├─ cargo build --release (profile: lto=true, codegen-units=1, opt-level="s", strip=true, panic=abort)
       │    └─ NSIS → target/release/bundle/nsis/ModelVault_{version}_x64-setup.exe
       ├─ 复制便携版 target/release/ModelVault.exe → dist/{version}/ModelVault-{version}.exe
       └─ 生成两份 SHA256 校验和（便携版命名与旧版一致，供应用内更新查找）
```

- 图标与元数据：`src-tauri/icons/icon.ico`（16–256 多尺寸）、`productName=ModelVault`、`publisher=ModelVault Team`；`version` 须与 `package.json`、`src-tauri/Cargo.toml` 三处一致（由 `scripts/build-release.mjs` 与 release 工作流校验）；
- 应用内更新：Rust `commands/update.rs` 检查 GitHub Releases `/releases/latest`，下载 `ModelVault-{latest}.exe` 与 `.sha256`，校验哈希与可选签名指纹后带 `--wait-for-pid` 拉起新版本；
- 无外部运行时资源文件：前端资源内嵌于可执行文件，图标编译进 Windows 资源，无 sidecar。

## 8. 测试与质量门禁

| 层级          | 命令                                                                                            | 范围                                                                         |
| ------------- | ----------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------- |
| 静态检查      | `npm run lint` / `format:check` / `typecheck`                                                   | ESLint、Prettier、checkJs（shared + renderer）                               |
| Rust 静态检查 | `cargo fmt --all -- --check` / `cargo clippy --workspace --all-targets --locked -- -D warnings` | rustfmt 格式与 clippy 全目标静态检查（告警即失败）                           |
| 依赖审计      | `npm audit --omit=dev --audit-level=high` / `cargo audit`                                       | 运行时 npm 依赖与 `Cargo.lock`（RustSec advisory），CI 与 release 同口径     |
| 渲染层单测    | `npm test` / `npm run test:coverage`                                                            | 65 文件 / 876 用例，覆盖率门禁 79/71/77/81                                   |
| Rust 测试     | `cargo test --workspace`                                                                        | 238 用例（core / ipc / desktop / acceptance）                                |
| 启动冒烟      | `node scripts/tauri-smoke.mjs [--legacy] [--relocated]`                                         | 真实可执行文件：首次启动 / 旧版数据兼容 / 异目录运行（检查项由脚本动态输出） |

CI 与发布工作流见 `.github/workflows/ci.yml` 与 `release.yml`。
