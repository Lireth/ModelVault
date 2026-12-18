# 用户数据兼容说明

> 约束：本次 Tauri 2 迁移**未改变**用户原有数据目录与文件格式。新版本可直接读取旧版（Electron）产生的数据，升级/重装/卸载均不删除用户数据；便携版与安装版共用同一份用户数据。

## 1. 数据目录（与旧版完全一致）

| 数据                 | 路径                                                     | 格式/说明                                                                                                                        |
| -------------------- | -------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| 引导设置             | `%APPDATA%\modelvault\settings.json`                     | JSON，仅引导字段：`modelsFolder`、`modelsFolders`、`proxyMode`、`proxyUrl`、`toolDir`                                            |
| 窗口状态             | `%APPDATA%\modelvault\window-state.json`                 | JSON：`{ x, y, width, height, maximized }`（字段与校验规则一致）                                                                 |
| 日志                 | `%APPDATA%\modelvault\logs\modelvault-YYYY-MM-DD.log`    | 按本地日期分文件，5MB 分片（`.1.log`…），最多 5 个/天，保留 14 天                                                                |
| 更新缓存             | `%APPDATA%\modelvault\update\ModelVault-{version}.exe`   | 下载中的断点文件为 `.download.part`                                                                                              |
| 库设置               | `<模型库>\.modelvault\settings.json`                     | 随库设置：主题/视图/扫描规则/排除目录/自动备份/哈希预热/快捷键覆盖等                                                             |
| 模型元数据           | `<模型库>\.modelvault\store.json`                        | `{ version: 1, models: { "相对/POSIX/路径": { alias, tags, rating, favorite, nsfw, cover, covers, params, note, hash, ... } } }` |
| 元数据增量日志       | `<模型库>\.modelvault\journal\delta-<seq>.json`          | 崩溃恢复回放                                                                                                                     |
| 本地扫描索引         | `<模型库>\.modelvault\index.json`（及 `index-journal/`） | 列表秒开缓存 `version: 1`，根不一致/损坏自动回退重扫                                                                             |
| 封面/缩略图/远程缓存 | `<模型库>\.modelvault\covers/`、`thumbs/`、`civcache/`   | 相对路径引用，随库移动                                                                                                           |
| 自动备份             | `<模型库>\.modelvault\backups/`                          | 定时与修复前快照                                                                                                                 |

兼容的旧版布局：

- 旧版全局 `%APPDATA%\modelvault\settings.json` 中混存的**库字段**（`theme` / `cardSize` / `viewMode` / `autoBackup` 等）会在首次加载时自动迁移到当前激活库的 `<库>\.modelvault\settings.json`，全局文件随后精简为 5 个引导字段；
- 旧版全局 `store.json`（若存在且含 `settings.modelsFolder`）会在缺少 `settings.json` 时作为引导设置来源；
- 用户目录覆盖：`MODELVAULT_USER_DATA`（开发/测试）与 `MODELVAULT_SMOKE=1` + `MODELVAULT_SMOKE_USER_DATA`（冒烟隔离）优先级高于默认 `%APPDATA%\modelvault`；正常使用不受影响。

**不会使用 Tauri 默认目录**：`%APPDATA%\com.modelvault.app` 不承载任何应用配置（冒烟测试显式断言该目录不存在），`identifier: com.modelvault.app` 仅用于安装包/WebView2 运行时标识。

## 2. 首次启动行为

1. 解析 `%APPDATA%\modelvault`（必要时创建目录与 `logs\`），写入启动日志；
2. 读取 `settings.json` / 迁移旧版混合格式（见上）；模型库根不存在时进入离线态，不重建目录；
3. 读取 `window-state.json`；文件缺失/损坏/几何非法/显示器不可见时回退默认居中 1200×800；
4. 旧全局 `store.json` 仅迁移读取，不覆盖库内元数据；
5. 未选择模型库时库字段仅在内存生效（与旧版一致），首次选库后落盘到库内 `.modelvault\settings.json`。

## 3. 旧版（Electron）升级到 Tauri

| 场景                                     | 行为                                                                                                       |
| ---------------------------------------- | ---------------------------------------------------------------------------------------------------------- |
| 旧版便携版 → 新版便携版                  | 覆盖/替换 EXE 即可；首次启动读取同一 `%APPDATA%\modelvault` 与库内 `.modelvault`，自动完成混合设置分层迁移 |
| 旧版便携版 → 新版安装版 / 反之           | 同上；便携版与安装版共用同一用户数据，可随时切换                                                           |
| 旧版安装版 → 新版安装版                  | NSIS 同 `identifier` 升级安装，替换程序文件；用户数据不在安装目录，保持不变                                |
| 旧版数据中 `store.json.bak-*` / 损坏文件 | 沿用滚动备份策略（保留最近 3 份）后重置，不删除损坏现场                                                    |

版本兼容策略：`allowDowngrades = false`（NSIS 静默/更新模式下拒绝降级覆盖，交互模式需先卸载）；`v` 前缀语义化版本用于应用内更新比较。

## 4. 安装 / 升级 / 卸载与数据保留验证

已通过真实安装包验证（详见 [test-report.md](test-report.md)）：

- **安装**：`/S` 静默安装成功，安装至 `%LOCALAPPDATA%\ModelVault\ModelVault.exe`，开始菜单快捷方式与卸载注册表项（`DisplayName=ModelVault`、`DisplayVersion=0.9.0`）正确；EXE 元数据 `ProductName=ModelVault / FileVersion=0.9.0 / CompanyName=ModelVault Team`；
- **升级（同版本覆盖安装）**：重复静默安装成功，注册表项仍为 1 条，用户数据文件哈希前后一致；
- **卸载**：`uninstall.exe /S` 后安装目录与卸载注册表项均已清除；预置用户数据（`settings.json`、用户标记文件）与磁盘上真实存在的旧版 `%APPDATA%\modelvault` 文件哈希前后一致（未删除）；
- **旧数据兼容冒烟**：预置旧版混合 `settings.json`、`window-state.json`、库内 `store.json`、`index.json`、封面图片与模型文件，启动后 `models:loadStore` 正常加载索引与标注（`alias=Legacy Hero`、`favorite=true`、`tags=[legacy]`），`models:getDetail` 返回完整标注，`mvimg://` 协议成功加载封面，库设置完成分层迁移且引导层被精简，`store.json` 保持完整。

## 5. 备份与恢复兼容

- 备份 ZIP 格式（`modelvault-backup`）与旧版一致，旧备份可直接导入；
- 恢复前自动快照；恢复设置仅写入库层（自动剔除引导字段）；
- 索引损坏/版本不匹配/根不一致自动忽略并触发重扫，不影响用户标注（元数据独立持久化）。

## 6. 注意事项

- **不要手动更改 `identifier` 或产品名称**：`identifier: com.modelvault.app` 与 `user_data_dir()` 中的 `modelvault` 目录名共同保证升级与数据延续；
- 卸载程序默认保留用户数据；如需彻底清理，请手动删除 `%APPDATA%\modelvault` 与各模型库内 `.modelvault`（操作前建议先导出备份）；
- 回滚到旧版 Electron 客户端时，新版写入的库设置/元数据格式保持向后兼容（未新增破坏性字段）；若旧版无法识别新增字段会按未知字段忽略。
