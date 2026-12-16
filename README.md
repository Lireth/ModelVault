# ModelVault（模匣）

![Platform](https://img.shields.io/badge/Windows-10%2B-0078D6?logo=windows11&logoColor=white)
![Electron](https://img.shields.io/badge/Electron-45-47848F?logo=electron&logoColor=white)
![Vue](https://img.shields.io/badge/Vue-3.5-4FC08D?logo=vuedotjs&logoColor=white)
![Node](https://img.shields.io/badge/Node.js-%E2%89%A522.22-339933?logo=nodedotjs&logoColor=white)
![Tests](https://img.shields.io/badge/tests-vitest%202100%2B-6E9F18?logo=vitest&logoColor=white)
![Release](https://img.shields.io/github/v/release/Lireth/ModelVault?include_prereleases&label=release)
![License](https://img.shields.io/github/license/Lireth/ModelVault)

基于 **Electron + Vite + Vue 3** 的 Windows 平台本地 AI 绘画模型管理软件，单文件便携 EXE，开箱即用。

## 目录

- [核心功能](#核心功能)
- [界面展示](#界面展示)
- [快速开始](#快速开始)
- [技术栈](#技术栈)
- [键盘与鼠标快捷键](#键盘与鼠标快捷键)
- [常用脚本](#常用脚本)
- [打包说明](#打包说明)
- [项目结构](#项目结构)
- [开发指南](#开发指南)
- [安全要点](#安全要点)

## 核心功能

### 模型管理

- **扫描与自动分类**：递归扫描 `.safetensors` / `.ckpt` / `.pt` / `.pth` / `.bin`，按名称关键词自动分类为 Checkpoint / TextEncoders / VAE / LoRA，其余归入「其他模型」；支持二级分类标签、LoRA 标签（角色/风格/概念等）与 Checkpoint 基底模型标注；进度展示、随时取消、可排除目录；扫描结果差量增量下发，万级库完成扫描后仅同步新增/变更/移除
- **文件夹自动分类标签**：LoRA 的目录名「角色/风格/概念/服饰/背景/姿势/工具」或对应英文名（role/style 等，忽略大小写）从父目录向根逐级查找，第一个命中段即自动分配该分类标签（扫描派生字段，不写入元数据）；展示时文件夹自动标签优先于手动子分类与 Civitai 分配值
- **sidecar 元数据自动导入**：扫描时自动读取模型同名 `.txt` 与 `.civitai.info`（≤1MB）填补空缺标注——备注为空导入 txt 全文、LoRA 触发词为空导入 txt 首行或 civitai.info 的 trainedWords、NSFW 未标注且 civitai.info 明确为 NSFW 时补标记，并记录来源；全部遵循「空字段才写入」，绝不覆盖用户已有标注
- **多模型库**：保存多个模型根目录，侧栏一键切换；每个库的元数据与封面相互独立；切换时优先读取库内本地索引秒开列表，再后台校验磁盘结果；索引随局部扫描/删除增量维护，不再等待下一次全量扫描才更新；库列表条目可 ✕ 移除（仅移出列表，磁盘数据不受影响），失效库灰显并带警示点，点击仍可切入并进入离线态处理
- **跨库移动/复制**：把模型（含标注、封面、同名 sidecar）在多个已保存库之间整体迁移——保持库内相对路径镜像，元数据键与封面引用零重写直接生效；移动模式成功后清理源（同盘瞬时 rename，跨盘自动回退复制），目标已有同名文件跳过不覆盖，目标库存在未同步日志时拒绝迁移防止标注回退；执行前自动预检目标库同名冲突、源文件缺失与目标盘可用空间，存在风险项时先给出确认（预检只读，不改动任何文件）
- **目录监控**：可选开启变更自动重扫——轮询快照比对（条目增删/重命名）+ 低频内容校验（同名覆盖写入），防抖合并后变更子树走局部增量扫描就地合并，不误触发关联写入
- **文件管理**：显示名（备注名）快速编辑——仅修改库内展示名，不改动磁盘文件名，卡片与详情标题即时跟随，留空恢复显示文件名；禁用/启用（文件名追加/移除 `.disabled` 后缀——WebUI/ComfyUI 生态通行的「禁用而非删除」，绘画工具不再加载该文件；禁用/启用后标注随文件改名即时迁移，禁用中的模型需先启用再调整）、删除移入系统回收站并清理关联数据、打开所在文件夹、原生右键菜单（复制路径/推荐参数，有触发词的模型另显「复制触发词」）
- **模型导入**：从本机任意位置多选模型文件，或直接从资源管理器拖拽模型文件到窗口（默认复制入台，按住 `Shift` 松开为移动入台），复制或移动入台；同名 `.txt` / `.civitai.info` / 预览图一并搬运，重名自动追加编号，不覆盖库内文件；导入前磁盘空间预检，导入中显示全局进度并支持取消（已完成条目保留，未完成目标自动清理），导入后局部扫描即时入列
- **发送到绘画工具目录**：设置页配置 WebUI / ComfyUI 的模型目录后，详情页一键把模型与同名 sidecar（说明/预览图）复制过去——扁平落点、只复制不移动、目标同名不覆盖，库内副本与标注始终保留；该目录为机器级配置（随系统留存，不随模型库迁移）
- **重复检测**：两阶段查重（OP-C）——同体积候选先比对头尾各 1MB 快指纹，指纹互异直接跳过全量计算，仅指纹相同的候选组计算完整 SHA256；后台预热支持「仅重复候选 / 全库 / 关闭」与并发「自动 / 串行 / 2-4」档（自动按磁盘介质探测，固态并行、机械保持串行），渐进就绪无需重扫；内容完全相同的重复模型以角标提示，一键筛选重复项（按哈希分组聚拢），智能保留评分/收藏/最新最优副本、冗余副本批量移入回收站

### 浏览与标注

- **双视图浏览**：网格/列表切换，虚拟滚动支撑数千模型流畅浏览；缩略图后台缓存、多预览图悬停轮播（键盘焦点落在卡片上同样自动轮播）；列表视图支持点击表头切换排序字段与方向（与工具栏共用同一排序逻辑，无对应排序方式的列保持只读）；「智能视图」保存完整筛选快照——搜索关键词、主/子分类、基底家族、多标签 AND 组合（最多 20 个）、仅收藏/仅重复/仅疑似损坏、排序字段与方向，侧栏一键切换，当前状态命中视图时自动高亮；旧版视图的缺省字段在读取时自动迁移，无需重建视图
- **搜索与筛选**：按名称/备注/触发词搜索，支持中文拼音全拼/首字母（如 `yueguang`、`ygbh`）与英文模糊子序列匹配；按分类与收藏筛选，多种排序；搜索框支持结构化语法（与筛选叠加）：`base:pony`（基底家族）、`tag:"我的标签"`、`type:lora`、`size:>1gb`、`score:>=4`、`fav:yes`、`nsfw:no`、`broken:yes`（疑似损坏，可写字段同名别名 `suspect:yes`），多个条件 AND 组合；搜索框内置「?」语法帮助面板（列出全部操作符与示例，点击示例直接插入条件，`Esc` 收起），输入 `xx:` 时弹出前缀与有界值自动补全候选（方向键切换、`Enter` 应用、`Esc` 收起）；拼音搜索域在空闲时分片预构建，首次拼音检索不阻塞列表
- **整理筛选语法**：`cover:no`（无封面）、`note:no`（无备注）、`params:no`（无推荐参数）、`ext:safetensors`（按格式）、`path:LoRA`（按路径）、`dup:yes`（重复项），可与侧栏筛选/自由关键词 AND 组合
- **封面管理**：上传 / Ctrl+V 粘贴 / 拖拽导入多张预览图，可设默认封面，自动识别同名 sidecar 图，孤儿文件自动清理；一键移除全部示例图时同步清理对应失效缩略图
- **收藏 / 评分 / NSFW**：星标收藏、五星评分即时保存；NSFW 模型封面模糊展示强度三档可选（关闭 / 标准模糊 / 高码重度模糊，默认标准模糊），设置页可一键隐藏全部 NSFW 模型（含手动标注；搜索、分类计数、标签池与重复筛选同步收敛，不再命中隐藏模型）
- **使用轨迹**：打开详情自动记录最近打开时间与累计次数；支持「最近使用 / 使用次数」排序，`opened:>30d`、`opened:never`（可写 `opened:none`）、`uses:>=5` 等搜索语法，以及统计页「近 30 天使用 / 从未打开」概览，便于清理长期未用模型
- **基底兼容性**：详情页按基底家族（Pony/SDXL/SD1.5/Flux 等）展示库内可搭配的 Checkpoint/LoRA，支持一键在列表中筛选同基底模型；未知基底与「其他基底」明确提示，不猜测兼容性
- **文件元数据自动解析**：safetensors 头部本地毫秒级解析（仅读头部，零网络）——训练元信息（标题/作者/基底模型/网络结构/精度/训练分辨率）、张量统计（参数量、主精度、文本编码器·UNet·VAE 字节构成）与按键名推导的架构家族（SD1.5/SDXL/Flux/SD3.5）；触发词候选与推荐分辨率一键填入，绝不覆盖用户标注
- **标签管理**：设置页对全库自由标签重命名/合并/移除，整库生效并即时落盘（目标名已存在时自动合并）；标签较多时支持搜索检索，筛选下拉同样可在全量标签池中检索稀有标签；详情页「建议标签」从库内已有标签中按名称/触发词/目录名启发式推荐候选（附命中理由，点击即添加——只给候选、绝不自动写入）
- **推荐参数**：为每个模型保存采样步数、CFG、采样器、调度器、精度、推荐分辨率区间与备注

### 批量与在线

- **批量操作**：`Ctrl+点击` 快速多选、`Shift+点击` 范围选择（与资源管理器同语义）；批量收藏/评分/NSFW/推荐参数（只填需修改字段，留空保持原值）/标签（添加/移除/替换三种模式，可从库内标签池点选，万级多选分块下发）/触发词填充/Civitai 识别/禁用/删除；长耗时批量可随时 `Esc` 请求取消并保留已完成部分
- **Civitai 在线识别**：走 civitai.red 站点（NSFW 模型无需跳转即可识别），按文件 SHA256 反查模型版本，一键补全空缺的触发词与备注（绝不覆盖已有标注），可勾选示例图批量导入为封面；哈希结果持久缓存并由后台队列预热，首次识别也可秒级返回；设置页提供 Civitai 功能全局开关，关闭后主进程对每个联网通道 fail-closed 拒绝，实现零 Civitai 流量（不仅隐藏界面入口）；设置页另提供全库批量识别队列——后台串行反查未识别模型，命中即保存模型页链接并补全空缺的触发词与备注，带全局进度浮条、`Esc` 取消与连续失败熔断，未收录（404）结果缓存 24 小时避免重复请求
- **应用内检查更新**：设置页一键查询 GitHub Releases 最新版本；启动后延迟静默自动检查（可关闭），发现新版本时提示并可直接在设置页下载
- **网络代理**：设置页可切换「跟随系统 / 直连 / 手动代理」（手动支持 `http://`、`https://`、`socks5://` 地址，保存后立即生效、无需重启），统一覆盖 Civitai 识别、示例图/视频代理与应用内更新下载；代理为机器级配置，随系统留存而不随模型库迁移，地址格式不合法时保存会被忽略

### 数据与体验

- **关联存储**：界面设置（主题/视图/智能视图/扫描规则等）与封面、参数、备注等用户数据全部保存在模型根目录的 `.modelvault/` 内，按相对路径关联，随文件夹移动/复制保持关联——换电脑打开即恢复完整配置；库内移动/重命名后重扫时自动重关联元数据（宁可不绑也绝不绑错）；库目录离线（被移动/盘符未挂载）时写入自动挂起并保留在内存，恢复后补写，绝不在失效路径重建目录；离线横幅与离线页提供「重新定位」入口——指向新路径即自动清理死条目、重扫并恢复全部标注/封面，挂起写入补落新根；写入失败自动指数退避重试，I/O 暂不可读与内容损坏分级处理（避免误删数据），恢复期间以根作用域写盘屏障抑制旧数据写回；底部「持久化状态」浮条在待落盘、写入保护、磁盘空间不足、重试暂停或增量日志损坏隔离时提示，日志损坏可一键修复重建快照
- **数据备份**：一键将当前库的设置与标注、封面打包为 zip，支持完整 / 仅标注 / 当前筛选结果三种范围，可恢复到任意模型文件夹（恢复前自动快照防覆盖）；提供模型库体检——幽灵标注 / 失效封面引用 / 孤儿封面 / 模型文件完整性（0 字节、头部不可解析、数据区截断）的只读检查；标注与封面问题支持一键安全修复，疑似损坏模型仅提示并引导重新下载/替换；导出/恢复过程显示条目级进度浮条，大库备份与恢复的 JSON 序列化移至 Worker 线程避免界面卡顿
- **模型清单导出**：设置页「数据管理」中将当前搜索/筛选/排序结果导出为 CSV（Excel 可直接打开）/ Markdown 表格 / JSON（保留结构化字段），便于外部整理与分享
- **库统计页**：侧栏「统计」入口一屏总览当前库——规模与分类占比、体积分布、标注覆盖率、基底/格式/评分分布、重复占用与体积 TOP5、近 30 天使用/从未打开概览、标签价值云（按使用量分档字号，点击直接套用/取消该标签筛选，为标签合并与清理提供依据）；可跳转的统计行点击后直接切回模型视图并套用对应筛选（分类/格式/基底/标注缺失/重复项）；头部支持把全库使用轨迹导出为 CSV / JSON 留存，便于外部核对清理决策；页内「跨库存储总览」只读汇总各库索引/元数据，量化跨库重复组与可释放空间（按索引签名缓存，库列表变化自动失效），每个重复组成员提供「定位」（切库并打开详情）与「到该库处理」（切库并开启重复筛选），清理统一走对应库既有删除链路
- **体验细节**：亮/暗/跟随系统主题（同步原生标题栏）、强调色预设与自定义、卡片尺寸与展示内容配置、详情页全屏画廊（滚轮缩放、拖拽平移、90° 旋转与一键复位）、窗口尺寸位置记忆；内容区滚动超 240px 出现「返回顶部」悬浮按钮（平滑回顶）；窗口宽度 <960px 时侧栏操作区收起，标题栏 ☰ 菜单保留重新扫描/选择文件夹入口；第二实例启动不重复开窗，直接唤起并聚焦已运行窗口；设置页「关于」提供「复制诊断信息」（应用/运行时/平台版本一键进剪贴板，反馈问题免手打）与「导出诊断包」（版本环境/设置摘要/库状态/缓存体积/最近日志打包为 zip，支持脱敏导出）；设置页单行截断的说明文字悬停显示完整内容；多选批量操作栏置顶常驻，不随模型列表滚动

## 界面展示

**模型浏览**：卡片式首页，左侧分类筛选与计数、顶部搜索与排序，扫描全程异步不阻塞 UI。

![模型浏览主界面](image/Exhibition-3.png)

**模型详情**：上传/粘贴封面图片、编辑推荐参数与备注。

![模型详情页](image/Exhibition-4.png)

**Civitai模型站识别**：一键识别Civitai模型站对应链接并获取示例图。

![模型详情页](image/Exhibition-5.png)

**软件设置**：支持丰富的自定义设置内容。

![模型详情页](image/Exhibition-6.png)

## 快速开始

环境要求：Windows 10 及以上，Node.js ≥ 22.22.2（`package.json` `engines` 声明；仓库未启用 `engine-strict`，npm 对越界版本默认仅告警不阻断，请自行确认版本——jsdom 31 要求 Node ≥ 22.22；CI 与发布构建统一以 Node 24 执行）。

```bash
# 1. 安装依赖（prepare 脚本自动激活 husky pre-commit 钩子）
npm install

# 2. 启动开发模式（热重载）
npm start
```

> Electron 二进制镜像（O2）：`electron_mirror` / `electron_builder_binaries_mirror` 非 npm 项目配置键（npm 11+ 会对 `.npmrc` 中的这两项打印 “Unknown project config” 告警），已迁移为环境变量——CI 在 `ci.yml` / `release.yml` 的 job 级 `env` 注入 `ELECTRON_MIRROR` 与 `ELECTRON_BUILDER_BINARIES_MIRROR`；本地开发者在国内网络环境下可在 `npm install` 前设置同名环境变量（PowerShell：`$env:ELECTRON_MIRROR='https://npmmirror.com/mirrors/electron/'`，另一项同理，值见 CI 工作流）加速首次下载；不设置则回落官方源，功能不受影响。

> pre-commit 门禁（lint-staged）：提交前对**暂存文件**依次执行 `eslint --fix` 与 `prettier --write`（js/mjs/cjs/vue），json/css/html/md/yml 走 `prettier --write`；修复结果自动重新暂存，ESLint 报错即阻断提交。CI 全量门禁口径不变，钩子仅把反馈前移到本地。

## 技术栈

| 组件             | 版本 | 说明                                   |
| ---------------- | ---- | -------------------------------------- |
| Electron         | ^45  | 跨平台桌面运行时                       |
| electron-vite    | ^6   | 构建/开发工具链，内置 HMR 热重载       |
| Vue 3            | ^3.5 | 渲染进程前端框架                       |
| electron-builder | ^26  | Windows 打包（portable 单文件便携版）  |
| Vite             | ^8   | 底层构建引擎（Rolldown 内核）          |
| vitest           | ^5   | 单元测试（主进程 + 渲染层 store/组件） |

## 键盘与鼠标快捷键

| 操作              | 快捷键                    | 说明                                                         |
| ----------------- | ------------------------- | ------------------------------------------------------------ |
| 聚焦搜索框        | `Ctrl+F`                  | 全局可用（面板打开或未选文件夹时无效）                       |
| 进入多选并全选    | `Ctrl+A`                  | 作用于当前筛选结果；输入框内保持原生全选                     |
| 退出多选          | `Esc`                     | 批量进行中先**请求取消**（保留已完成部分）；无多选时清空搜索 |
| 批量收藏          | `Ctrl+D`                  | 多选模式批量收藏；详情打开时收藏当前模型                     |
| 批量删除          | `Delete`                  | 多选模式移入系统回收站（弹确认层）                           |
| 快速勾选          | `Ctrl+点击`               | 非多选模式直接进入多选并选中该卡片/行                        |
| 范围选择          | `Shift+点击`              | 从上次点击项范围选中（与资源管理器同语义）                   |
| 网格/列表导航     | `方向键` / `Home` / `End` | 移动焦点卡片/行                                              |
| 激活焦点项        | `Enter` / `Space`         | 打开详情；多选模式下切换选中                                 |
| 收藏 / 删除焦点项 | `F` / `Delete`            | 焦点卡片快速收藏；弹出删除确认                               |

> 输入控件（搜索框/文本域/下拉）内除 `Ctrl+F` 外均不拦截按键，保持原生文本编辑行为。
>
> 表中 `Ctrl+F` / `Ctrl+A` / `Ctrl+D` / `Delete` 四项可在「设置 → 快捷键」中改绑：点击「修改」后按下目标组合即保存生效（`Esc` 取消），支持逐项或全部恢复默认；裸字母/符号键与其它动作已占用的组合会被拒绝并给出提示。`Esc` 属模态逐层退出协议（统一模态栈后进先出：一次 `Esc` 只关闭最上层浮层，不触发底层退出多选/清空搜索；输入法组合态下让位候选词取消），不参与自定义。

## 常用脚本

| 命令                        | 说明                                                                                            |
| --------------------------- | ----------------------------------------------------------------------------------------------- |
| `npm start` / `npm run dev` | 启动开发模式（主进程/渲染进程热重载）                                                           |
| `npm run build`             | 编译主进程、preload、渲染进程到 `out/`                                                          |
| `npm run lint`              | ESLint 代码检查（flat config，错误级规则）                                                      |
| `npm run typecheck`         | TypeScript checkJs 纯类型检查（shared/preload/main/renderer JS，严格度棘轮）                    |
| `npm test`                  | 运行单元测试（vitest，`test:watch` 为监视模式）                                                 |
| `npm run test:coverage`     | 运行单元测试并生成覆盖率报告（含防退化阈值门禁）                                                |
| `npm run smoke`             | 启动 `out/` 编译产物冒烟检查（主窗口/页面加载/preload+IPC 往返/图片协议）                       |
| `npm run bench`             | 渲染层性能基准（默认 10k 合成模型：筛选/搜索/排序/拼音；`--models=50000`、`--check`、`--json`） |
| `npm run preview`           | 以生产构建产物启动应用预览                                                                      |
| `npm run dist`              | 编译并打包单文件便携版 EXE 到 `dist/{version}/`                                                 |
| `npm run dist:dir`          | 编译并生成免安装目录（快速验证打包结果）                                                        |

## 打包说明

- 打包配置见 `electron-builder.yml`（portable 单文件便携版，x64），产物为 `dist/{version}/ModelVault-{version}.exe`
- 单文件 EXE 运行时不在其所在目录生成任何文件：引导信息（库列表/激活库）与日志保存在 `%APPDATA%\modelvault\`，库设置与模型元数据随库保存在用户选择的模型文件夹
- 首次启动需解压到系统临时目录，启动速度略慢于常规安装版；Windows 10+ 可直接运行，无额外运行时依赖
- 如需更换应用图标，替换 `build/icon.ico`（需包含 256×256 及以上尺寸）；也可临时放置 512×512 以上的正方形 `icon.png` 到 `build/`，运行 `node scripts/generate-icon.mjs` 生成多尺寸 ico（源图不入库）

## 项目结构

```
ModelVault/
├── build/                        # 打包资源：应用图标 icon.ico
├── image/                        # 软件界面截图（README 展示用）
├── .github/workflows/            # CI 质量门禁（ci.yml）+ 标签发布构建（release.yml）
├── scripts/                      # 工具脚本（启动冒烟 smoke / 性能基准 bench / 应用图标生成 / CSP 检查）
├── src/
│   ├── shared/                   # 主/渲染进程共享契约与常量（分类标签/扩展名/默认设置/
│   │                             #   枚举/错误码/全局快捷键注册表；IPC 契约注册表按域拆分在 ipc-schema/，
│   │                             #   异常字段安全读取助手 error-text.js）
│   ├── main/                     # 主进程
│   │   ├── index.js              # 应用入口：生命周期、单实例锁、全局错误处理
│   │   ├── windows/mainWindow.js # 主窗口创建/管理（窗口状态记忆、WCO 标题栏）
│   │   ├── menu.js               # 窗口级快捷键（无原生菜单栏模式）
│   │   ├── ipc.js                # IPC 处理器注册入口（应用信息/主题/异常上报）
│   │   ├── ipc/models/           # 模型管理 IPC 适配层（按域拆分：scan/decorate/covers/
│   │   │                         #   meta/misc/files/civitai/backup/store/）
│   │   ├── protocol.js           # mvimg:// / civimg:// 图片协议门面（protocol/：
│   │   │                         #   local-image 白名单校验 / remote-image CDN 代理）
│   │   ├── fatal-error.js / quit.js / theme.js / logger.js / smoke.js（冒烟检查项）
│   │   ├── utils.js              # 共享原语门面（utils/：路径/并发/网络/进程/文件系统）
│   │   └── services/             # 主进程服务层：扫描分类、关联存储（.modelvault/）与
│   │                             #   持久化状态中心、原子写入、元数据重关联、目录监控、
│   │                             #   封面/缩略图、装饰管线领域事实（decorate/）、备份恢复、
│   │                             #   检查更新、Civitai 客户端、哈希预热、网络代理、
│   │                             #   绘画工具目录发送、跨库总览、safetensors 头部解析等
│   ├── preload/                  # 预加载脚本（O5 按域拆分）：core.js IPC 通道白名单
│   │                             #   校验原语、api/ 九域便捷方法切片、index.js 装配门面
│   │                             #   + contextBridge 暴露；thumb-preload.js 缩略图渲染子窗口
│   └── renderer/                 # 渲染进程（Vue 3）
│       └── src/
│           ├── App.vue / main.js / error-report.js  # 根组件 / 入口 / 错误上报链路
│           ├── constants/        # 推荐参数常量、强调色预设
│           ├── store/            # 全局响应式状态（按域拆分：筛选/库切换/批量/
│           │                     #   增量扫描/封面/Civitai/智能视图/派生数据等）
│           └── components/       # TopBar / Sidebar / VirtualModelGrid / VirtualModelList /
│                                 #   ModelCard / ModelDetail（detail/：封面、自动解析、
│                                 #   Civitai、基底兼容性、参数与标签编辑）/ BatchBar /
│                                 #   BatchParamsEditor / BatchTagEditor / BatchFailuresBar /
│                                 #   StatsPage（stats/ 分块）/ CrossLibraryOverview /
│                                 #   SettingsPage（settings/ 分块）/ ConfirmOverlay /
│                                 #   PersistenceStatusBar / ToastHost
├── tests/                        # vitest 单元测试（主进程 + 渲染层 store 与组件）
├── electron.vite.config.mjs      # electron-vite 配置
├── electron-builder.yml          # 打包配置（portable 单文件）
└── package.json
```

## 开发指南

### 主进程与渲染进程通信

渲染进程**没有**裸 `invoke` 入口，所有 invoke 通道必须在 `src/shared/ipc-schema/` 注册表登记（O-3 按域拆分：`schema-*.js` 域文件声明、`index.js` 聚合门面为唯一导入入口；单一来源：preload 白名单由注册表键集派生，payload schema 一并声明，未登记通道被 fail-closed 拒绝）：

1. 在 `src/shared/ipc-schema/` 对应域文件（`schema-app.js` / `schema-meta.js` 等 `schema-*.js`）中登记通道：带参通道用 `vObj`/`vStr` 等构造器声明 payload 结构门禁，无参通道登记 `vVoid()`：

```js
'my:channel': vObj({ fields: { id: vStr({ required: true, max: 2000 }) } })
```

2. 在 `src/main/ipc.js` 或 `src/main/ipc/models/` 对应域模块中注册处理器（统一经 `wrapHandler`，自动执行 schema 前置校验与异常兜底；事件推送类通道在 `IPC_EVENT_CHANNELS` 登记，preload 的订阅白名单由此派生）：

```js
wrapHandler('my:channel', async (event, payload) => {
  return 'result'
})
```

3. 在 `src/preload/api/` 对应域文件（与 schema 域同名：`app.js` / `settings.js` / `store.js` / `scan.js` / `meta.js` / `covers.js` / `files.js` / `backup.js` / `civitai.js`）中添加语义化方法（内部统一走 `core.js` 的 `invokeValidated` / `subscribe`；`index.js` 仅装配 api 面并经 contextBridge 暴露），渲染进程通过 `window.api.myDomain.doThing(payload)` 调用。

4. 业务失败返回 `{ error: '展示文案' }`；preload 会在 IPC 边界统一附加稳定 `code`（枚举见 `src/shared/error-codes.js`，`error` 文案保持不变）。新增失败路径优先用 `ipcError(IPC_ERROR.X, '文案')` 显式给码；渲染层按 `code` 做离线/繁忙/冲突等分支，不要匹配中文文案。

> invoke 通道与两侧调用/注册点、事件通道与 preload 订阅点的一致性均由 `tests/ipcSchema.test.js` 双向对账锁定，任一侧漏改即测试失败。错误码契约另由 `tests/errorCodeReconcile.test.js` 对账：兼容映射（中文文案 → code）的每个键必须仍能在源码中找到产出点，映射值与源码中的 `E_*` 字面量必须是枚举成员——改文案不会再让失败路径静默退化为 `E_BUSINESS`。

### 类型检查

项目为纯 JavaScript，以 TypeScript 编译器 `checkJs` 模式做**纯类型检查**（`npm run typecheck`，无构建产物）：`tsconfig.json` 当前覆盖 `src/shared/`（IPC 通道单一来源注册表、默认设置等跨进程契约）、`src/preload/`、`src/main/` 全层（services、ipc handlers、协议/窗口/入口）以及 `src/renderer/src/` 全部 `.js`（store/composables/components 纯逻辑/常量；`.vue` 模板不在 checkJs 范围，由组件测试覆盖）。`src/renderer/src/store/global.d.ts` 声明 `window.api` 与 `*.vue`/`*.css` 模块。覆盖范围与严格度按棘轮渐进扩展：严格度开关仅开启「实测零错误（或一次性修复后归零）」的项（当前已开启十一项：`strictNullChecks` / `strictFunctionTypes` / `strictBindCallApply` / `noImplicitThis` / `noFallthroughCasesInSwitch` / `noImplicitOverride` / `noUncheckedIndexedAccess` / `noImplicitReturns` / `useUnknownInCatchVariables` / `noImplicitAny` / `exactOptionalPropertyTypes`；待消化项已清空，棘轮收官，台账见 `tsconfig.json` 注释）。`useUnknownInCatchVariables` 消化模式已固化：catch 变量按 unknown 处理，`.message/.code/.name/.stack` 一律经 `src/shared/error-text.js` 纯助手（`errorMessage`/`errorCode`/`errorName`/`errorStack`）安全读取，非 Error 抛出值降级为可读文案、行为不漂移；为跨模块共享的数据结构补写 JSDoc 类型标注（如 `SchemaRule`/`WatcherState`/`BackupManifest` typedef）即可让检查器捕获字段改名/漏改类回归，也是消化剩余严格度开关的主要途径。

### 快捷键与窗口

应用不显示原生菜单栏，快捷键在 `src/main/menu.js` 中通过 `before-input-event` 窗口级注册：`F11` 全屏切换；DevTools 与刷新快捷键**仅在开发环境生效**。窗口统一在 `src/main/windows/` 管理，可参照 `mainWindow.js` 创建多窗口。

### 日志

- 位置：`%APPDATA%\modelvault\logs\modelvault-YYYY-MM-DD.log`（按天分文件，保留 14 天）
- 用法：`import logger from './logger'` 后调用 `logger.info / warn / error`
- 性能基线（PERF-2）：冷启动/切库等关键路径耗时以 `[perf]` 前缀写入日志（`startPerf` 打点，见 `src/main/services/perf.js`；缩略图渲染仅记录超过 2s 的慢任务），优化前后可按前缀检索对比
- 主进程全局异常自动记录；渲染进程异常经 `app:reportError` 通道上报写入同一日志，同类错误节流降噪

### 测试

单元测试位于 `tests/`（118 个文件 / 2196 个用例通过，另 1 个跳过；渲染层 store 测试自 appStore.test.js 按域拆分为 appStore*.test.js，共享装配在 `tests/helpers/storeTest.js`）：主进程纯逻辑与 IPC handler（node 环境）、渲染层 store 按域拆分测试、组件交互测试（`@vue/test-utils` + jsdom，文件头 `// @vitest-environment jsdom` 声明）。Electron API 在 `tests/setup.js` 中统一 mock，公共挂载/IPC 脚手架在 `tests/helpers/` 中复用。新增纯函数模块或组件交互时请同步补充用例，运行 `npm test` 验证；`npm run test:coverage` 受防退化阈值门禁约束（Statements 79% / Branches 71% / Functions 77% / Lines 81%），门禁按「实测基线下浮 ~10pt」口径随基线上移棘轮渐进上调（棘轮记录见 `vitest.config.mjs` 注释）。

### CI 与发版

- `ci.yml`：push 到 main / PR 时运行质量门禁（Node 24 单腿：ESLint → Prettier → 类型检查 → 单元测试（含覆盖率门禁）→ 三端编译 → 产物完整性校验 → 启动冒烟 → 覆盖率归档；`release.yml` 打包同为 Node 24，并在打包前复跑同口径门禁（lint/格式/类型/运行时依赖审计/覆盖率测试）并归档 SPDX SBOM，验证与出货构建口径统一）
- `release.yml`：推送 `v*` 标签触发 Windows 打包，自动创建 GitHub Release 并附加 EXE 与 SHA256 校验和（标签版本须与 `package.json` 一致，不一致构建提前失败；打包后先做 portable EXE 启动冒烟，通过后才创建 Release）
- **发版流程与版本号约定（A2）**：目标约定为 `v{major}.{minor}.{patch}` 语义化格式（如 `v0.9.0`）——更新 `package.json` 版本号并提交 → `git tag v0.9.0` → 推送标签即自动构建并创建 Release（默认标记为 Latest）；打包流程可在 Actions 页用 `workflow_dispatch` 输入版本号（缺省读取 `package.json` 的 `version`）做不建 Release 的演练。**当前公测沿用 `Beta-{minor}` 遗留标签**（如 `Beta-0.9`）：不触发 `release.yml`，需本地 `npm run dist` 打包后手动创建 Pre-release 并上传 `ModelVault-{version}.exe` 与 `.sha256`。应用内更新只识别 v 前缀纯数字三段版本（V-06 安全设计），Beta 标签发布不会出现在应用内更新提示中；Latest 为遗留标签时会自动回查 Release 列表取最新合规版本，列表内也无合规版本则视为暂无更新
- **定时依赖审计**：每周一 04:00 UTC 对 lockfile 执行依赖漏洞巡检（不跑完整门禁），填补 main 分支无推送时的 CVE 检测空白
- **代码签名（E1）**：配置仓库 Secrets `CSC_LINK`（base64 PFX）与 `CSC_KEY_PASSWORD` 后，electron-builder 自动为 EXE 做 SHA256 Authenticode 签名；`MODELVAULT_SIGNER_THUMBPRINT`（证书 SHA1 指纹）会在构建期注入主进程，应用内更新下载复用与安装前均强制「签名有效 + 指纹一致」。构建期注入的指纹优先于运行期同名环境变量（后者仅在未签名构建时作为兜底配置，不能覆盖官方钉扎）。未配置证书时构建继续，应用内更新退化为仅 SHA256 校验；安装前会复核文件哈希与下载完成时记录的校验和基准一致，不一致即拒绝安装并清理

## 安全要点

- `contextIsolation: true` + `nodeIntegration: false` + `sandbox: true`，渲染进程无 Node 能力；preload 仅暴露白名单通道
- `mvimg://` 图片协议仅允许访问当前模型根目录内文件（越界返回 403）；`civimg://` 远程图片代理仅放行 Civitai 官方 CDN 域名白名单（https 强制，防 SSRF）
- 渲染进程导航一律拦截；外部链接仅 https 且命中域名白名单（github.com / civitai.com / civitai.red）才经系统浏览器打开，其余静默拦截（用户信息段伪装与相似域名均按真实主机匹配拒绝）；HTML 含 CSP 策略
- 模型删除移入系统回收站（非永久删除）；扫描根目录白名单校验；删除/移动/禁用/跨库传输等破坏性操作统一按 realpath 校验归属，库内 junction 指向库外时拒绝；封面导入有图片魔数校验与大小预检；move 模式拖拽导入必须经原生来源确认框（列出来源、默认取消）
- 缩略图隐藏窗口与主窗口同样经 `setWindowOpenHandler` 拒绝新窗口；`civimg://` 回源 FIFO 队列限容（超限快速失败走 502 且不记负缓存），Range 透传白名单要求至少一侧非空；渲染可控字符串写日志前统一净化；诊断包可选脱敏导出（将模型库路径、用户目录与用户名替换为占位符）
- 应用内更新强制 SHA256 校验；配置发布者证书指纹后，下载复用与安装前还会校验 Authenticode（状态 Valid + 指纹一致），失败即拒绝执行
- 开发类快捷键（DevTools/刷新）在生产环境禁用
