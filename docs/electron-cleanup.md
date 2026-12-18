# Electron 依赖清理清单

> 清理前置条件：Tauri 2 功能验收已通过（Rust 238 用例、渲染层 876 用例、便携版/安装版真实启动冒烟、旧版数据兼容、安装/升级/卸载与数据保留、异目录运行），确认所有业务能力已由 `src-tauri` + `crates/modelvault-core` 承载后再执行清理。

## 1. 已删除的 Electron 专属代码

| 路径                                    | 内容                                                                                                        | 说明                                                                              |
| --------------------------------------- | ----------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------- |
| `src/main/**`（121 个文件）             | Electron 主进程入口、IPC handler、协议、窗口/菜单、日志、全部 services（扫描/元数据/备份/网络/更新/监控等） | 业务逻辑已迁移至 `crates/modelvault-core` 与 `src-tauri/src`                      |
| `src/preload/**`（12 个文件）           | contextBridge 预加载与九域 API 切片、缩略图预加载                                                           | 由 `src/renderer/src/api/index.js`（Tauri 兼容层）替代                            |
| `src/shared/ipc-schema/**`（12 个文件） | Electron preload/main 的通道 schema 注册表                                                                  | 已由 Rust `crates/modelvault-ipc/src/schema.rs` 契约取代                          |
| `electron.vite.config.mjs`              | electron-vite 构建配置                                                                                      | 由 `vite.config.mjs` + `src-tauri/tauri.conf.json` 取代                           |
| `electron-builder.yml`                  | electron-builder Windows portable 打包配置                                                                  | 由 `src-tauri/tauri.conf.json` + `scripts/build-release.mjs` 取代                 |
| `scripts/smoke.mjs`                     | Electron 启动冒烟（依赖 `electron` 模块与 `src/main/smoke.js`）                                             | 由 `scripts/tauri-smoke.mjs` + `src-tauri/src/smoke.rs` 取代                      |
| `build/icon.ico`、`build/.gitkeep`      | electron-builder 图标目录                                                                                   | 图标统一至 `src-tauri/icons/icon.ico`；`scripts/generate-icon.mjs` 输出路径已同步 |
| `out/**`（26 个构建产物）               | Electron 编译产物                                                                                           | 新产物位于 `dist-tauri/renderer` 与 `dist/{version}/`                             |
| `tests/setup.js`                        | Electron API 全局 mock 与 `fakeUserData`                                                                    | 渲染层测试不再需要 Electron 桩                                                    |

## 2. 已删除的 Electron 专属测试（56 个）

`tests/` 中仅覆盖已移除主进程/preload 实现或依赖 Electron mock 的测试文件：

```
autoBackup backupExport backupService backupZip batchedSender civCache civitai
coversService decorate diagnosticsExport diskProfile fatal-error hash-pool
hash-warmup ipcSchema jsonSerializer libraryHealth libraryIndex libraryOverview
libraryTransfer listDelta listPayload localImage maintenanceLock metaRelink
metaRelinkStore modelsBackupIpc modelsCivitaiIpc modelsCovers modelsFiles
modelsMeta modelsMisc modelsScan modelsScanRelink modelsStore netFetch
networkProxy preload quickFingerprint remoteImage safetensors scanner sharedContract
store-meta-journal store store thumb-renderer thumbWindowGuard thumbs toolDir
updateDownload updateInstall updateVerify updater utils watcher watcherHotWalk
```

补充：`tests/helpers/modelsIpc.js`（Electron IPC 测试桩）。

保留测试 65 个 / 876 用例（渲染层 store、组件交互、共享契约、Tauri IPC 适配层与系统能力）；原主进程业务测试覆盖由 Rust 工作区测试承接：

- `modelvault-core` 单元测试 146 + 验收测试 5（真实磁盘链路）；
- `modelvault-ipc` 契约/schema/错误码 13；
- `modelvault-desktop` 桌面壳 55；
- 其它 crate 测试 19；合计 **238** 个。

## 3. 已移除的依赖与配置

| 位置                                                        | 移除内容                                                                                                    |
| ----------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- |
| `package.json` `dependencies`                               | `fflate`（仅旧主进程备份/诊断使用；ZIP 读写已由 Rust `modelvault-core::archive` 实现）                      |
| `package.json` `devDependencies`                            | `electron`、`electron-builder`、`electron-vite`                                                             |
| `package.json` 顶层                                         | `main` 入口字段、`allowScripts`（electron 二进制下载脚本）                                                  |
| `package.json` `scripts`                                    | `electron-vite` 相关脚本与 electron-builder 脚本（`smoke:packaged`、`preview`、`dist:dir`）                 |
| `package-lock.json`                                         | `npm install` 重新生成，移除 281 个传递依赖包                                                               |
| `node_modules`                                              | `npm install` 后已无 `electron` / `electron-builder` / `electron-vite` 包                                   |
| `.npmrc` / `ci.yml` / `release.yml`                         | Electron 镜像环境变量与缓存注释（`ELECTRON_MIRROR`、`ELECTRON_BUILDER_BINARIES_MIRROR`、electron 缓存步骤） |
| `eslint.config.mjs` / `tsconfig.json` / `vitest.config.mjs` | 主进程/preload 专用规则、类型检查范围、覆盖率排除项                                                         |
| `.gitignore` / `.prettierignore`                            | `out/` 忽略项与 electron-builder 说明                                                                       |

## 4. 保留的兼容代码（业务仍在使用，禁止删除）

| 位置                                                                                                                                    | 保留原因                                                                                                       |
| --------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- |
| `src/renderer/src/api/**`（`window.api` 兼容层、`invoke`/`events`/`fs`/`window-controls`/`window-shortcuts`/`drag-drop`/`system`）      | 渲染层组件与 store 全部通过 `window.api` 调用 Rust 命令；文件头部“旧通道/兼容层”仅为历史命名                   |
| `src/shared/generated/ipc-contract.{js,json}`                                                                                           | 由 Rust `modelvault-ipc` 生成，`channels.js` 运行时据此映射 58 个旧通道与事件；保存以维持旧通道名契约          |
| `src/shared/{defaults,app-enums,error-codes,error-text,image-url,model-categories,model-extensions,scan-dirs,shortcuts,tag-suggest}.js` | 渲染层与测试仍在使用的纯常量/助手                                                                              |
| `src-tauri/capabilities/main.json`                                                                                                      | 主窗口最小权限集合（事件监听 + 标题栏窗口控制）                                                                |
| `src-tauri/src/commands/pending.rs`                                                                                                     | Tauri 迁移期保留的占位命令模块（未在 `lib.rs` 注册，不影响运行时）；保留以维持通道迁移记录，后续版本可评估移除 |
| 各模块注释中的“旧版/Electron 对齐”说明                                                                                                  | 记录行为契约来源（错误码文案、白名单、数据格式兼容），非运行时依赖                                             |

## 5. 验证结果

- `npm ls electron electron-builder electron-vite fflate` → `(empty)`；
- 仓库内 `grep -ri electron` 仅剩行为对齐注释与文档历史说明，无代码/依赖引用；
- `npm run lint` / `format:check` / `typecheck` / `test:coverage`、`cargo test --workspace`、`npm run dist`、三项真实启动冒烟全部通过（见 [test-report.md](test-report.md)）。
