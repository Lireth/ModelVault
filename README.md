# ModelVault（模匣）

![Platform](https://img.shields.io/badge/Windows-10%2B-0078D6?logo=windows11&logoColor=white)
![Tauri](https://img.shields.io/badge/Tauri-2-24C8DB?logo=tauri&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-stable-000000?logo=rust&logoColor=white)
![Vue](https://img.shields.io/badge/Vue-3.5-4FC08D?logo=vuedotjs&logoColor=white)
![Node](https://img.shields.io/badge/Node.js-%E2%89%A522.22-339933?logo=nodedotjs&logoColor=white)
![Tests](https://img.shields.io/badge/tests-vitest%20876%20%2B%20cargo%20238-6E9F18?logo=vitest&logoColor=white)
![Release](https://img.shields.io/github/v/release/Lireth/ModelVault?include_prereleases&label=release)
![License](https://img.shields.io/github/license/Lireth/ModelVault)

基于 **Tauri 2 + Rust + Vite + Vue 3** 的 Windows 平台本地 AI 绘画模型管理软件，提供便携版单文件 EXE 与 NSIS 安装包，开箱即用。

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
- [交付文档](#交付文档)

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
- **按标签整理（一键移动文件）**：多选 LoRA 后一键在库根创建 LoRA 文件夹及其下 7 个分类子文件夹（已有的不动），把已标注分类标签的 LoRA 移入 `LoRA/<标签>/`、未标注的移入 `LoRA/` 根目录，元数据键随移动即时迁移；移动后文件夹名与标签一致，自动标签保持稳定，整表重扫收敛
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
- **模型对比**：多选 2~6 个模型后一键并排对比——分类/二级分类/基底模型/体积/修改时间/评分/收藏/NSFW/推荐参数/触发词/标签/备注同屏展示，取值不一致的行高亮；数据取自当前库标注与自动解析结果，打开期间按 id 快照固定对比对象，点击模型可直接跳转详情

### 批量与在线

- **批量操作**：`Ctrl+点击` 快速多选、`Shift+点击` 范围选择（与资源管理器同语义）；批量收藏/评分/NSFW/推荐参数（只填需修改字段，留空保持原值）/标签（添加/移除/替换三种模式，可从库内标签池点选，万级多选分块下发）/触发词填充/Civitai 识别/Civitai 分配标签/获取示例图/一键移动文件（按标签整理）/禁用/删除；长耗时批量可随时 `Esc` 请求取消并保留已完成部分
- **Civitai 在线识别**：走 civitai.red 站点（NSFW 模型无需跳转即可识别），按文件 SHA256 反查模型版本，一键补全空缺的触发词与备注（绝不覆盖已有标注），可勾选示例图批量导入为封面；哈希结果持久缓存并由后台队列预热，首次识别也可秒级返回；设置页提供 Civitai 功能全局开关，关闭后主进程对每个联网通道 fail-closed 拒绝，实现零 Civitai 流量（不仅隐藏界面入口）；设置页另提供全库批量识别队列——后台串行反查未识别模型，命中即保存模型页链接并补全空缺的触发词与备注，带全局进度浮条、`Esc` 取消与连续失败熔断，未收录（404）结果缓存 24 小时避免重复请求；批量栏「更多」另提供「Civitai 分配标签」（仅 LoRA：按已保存的 Civitai 链接查询分类并映射为本地分类标签，character→角色、style→风格、concept→概念、clothing→服饰、background→背景、pose→姿势、tool→工具，已有标签会被覆盖）与「获取示例图」（为无示例图的选中模型从 Civitai 导入前 4 张示例图作为封面，已有示例图的跳过）
- **应用内检查更新**：设置页一键查询 GitHub Releases 最新版本；启动后延迟静默自动检查（可关闭），发现新版本时提示并可直接在设置页下载
- **网络代理**：设置页可切换「跟随系统 / 直连 / 手动代理」（手动支持 `http://`、`https://`、`socks5://` 地址，保存后立即生效、无需重启），统一覆盖 Civitai 识别、示例图/视频代理与应用内更新下载；代理为机器级配置，随系统留存而不随模型库迁移，地址格式不合法时保存会被忽略

### 数据与体验

- **关联存储**：界面设置（主题/视图/智能视图/扫描规则等）与封面、参数、备注等用户数据全部保存在模型根目录的 `.modelvault/` 内，按相对路径关联，随文件夹移动/复制保持关联——换电脑打开即恢复完整配置；库内移动/重命名后重扫时自动重关联元数据（宁可不绑也绝不绑错）；库目录离线（被移动/盘符未挂载）时写入自动挂起并保留在内存，恢复后补写，绝不在失效路径重建目录；离线横幅与离线页提供「重新定位」入口——指向新路径即自动清理死条目、重扫并恢复全部标注/封面，挂起写入补落新根；写入失败自动指数退避重试，I/O 暂不可读与内容损坏分级处理（避免误删数据），恢复期间以根作用域写盘屏障抑制旧数据写回；底部「持久化状态」浮条在待落盘、写入保护、磁盘空间不足、重试暂停或增量日志损坏隔离时提示，日志损坏可一键修复重建快照
- **数据备份**：一键将当前库的设置与标注、封面打包为 zip，支持完整 / 仅标注 / 当前筛选结果三种范围，可恢复到任意模型文件夹（恢复前自动快照防覆盖）；提供模型库体检——幽灵标注 / 失效封面引用 / 孤儿封面 / 模型文件完整性（0 字节、头部不可解析、数据区截断）的只读检查；标注与封面问题支持一键安全修复，疑似损坏模型仅提示并引导重新下载/替换；导出/恢复过程经 `models:backupProgress` 事件驱动条目级进度浮条；大库备份与恢复的打包、解析与 JSON 序列化在 Rust 主进程异步命令中执行，不占用渲染层主线程
- **模型清单导出**：设置页「数据管理」中将当前搜索/筛选/排序结果导出为 CSV（Excel 可直接打开）/ Markdown 表格 / JSON（保留结构化字段），便于外部整理与分享
- **库统计页**：侧栏「统计」入口一屏总览当前库——规模与分类占比、体积分布、标注覆盖率、基底/格式/评分分布、重复占用与体积 TOP5、近 30 天使用/从未打开概览、标签价值云（按使用量分档字号，点击直接套用/取消该标签筛选，为标签合并与清理提供依据）；可跳转的统计行点击后直接切回模型视图并套用对应筛选（分类/格式/基底/标注缺失/重复项）；头部支持把全库使用轨迹导出为 CSV / JSON 留存，便于外部核对清理决策；页内「跨库存储总览」只读汇总各库索引/元数据，量化跨库重复组与可释放空间（按索引签名缓存，库列表变化自动失效），每个重复组成员提供「定位」（切库并打开详情）与「到该库处理」（切库并开启重复筛选），清理统一走对应库既有删除链路
- **界面语言（F5）**：设置 → 外观切换「简体中文 / English」，随库设置保存并在保存后立即生效（同步 `<html lang>`）；当前已覆盖顶栏、侧栏、工具行、结果筛选栏与外观设置，其余页面按批次持续接入词典
- **体验细节**：亮/暗/跟随系统主题（同步原生标题栏）、强调色预设与自定义、卡片尺寸与展示内容配置、详情页全屏画廊（滚轮缩放、拖拽平移、90° 旋转与一键复位）、窗口尺寸位置记忆；内容区滚动超 240px 出现「返回顶部」悬浮按钮（平滑回顶）；窗口宽度 <960px 时侧栏操作区收起，标题栏 ☰ 菜单保留重新扫描/选择文件夹入口；第二实例启动不重复开窗，直接唤起并聚焦已运行窗口；设置页「关于」提供「复制诊断信息」（应用/运行时/平台版本一键进剪贴板，反馈问题免手打）与「导出诊断包」（版本环境/设置摘要/库状态/缓存体积/最近日志打包为 zip，支持脱敏导出）；设置页单行截断的说明文字悬停显示完整内容；多选批量操作栏置顶常驻，不随模型列表滚动；渲染层每 5s 向主进程上报心跳，窗口可见且 30s 无心跳（WebView2 崩溃/卡死）时自动重载页面（退避重试至多 2 次）

## 界面展示

**模型浏览**：卡片式首页，左侧分类筛选与计数、顶部搜索与排序，扫描全程异步不阻塞 UI。

![模型浏览主界面](image/Exhibition-1.png)

**模型详情**：上传/粘贴封面图片、编辑推荐参数与备注；右侧并排展示 Civitai 识别、文件元数据自动解析与基底兼容性。

![模型详情页](image/Exhibition-2.png)

**库统计**：一屏总览分类占比、格式与评分分布、标注覆盖率与跨库存储总览。

![库统计页](image/Exhibition-3.png)

**软件设置**：模型文件夹、绘画工具目录、导入方式、自动扫描、Civitai 识别、网络代理与 NSFW 展示等自定义设置。

![设置页](image/Exhibition-4.png)

## 快速开始

环境要求：Windows 10 及以上（含 WebView2 Runtime，Windows 11 与新版 Windows 10 默认预装；安装包在缺失时会自动下载引导程序），Node.js ≥ 22.22.2，Rust stable（`x86_64-pc-windows-msvc`）与 MSVC 生成工具（Visual Studio Build Tools）。

```bash
# 1. 安装依赖（prepare 脚本自动激活 husky pre-commit 钩子）
npm install

# 2. 启动开发模式（Tauri 开发窗口 + Vite 热重载）
npm start

# 3. 构建正式发布产物（便携版 EXE + NSIS 安装包）
npm run dist
```

> pre-commit 门禁（lint-staged）：提交前对**暂存文件**依次执行 `eslint --fix` 与 `prettier --write`（js/mjs/cjs/vue），json/css/html/md/yml 走 `prettier --write`；修复结果自动重新暂存，ESLint 报错即阻断提交。CI 全量门禁口径不变，钩子仅把反馈前移到本地。

## 技术栈

| 组件       | 版本   | 说明                                                            |
| ---------- | ------ | --------------------------------------------------------------- |
| Tauri 2    | ^2.13  | 桌面运行时（Rust 主程序 + 系统 WebView2）                       |
| Rust       | stable | 应用核心（`modelvault-core` / `modelvault-ipc` / `desktop` 壳） |
| Vue 3      | ^3.5   | 渲染层前端框架                                                  |
| Vite       | ^8     | 渲染层构建与 HMR（Rolldown 内核）                               |
| vitest     | ^5     | 渲染层 store / 组件与共享契约层测试                             |
| cargo test | —      | Rust 核心/契约/验收测试（含真实磁盘链路验收）                   |
| NSIS       | 3.13   | Windows 安装包（Tauri bundler 管理）                            |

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

| 命令                                                             | 说明                                                                                            |
| ---------------------------------------------------------------- | ----------------------------------------------------------------------------------------------- |
| `npm start` / `npm run dev`                                      | 启动 Tauri 开发模式（Rust 桌面壳 + Vite 渲染层热重载）                                          |
| `npm run build`                                                  | 等同 `npm run dist`，构建正式发布产物                                                           |
| `npm run vite:build`                                             | 仅构建渲染层到 `dist-tauri/renderer/`（Tauri 内嵌资源）                                         |
| `npm run lint`                                                   | ESLint 代码检查（flat config，错误级规则）                                                      |
| `npm run typecheck`                                              | TypeScript checkJs 纯类型检查（shared + renderer JS，严格度棘轮）                               |
| `npm test`                                                       | 运行渲染层/共享层单元测试（vitest，`test:watch` 为监视模式）                                    |
| `npm run test:coverage`                                          | 运行单元测试并生成覆盖率报告（含防退化阈值门禁）                                                |
| `cargo test --workspace`                                         | 运行 Rust 核心 / IPC 契约 / 桌面壳测试（含真实磁盘链路验收测试）                                |
| `cargo fmt --all -- --check`                                     | Rust 格式检查（rustfmt，与 CI 同口径）                                                          |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Rust 静态检查（clippy 全工作区全目标，告警即失败）                                              |
| `npm run smoke`                                                  | 启动真实便携版 EXE 冒烟（`smoke:legacy` 旧版数据兼容、`smoke:relocated` 异目录运行）            |
| `npm run bench`                                                  | 渲染层性能基准（默认 10k 合成模型：筛选/搜索/排序/拼音；`--models=50000`、`--check`、`--json`） |
| `npm run dist`                                                   | 构建 Tauri release → 便携版 EXE + NSIS 安装包 + SHA256 校验和到 `dist/{version}/`               |
| `npm run dist:portable`                                          | 仅构建便携版 EXE（跳过 NSIS 安装包）                                                            |

## 打包说明

- 打包配置见 `src-tauri/tauri.conf.json`（Tauri 2，Windows x64）：`bundle.targets = ["nsis"]` 生成 NSIS 安装包，`scripts/build-release.mjs` 将独立可执行文件复制为便携版。
- 产物位于 `dist/{version}/`：
  - `ModelVault-{version}.exe`：自包含便携版单文件（应用内更新与 GitHub Release 资产按此命名）；
  - `ModelVault-{version}.exe.sha256`：SHA256 校验和；
  - `ModelVault_{version}_x64-setup.exe`：NSIS 安装包（默认当前用户安装至 `%LOCALAPPDATA%\ModelVault`，静默参数 `/S`，卸载程序 `uninstall.exe`）；
  - `ModelVault_{version}_x64-setup.exe.sha256`：安装包校验和。
- 应用数据目录与旧版保持一致：引导设置（库列表/激活库/代理/工具目录）与日志保存在 `%APPDATA%\modelvault\`，库设置与模型元数据随库保存在用户选择的模型文件夹 `.modelvault\`；便携版与安装版共用同一份用户数据，卸载不会删除用户数据。
- 便携版可在任意目录运行（含中文/空格路径），不会在 EXE 所在目录写入任何文件；首次运行依赖系统 WebView2 Runtime（Windows 10+ 通常已预装，NSIS 安装包在缺失时自动下载引导程序）。
- 应用图标：`src-tauri/icons/icon.ico`（含 16/24/32/48/64/128/256 多尺寸）；如需更换，放置 512×512 以上正方形 PNG 到 `src-tauri/icons/icon.png`，运行 `node scripts/generate-icon.mjs` 重新生成（源图不入库）。
- 首次启动初始化日志、引导设置；已有旧版（Electron）用户数据直接识别并自动完成「全局设置 → 引导层 + 库层」分层迁移，详见 [用户数据兼容说明](docs/data-compatibility.md)。

## 项目结构

```
ModelVault/
├── image/                        # 软件界面截图（README 展示用）
├── docs/                         # 架构、数据兼容、发布回滚、清理清单与测试报告
├── .github/workflows/            # CI 质量门禁（ci.yml）+ CodeQL（codeql.yml）+ 标签发布构建（release.yml）
├── scripts/                      # 发布构建 build-release / 启动冒烟 tauri-smoke / 性能基准 bench / 测试运行 run-vitest / 图标生成 / CSP 改写
├── crates/
│   ├── modelvault-core/          # Rust 业务核心：扫描/元数据/封面/备份/文件操作/网络/媒体协议/
│   │                             #   设置/更新校验/跨库传输等（含 acceptance 验收测试）
│   └── modelvault-ipc/           # 58 旧通道 + fs 命令 + 事件契约、payload schema、错误码与契约导出
├── src-tauri/                    # Tauri 2 桌面壳（Cargo.toml / tauri.conf.json / capabilities / icons）
│   └── src/
│       ├── lib.rs / main.rs      # 启动编排、命令注册、退出落盘、单实例
│       ├── commands/             # Tauri commands（应用/存储/设置/扫描/元数据/封面/文件/备份/Civitai/更新/窗口/系统/诊断/健康检查/媒体/fs）
│       ├── ipc/                  # 命令统一包装（来源窗口校验、payload schema 校验、错误结构收敛）
│       ├── events/               # 主进程向渲染层推送的事件
│       ├── state.rs              # 主进程运行状态（元数据运行时、库根会话、维护锁、取消令牌）
│       ├── business.rs           # 命令公共编排（库根会话、设置同步、路径归属校验、缩略图任务）
│       ├── media/                # mvimg / civimg 自定义协议与媒体运行时
│       ├── platform/             # 对话框/剪贴板/Shell/进程/安全边界/系统信息
│       ├── window/               # 无边框主窗口、窗口状态持久化、导航拦截、外链白名单
│       ├── tasks/                # 目录监控 / 自动备份 / 哈希预热 / 渲染层心跳看门狗（按运行时拆分）
│       ├── logger.rs             # 按天日志（%APPDATA%\modelvault\logs）
│       └── smoke.rs              # 真实可执行文件启动冒烟检查（MODELVAULT_SMOKE=1）
├── src/
│   ├── shared/                   # 渲染层契约与常量（分类标签/扩展名/默认设置/枚举/错误码/
│   │                             #   快捷键/生成 IPC contract；error-text 纯助手）
│   └── renderer/                 # 渲染层（Vue 3）
│       └── src/
│           ├── App.vue / main.js / error-report.js  # 根组件 / 入口 / 错误上报链路
│           ├── api/              # Tauri 兼容层（window.api、invoke/event、窗口控件、拖放/快捷键、fs 服务）
│           ├── constants/        # 推荐参数常量、强调色预设
│           ├── store/            # 全局响应式状态（按域拆分：筛选/库切换/批量/
│           │                     #   增量扫描/封面/Civitai/智能视图/模型对比/跨库传输/派生数据等）
│           └── components/       # TopBar / Sidebar / LibraryToolbar / LibraryStates /
│                                 #   LibraryPickerOverlay / ResultBar / SearchSyntaxAssist /
│                                 #   VirtualModelGrid / VirtualModelList / ModelCard /
│                                 #   ModelDetail（detail/：封面、自动解析、Civitai、基底兼容性、
│                                 #   参数与标签编辑）/ ModelCompare / BatchBar /
│                                 #   BatchParamsEditor / BatchTagEditor / BatchFailuresBar /
│                                 #   StatsPage（stats/ 分块）/ CrossLibraryOverview /
│                                 #   SettingsPage（settings/ 分块）/ ConfirmOverlay /
│                                 #   PersistenceStatusBar / ToastHost
├── tests/                        # vitest 单元测试（渲染层 store/组件 + 共享契约层）
├── vite.config.mjs               # 渲染层构建配置（输出 dist-tauri/renderer）
├── tsconfig.json                 # checkJs 类型检查配置
└── package.json
```

## 开发指南

### 渲染层与 Rust 通信

渲染层通过 `window.api.*`（`src/renderer/src/api/index.js` 安装的 Tauri 兼容层）调用业务能力，链路如下：

1. `window.api` 语义方法 → `src/renderer/src/api/invoke.js` 的 `invokeChannel(channel, payload)`；
2. `channels.js` 依据 `src/shared/generated/ipc-contract.js` 将旧通道名（58 个）映射为 Tauri command 名（`models:scan` → `models_scan`）；事件订阅经 `api/events.js` 统一复用底层 `listen`；
3. Rust `src-tauri/src/commands/` 的命令经 `ipc/wrapper.rs` 统一执行：来源窗口校验（仅 `main`）→ `modelvault-ipc::schema` payload 校验 → handler → 错误结构收敛（`{ error, code }` / `{ canceled, code }`）；业务实现位于 `crates/modelvault-core/`；
4. 新增/调整通道时同步修改 `crates/modelvault-ipc/src/{channels,contract,schema,events}.rs`，并重新导出前端契约：

```bash
cargo run -p modelvault-ipc --bin export-contract > src/shared/generated/ipc-contract.json
```

> 契约一致性由 Rust 测试（`modelvault-ipc`）与 `tests/tauriIpcAdapter.test.js` 双向锁定；错误码契约由 `tests/errorCodeReconcile.test.js` 对账（映射文案须能在前端 JS 或 Rust 源码中找到产出点，`E_*` 字面量必须是枚举成员）。

### 类型检查

项目渲染层为纯 JavaScript，以 TypeScript 编译器 `checkJs` 模式做**纯类型检查**（`npm run typecheck`，无构建产物）：`tsconfig.json` 覆盖 `src/shared/`（共享常量/错误码/生成契约）与 `src/renderer/src/` 全部 `.js`（store/composables/components 纯逻辑/常量；`.vue` 模板不在 checkJs 范围，由组件测试覆盖），`src/renderer/src/store/api.d.ts` 将 `window.api` 结构派生自 Tauri 兼容层实现。严格度开关按棘轮保持十一项全开（`strictNullChecks` / `strictFunctionTypes` / `strictBindCallApply` / `noImplicitThis` / `noFallthroughCasesInSwitch` / `noImplicitOverride` / `noUncheckedIndexedAccess` / `noImplicitReturns` / `useUnknownInCatchVariables` / `noImplicitAny` / `exactOptionalPropertyTypes`）。

### 快捷键与窗口

主窗口由 Rust `src-tauri/src/window/mod.rs` 创建（1200×800 / 最小 960×640、无边框、隐藏菜单栏），窗口状态持久化到 `%APPDATA%\modelvault\window-state.json`（字段与旧版完全兼容）；导航仅允许应用自身来源，外链仅白名单 https 域名经系统浏览器打开。窗口快捷键由渲染层 `api/window-shortcuts.js` 捕获后调用 `window_handle_shortcut`：`F11` 全屏切换；DevTools 与刷新快捷键**仅在开发环境生效**（发布版拒绝）。

### 日志

- 位置：`%APPDATA%\modelvault\logs\modelvault-YYYY-MM-DD.log`（本地日期按天分文件，单文件 5MB 滚动分片，最多 5 个/天，保留 14 天）
- Rust 侧：`crate::logger::{info,warn,error}`（`src-tauri/src/logger.rs`），启动、窗口、IPC 慢调用/失败、更新、退出落盘与未捕获 panic 均写入日志
- 渲染层异常经 `app:reportError` 通道上报后写入同一日志（同类错误节流降噪）
- 设置页「打开日志目录」与「导出诊断包」读取同一目录，诊断包支持脱敏导出

### 测试

- 渲染层/共享层：`npm test`（65 个文件 / 876 个用例，vitest；store 按域拆分测试 + 组件交互测试 `@vue/test-utils` + jsdom）；`npm run test:coverage` 受防退化阈值门禁约束（Statements 79% / Branches 71% / Functions 77% / Lines 81%）
- Rust：`cargo test --workspace`（238 个用例，覆盖 `modelvault-core` 单元测试与 `tests/acceptance.rs` 真实磁盘链路验收：扫描/装饰/元数据日志恢复/导入移动删除重关联查重/多库传输总览/备份恢复/旧版设置迁移与损坏保护）
- 发布产物冒烟：`npm run smoke`（首次启动）、`npm run smoke:legacy`（旧版用户数据识别与迁移）、`npm run smoke:relocated`（便携版复制到中文/空格目录运行）；冒烟由 `MODELVAULT_SMOKE=1` 驱动 Rust `smoke.rs` 注入渲染层检查并校验落盘状态，详见 [测试报告（0.9.0 存档）](docs/test-report.md)

### CI 与发版

- `ci.yml`：push 到 main / PR 时运行质量门禁（Node 24 + Rust stable：运行时依赖漏洞审计（`npm audit` + `cargo audit`/RustSec）→ ESLint → Prettier → Rust 格式检查（rustfmt）→ Rust 静态检查（clippy，告警即失败）→ 类型检查 → 渲染层单测覆盖率 → `cargo test --workspace` → Tauri 2 正式构建（便携版 + NSIS）→ 产物/校验和校验 → 首次启动/旧版数据/异目录三项真实冒烟 → 产物与覆盖率归档）；PR 另做依赖差分审查（dependency-review，含 license 白名单）
- `codeql.yml`：CodeQL 静态安全扫描（push 到 main / 每周一定时 / 手动触发）
- `release.yml`：推送 `v*` 标签触发 Windows 打包，复跑同口径门禁后构建（可选 Windows 代码签名），校验便携版与安装包 Authenticode 签名，执行三项启动冒烟，通过后创建 GitHub Release 并附加 `ModelVault-{version}.exe`、`ModelVault_{version}_x64-setup.exe` 及各自 `.sha256`、SPDX SBOM
- **发版流程与版本号约定**：标签 `v{major}.{minor}.{patch}`（如 `v0.9.0`），须与 `package.json` / `src-tauri/tauri.conf.json` / `src-tauri/Cargo.toml` 三处版本一致；`workflow_dispatch` 可输入版本号做不建 Release 的演练。应用内更新只识别 `v` 前缀纯数字三段版本，按 Release 资产名 `ModelVault-{version}.exe` 与 `.exe.sha256` 查找
- **代码签名（E1）**：配置仓库 Secrets `CSC_LINK`（base64 PFX）与 `CSC_KEY_PASSWORD` 后，工作流将证书导入当前用户证书库并生成 Tauri 签名配置（`certificateThumbprint` + SHA256 + 时间戳），Tauri bundler 为主程序与 NSIS 安装包签名；`MODELVAULT_SIGNER_THUMBPRINT`（证书 SHA1 指纹）在构建期注入 Rust 主程序，应用内更新下载复用与安装前强制「签名有效 + 指纹一致」。未配置证书时构建继续并告警，应用内更新退化为仅 SHA256 校验
- **定时依赖审计**：每周一 04:00 UTC 对 lockfile 执行运行时依赖漏洞巡检（`npm audit` + `cargo audit`，免安装依赖）
- 发布与回滚细节见 [发布与回滚说明](docs/release-and-rollback.md)

## 安全要点

- Tauri 2 权限最小化：`src-tauri/capabilities/main.json` 仅授予主窗口事件监听与标题栏窗口控制权限；对话框/剪贴板/单实例均由 Rust 侧调用，前端无原生 fs/shell/http 插件权限
- `mvimg://`（Windows 映射为 `http://mvimg.localhost`）仅允许访问当前模型根目录内文件（realpath 归属校验，越界返回 403）；`civimg://` 远程代理仅放行 Civitai 官方 CDN 域名白名单（https 强制，防 SSRF）
- 渲染层权限请求一律拒绝（`on_permission_request`），导航仅允许应用自身来源；外部链接仅 https 且命中域名白名单（github.com / civitai.com / civitai.red）才经系统浏览器打开；生产 CSP 禁止内联脚本与内联样式
- 模型删除移入系统回收站（非永久删除）；扫描根目录白名单校验；删除/移动/禁用/跨库传输等破坏性操作统一按 realpath 校验归属，库内 junction 指向库外时拒绝；封面导入有图片魔数校验与大小预检；move 模式拖拽导入经原生来源确认框
- `civimg://` 回源 FIFO 队列限容（超限快速失败且不记负缓存），Range 透传白名单要求至少一侧非空；渲染可控字符串写日志前统一净化；诊断包可选脱敏导出（模型库路径、用户目录与用户名替换为占位符）
- 应用内更新强制 SHA256 校验；配置发布者证书指纹后，下载复用与安装前还校验 Authenticode（Valid + 指纹一致），失败即拒绝执行
- 开发类快捷键（DevTools/刷新）在生产环境禁用；发布构建关闭 WebView2 DevTools 与浏览器默认快捷键

## 交付文档

- [Tauri 2 架构说明](docs/architecture.md)
- [用户数据兼容说明](docs/data-compatibility.md)
- [发布与回滚说明](docs/release-and-rollback.md)
- [Electron 依赖清理清单](docs/electron-cleanup.md)
- [正式发布测试报告（0.9.0 存档）](docs/test-report.md)
