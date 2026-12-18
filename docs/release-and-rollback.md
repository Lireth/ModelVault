# 发布与回滚说明

## 1. 发布产物

`npm run dist`（即 `node scripts/build-release.mjs`）在 Windows x64 上生成：

| 文件（位于 `dist/{version}/`）              | 说明                                                                              |
| ------------------------------------------- | --------------------------------------------------------------------------------- |
| `ModelVault-{version}.exe`                  | 便携版单文件 EXE（自包含，任意目录运行，不写 EXE 所在目录）                       |
| `ModelVault-{version}.exe.sha256`           | 标准格式 `"<sha256>  <filename>"`，供 `sha256sum -c` 与 `certutil -hashfile` 对照 |
| `ModelVault_{version}_x64-setup.exe`        | NSIS 安装包（当前用户安装、开始菜单快捷方式、卸载程序、WebView2 缺失自动引导）    |
| `ModelVault_{version}_x64-setup.exe.sha256` | 安装包校验和                                                                      |

构建前脚本自动校验三处版本号一致：`package.json`、`src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml`。应用元数据固定为 `productName=ModelVault`、`publisher=ModelVault Team`、`version={version}`、图标 `src-tauri/icons/icon.ico`。

## 2. 发布流程

1. 更新版本号（三处一致）并提交：
   - `package.json` → `version`
   - `src-tauri/tauri.conf.json` → `version`
   - `src-tauri/Cargo.toml` → `[package].version`
2. 打标签并推送：`git tag v0.9.0 && git push origin v0.9.0`。
3. `release.yml` 自动执行：
   - Node 24 + Rust stable 环境准备；
   - 质量门禁：`npm run lint` → `format:check` → `typecheck` → 运行时依赖审计 → `test:coverage` → `cargo test --workspace`；
   - 可选代码签名准备：读取 `secrets.CSC_LINK`（base64 PFX）与 `CSC_KEY_PASSWORD`，导入 `Cert:\CurrentUser\My` 并生成 `tauri-sign.conf.json`（`certificateThumbprint` + `digestAlgorithm=sha256` + `timestampUrl`）；
   - `node scripts/build-release.mjs [-- --config tauri-sign.conf.json]`（构建期注入 `MODELVAULT_SIGNER_THUMBPRINT`）；
   - 产物验证：体积下限、SHA256 校验、Authenticode 签名状态与指纹一致性；
   - 真实可执行文件冒烟：首次启动、旧版数据兼容、异目录运行；
   - 生成 SPDX SBOM（`sbom.spdx.json`）；
   - 上传 Workflow Artifact，并创建 GitHub Release 附加便携版/安装包及各自 `.sha256`。
4. 手动演练：Actions 页面 `workflow_dispatch` 输入版本号（缺省取 `package.json` version），走完整构建与冒烟但不创建 Release。

## 3. 本地验证清单

```bash
# 静态与单测
npm run lint && npm run format:check && npm run typecheck
npm run test:coverage
cargo test --workspace

# 正式构建
npm run dist

# 产物冒烟（使用 dist/{version}/ModelVault-{version}.exe）
node scripts/tauri-smoke.mjs
node scripts/tauri-smoke.mjs --legacy
node scripts/tauri-smoke.mjs --relocated
```

安装包验证（会写入当前用户安装目录/注册表，测试后卸载干净）：

```powershell
Start-Process dist\0.9.0\ModelVault_0.9.0_x64-setup.exe -ArgumentList '/S' -Wait
# 运行 %LOCALAPPDATA%\ModelVault\ModelVault.exe 验证后
Start-Process "$env:LOCALAPPDATA\ModelVault\uninstall.exe" -ArgumentList '/S' -Wait
```

## 4. 更新机制（应用内）

- 检查：`app:checkUpdate` 请求 GitHub Releases `/releases/latest`（限流/非规范标签时回查最近 10 条 Release，只接受 `v` 前缀纯数字三段版本）；
- 匹配资产：`ModelVault-{latest}.exe` 与 `ModelVault-{latest}.exe.sha256`（URL 白名单：api.github.com / github.com / *.githubusercontent.com）；
- 下载：`%APPDATA%\modelvault\update\ModelVault-{latest}.exe`，支持断点续传、进度事件 `app:updateProgress`、空闲超时 60s、体积上限 600MB；
- 校验：SHA256 必须与 `.sha256` 文件一致；若配置了发布者指纹（构建期 `MODELVAULT_SIGNER_THUMBPRINT` 优先，其次运行期同名环境变量），还要求 Authenticode `Valid` 且证书指纹一致，失败即删除并拒绝；
- 安装：校验更新包位于 `%APPDATA%\modelvault\update\` 且文件名合法后，以 `--wait-for-pid=<当前 pid>` 拉起新版本，旧实例延迟退出并完成落盘；新实例启动先等待旧实例退出（最长 15s）再取得单实例锁；
- 启动自动检查：延迟 15s，仅当设置 `autoCheckUpdate=true` 且非开发/冒烟模式，发现更新推送 `app:updateAvailable`。

## 5. 代码签名配置

仓库 Secrets：

| Secret                         | 说明                                                               |
| ------------------------------ | ------------------------------------------------------------------ |
| `CSC_LINK`                     | Base64 编码的 PFX 证书文件                                         |
| `CSC_KEY_PASSWORD`             | PFX 密码                                                           |
| `MODELVAULT_SIGNER_THUMBPRINT` | 证书 SHA1 指纹（可选；配置后更新包强制验签且 CI 校验产物指纹一致） |

未配置证书时：构建继续并在日志/摘要告警，产物未签名；应用内更新退化为仅 SHA256 校验（若设置了 `MODELVAULT_SIGNER_THUMBPRINT` 则仍强制验签，因此未签名构建建议同时不设置指纹）。

本地签名构建示例：

```powershell
# 导入 PFX 到 Cert:\CurrentUser\My 并取得缩略图 thumbprint 后：
$cfg = @{ bundle = @{ windows = @{ certificateThumbprint = $thumb; digestAlgorithm = 'sha256'; timestampUrl = 'http://timestamp.digicert.com' } } } | ConvertTo-Json -Depth 6
$cfg | Set-Content tauri-sign.conf.json -Encoding utf8
$env:MODELVAULT_SIGNER_THUMBPRINT = $thumb
node scripts/build-release.mjs -- --config tauri-sign.conf.json
```

## 6. 回滚说明

### 6.1 应用版本回滚

- **便携版**：下载并替换为旧版 `ModelVault-{old}.exe` 即可；用户数据格式向后兼容，无需迁移。
- **安装版**：先运行 `%LOCALAPPDATA%\ModelVault\uninstall.exe` 卸载当前版本（不删除用户数据），再安装旧版 `ModelVault_{old}_x64-setup.exe`（`allowDowngrades = false` 会阻止静默降级覆盖，因此必须显式卸载）。
- 应用内更新不会自动降级；如需回滚请在 GitHub Releases 手动下载旧版资产。

### 6.2 发布与流程回滚

- **撤回 Release**：将对应 GitHub Release 标记为 draft 或删除，并通知用户；已下载用户不受影响。
- **Yank 标签**：`git tag -d v0.9.0 && git push origin :refs/tags/v0.9.0`，避免 `releases/latest` 指向问题版本。
- **应用内更新可用性**：`releases/latest` 非规范标签时更新模块会回查列表取最新合规版本；将问题版本 Release 删除/标为 draft 后，客户端即不再提示升级。
- **代码回滚**：`git revert` 对应发布提交或切回上一稳定标签重新构建；构建产物校验和随版本目录独立存放，不会覆盖旧版本。

### 6.3 数据恢复

- 元数据损坏：应用自动将 `store.json` 备份为 `store.json.bak-<timestamp>`（保留 3 份）后重置；也可使用「设置 → 备份」导入历史备份或 `.modelvault\backups\` 自动备份；
- 卸载/升级不会删除 `%APPDATA%\modelvault` 与库内 `.modelvault`；如需彻底重置，请手动删除上述目录（先备份）。
