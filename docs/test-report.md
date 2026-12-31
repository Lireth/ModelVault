# ModelVault Tauri 2 正式发布测试报告

> 历史存档：本报告记录 `v0.9.0` 发布时的实测结果（版本号、产物哈希、用例数与检查项均为当时快照）；后续版本的门禁口径与用例规模以 README 与 CI 工作流为准。

- 版本：`0.9.0`
- 测试日期：2026-12-18
- 测试环境：Windows 10.0.26300 x64；WebView2 159.0.4402.70；Node.js 24.22.0；Rust 1.100.1（x86_64-pc-windows-msvc）；Tauri 2.13.1 / tauri-build 2.8.1；NSIS 3.13

## 1. 结论

**通过。** 项目已完成 Tauri 2 迁移并移除 Electron 运行时依赖；正式构建产出便携版 EXE 与 NSIS 安装包，真实可执行文件通过首次启动、旧版用户数据兼容、异目录运行、安装/覆盖升级/卸载与数据保留验证；渲染层与 Rust 测试、静态检查全部通过。

## 2. 构建产物

| 产物         | 路径                                               | 大小                       | SHA256                                                             |
| ------------ | -------------------------------------------------- | -------------------------- | ------------------------------------------------------------------ |
| 便携版 EXE   | `dist/0.9.0/ModelVault-0.9.0.exe`                  | 7.28 MiB（7,628,800 字节） | `1e2238ba6a6922558d178fe6d75739ba602eb53304463850619edc63da9e3b46` |
| 便携版校验和 | `dist/0.9.0/ModelVault-0.9.0.exe.sha256`           | —                          | 与上一致（`sha256sum -c` OK）                                      |
| NSIS 安装包  | `dist/0.9.0/ModelVault_0.9.0_x64-setup.exe`        | 2.86 MiB（3,004,057 字节） | `f70a8fcb7900dda1ed2fbf7d770e7b8224d5fe9637b02adc3b5bd0ac5085f12f` |
| 安装包校验和 | `dist/0.9.0/ModelVault_0.9.0_x64-setup.exe.sha256` | —                          | 与上一致（`sha256sum -c` OK）                                      |

元数据确认（`VersionInfo`）：`ProductName=ModelVault`、`FileDescription=ModelVault`、`FileVersion=0.9.0`、`CompanyName=ModelVault Team`；应用名称/版本/图标（`src-tauri/icons/icon.ico`，7 个尺寸 16–256）与 `package.json` / `tauri.conf.json` / `Cargo.toml` 三处一致。

签名状态：本机未配置代码签名证书，产物为 `NotSigned`（CI 已配置 `CSC_LINK` / `CSC_KEY_PASSWORD` / `MODELVAULT_SIGNER_THUMBPRINT` 签名与验签流程，未配置证书时按设计告警并退化为仅 SHA256 校验）。

优化项：Release profile 启用 `lto=true`、`codegen-units=1`、`opt-level="s"`、`strip=true`、`panic="abort"`；前端资源内嵌，无 sidecar；NSIS 使用 LZMA 压缩；启动冒烟实测从进程拉起到检查完成并退出约 1.24s（含 WebView2 初始化与 IPC 检查）。

## 3. 静态检查与单元测试

| 检查              | 命令                                                    | 结果                                                                                                                                  |
| ----------------- | ------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| ESLint            | `npm run lint`                                          | 通过（0 error）                                                                                                                       |
| Prettier          | `npm run format:check`                                  | 通过（All matched files use Prettier code style）                                                                                     |
| 类型检查          | `npm run typecheck`                                     | 通过（tsc checkJs 0 error）                                                                                                           |
| Rust 格式         | `cargo fmt --all -- --check`                            | 通过                                                                                                                                  |
| 渲染层/共享层单测 | `npm test`                                              | 65 文件 / 876 用例全部通过                                                                                                            |
| 覆盖率门禁        | `npm run test:coverage`                                 | Stmts 84.06% / Branch 76.58% / Funcs 81.44% / Lines 86.66%（门槛 79/71/77/81 通过）                                                   |
| Rust 工作区测试   | `cargo test --workspace`                                | 238 通过 / 0 失败：`modelvault-core` 146+5（含 acceptance 真实磁盘链路）、`modelvault-ipc` 13、`modelvault-desktop` 55、其它 crate 19 |
| 依赖清理确认      | `npm ls electron electron-builder electron-vite fflate` | `(empty)`                                                                                                                             |

## 4. 真实可执行文件启动冒烟

冒烟由 `MODELVAULT_SMOKE=1` 驱动（`src-tauri/src/smoke.rs` + `scripts/tauri-smoke.mjs`），以隔离 `APPDATA/LOCALAPPDATA` 启动真实便携版 EXE，检查渲染层兼容层、首屏挂载/文本渲染、核心 IPC、`mvimg` 图片协议、文件系统服务、数据目录与旧版迁移，结果由 Rust 写入 JSON 并以进程退出码判定。

| 场景                              | 命令                                       | 检查项 | 结果                |
| --------------------------------- | ------------------------------------------ | ------ | ------------------- |
| 首次启动                          | `node scripts/tauri-smoke.mjs`             | 25     | 全部 PASS（exit=0） |
| 旧版用户数据兼容                  | `node scripts/tauri-smoke.mjs --legacy`    | 29     | 全部 PASS（exit=0） |
| 便携版异目录运行（中文+空格路径） | `node scripts/tauri-smoke.mjs --relocated` | 25     | 全部 PASS（exit=0） |

关键断言：

- 首次启动：`window.api` 兼容层已安装、`#app` 已挂载且渲染出「模匣 ModelVault…」界面文本、`app:getInfo` 返回 `{name:"ModelVault", version:"0.9.0", tauri:"0.9.0"}`、`ping` 返回 `pong=true`、`buildMode=release/isDev=false`、`models:loadStore` 成功、`settings:update` 返回 `theme=dark`、`fs` 服务可 stat/write、窗口标题「模匣」且可见、日志文件已写入 `logs\modelvault-YYYY-MM-DD.log`、`settings.json` 创建、`%APPDATA%\modelvault` 为数据目录且 `%APPDATA%\com.modelvault.app` 未创建、EXE 所在目录无新增文件、进程退出码 0。
- 旧版数据：预置旧版混合 `settings.json`（`theme=light`、`cardSize=large`、`viewMode=list`）、`window-state.json`、库内 `store.json` + `index.json` + 封面图 + 模型文件；加载后 `models:loadStore` 返回旧索引与标注（`alias=Legacy Hero`、`favorite=true`、`tags=["legacy"]`）、`models:getDetail` 返回完整标注、`mvimg://` 封面图片实际加载成功、库设置迁移写入 `<库>\.modelvault\settings.json`（`theme=light/cardSize=large`）、引导层 `settings.json` 已精简为 5 个引导字段、`store.json` 保持完整、未产生损坏备份。
- 异目录运行：将 EXE 复制到临时目录 `便携 测试 目录\` 运行，全部检查通过，且运行前后 EXE 所在目录仅包含 EXE 本身（无任何写入）。

## 5. 安装 / 升级 / 卸载与数据保留

使用最终安装包执行（`tmp/install-test.ps1`，隔离用户数据目录，覆盖真实 `%LOCALAPPDATA%\ModelVault` 与 HKCU 卸载注册表项）：

| 步骤                              | 结果                                                                                                                                                                        |
| --------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 静默安装 `/S`                     | exit=0；`%LOCALAPPDATA%\ModelVault\ModelVault.exe` 存在；卸载注册表项 1 条（`DisplayName=ModelVault`、`DisplayVersion=0.9.0`、`InstallLocation=%LOCALAPPDATA%\ModelVault`） |
| 安装版启动（首次启动 + 旧版数据） | 首次启动 17 项检查全部 PASS；旧版数据冒烟 29 项 PASS；exit=0                                                                                                                |
| 覆盖升级（同版本重装 `/S`）       | exit=0；安装文件与注册表项保持 1 条；预置用户数据（`settings.json`、用户标记文件）SHA256 前后完全一致                                                                       |
| 卸载 `/S`                         | exit=0；安装目录已删除；卸载注册表项 0 条；用户数据 SHA256 前后完全一致                                                                                                     |
| 旧版真实数据保护                  | 卸载前后 `C:\Users\<user>\AppData\Roaming\modelvault\settings.json` 与 `window-state.json` 哈希一致（旧版 Electron 数据未被触碰）                                           |

## 6. 功能验收与残余风险

- 全量 58 个旧 IPC 通道状态均为 `implemented`（`tests/tauriIpcAdapter.test.js` 锁定）；`fs:*` 11 个命令与 14 个事件契约由 Rust 契约测试锁定。
- 核心业务流程（扫描分类/装饰/sidecar/元数据日志与损坏恢复/导入移动删除重关联/查重/多库总览/跨库传输/备份恢复/旧版设置迁移与损坏保护/路径规范化）由 `crates/modelvault-core/tests/acceptance.rs` 在真实临时目录验证。
- 应用内更新链路（资产名匹配、SHA256、Authenticode 指纹 fail-closed）由 `modelvault-core::update` 单元测试覆盖；未在本次本地验证中实际连接 GitHub 执行在线更新（需要可达网络与对应 Release 资产）。
- 代码签名未在本地实际执行（无证书）；CI 工作流已完成证书导入、Tauri 签名配置、产物签名校验与指纹一致性检查步骤，配置 Secrets 后生效。
