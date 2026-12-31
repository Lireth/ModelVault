/**
 * 应用默认设置（A-12 主/渲染单一来源）：
 * 主进程 store-settings 规范化与渲染层初始 state 共用同一默认值，
 * 新增设置项只需改这一处。纯数据模块。
 */
import { MODEL_EXTENSION_NAMES } from './model-extensions'
import { AUTO_WARMUP_CONCURRENCY, MAX_WARMUP_CONCURRENCY } from './app-enums'

export const DEFAULT_SETTINGS = Object.freeze({
  modelsFolder: '',
  modelsFolders: [],
  autoScan: true,
  excludeDirs: [],
  // 主题：dark / light / system（跟随系统亮暗，渲染层解析为有效主题后应用）。
  // 默认跟随系统：首次打开未设置文件夹、文件夹路径丢失/损坏等重置状态下
  // 库设置均回退到此默认值，避免在系统为浅色时突兀地以深色启动。
  theme: 'system',
  // 界面语言（F5 中英双语）：zh-CN 简体中文（默认，与既有界面逐字一致）/
  // en-US English。随库设置保存在 .modelvault/settings.json，切换后由渲染层
  // 应用（主进程仅负责规范化与持久化）。
  language: 'zh-CN',
  // 强调色：预设 key（渲染层 constants/accents.js）或 #rrggbb 自定义色
  accentColor: 'blue',
  cardSize: 'normal',
  // 首页视图模式：grid（网格卡片）/ list（紧凑列表）
  viewMode: 'grid',
  sortBy: 'name',
  sortAsc: true,
  scanExtensions: [...MODEL_EXTENSION_NAMES],
  showSize: true,
  showMtime: true,
  showParams: true,
  // Civitai 在线识别（详情页按文件哈希反查模型页并一键补全空缺信息）；
  // 仅用户点击识别/补全时发起网络请求，无后台流量
  civitaiEnabled: true,
  // 网络代理（O6，机器级设置：存放在引导层，不随模型文件夹迁移）：
  // system 跟随系统代理（默认，与既有无代理配置时的行为一致）/
  // direct 直连（绕过系统代理）/ manual 手动地址（proxyUrl）。
  // 作用于 Civitai 识别、示例图/视频代理、应用内更新下载等全部主进程网络栈
  proxyMode: 'system',
  // 手动代理地址（proxyMode=manual 时生效）：http(s):// 或 socks5://host:port
  proxyUrl: '',
  // 绘画工具目录（F2，机器级设置：WebUI/ComfyUI 的模型目录）：
  // 「发送到工具目录」按文件名扁平复制模型与同名 sidecar（只复制不移动），
  // 与代理同理随系统留存、不随模型库迁移
  toolDir: '',
  // NSFW 示例图模糊样式：清单页（网格/列表）中被标记 NSFW 的模型封面与
  // 示例图按所选样式模糊展示（红色 NSFW 标记不受影响）；详情页图片始终不模糊。
  // off 关闭 / blur 标准模糊 / heavy 重度模糊（高码，内容不可辨）
  nsfwBlur: 'blur',
  // 隐藏 NSFW 模型：开启后清单页（网格/列表）完全不显示被标记 NSFW 的模型
  // （标注覆盖层与模型自带标记均计入），详情页/搜索入口不可达
  hideNsfwModels: false,
  autoRescan: false,
  // 启动自动检查更新（O-3）：应用启动完成后延迟静默查询 GitHub Releases，
  // 仅在有新版本时经 app:updateAvailable 事件提示（无更新/失败均不打扰）
  autoCheckUpdate: true,
  // 后台哈希预热策略（O1）：candidates 仅对同尺寸模型计算（默认，最省磁盘）；
  // full 全库预热；off 关闭后台预热（详情页/识别仍可按需计算）
  hashWarmup: 'candidates',
  // 哈希预热并发数（OPT-3/OP-B）：同时计算的文件数上限。0 = 自动（默认）——
  // 按目标文件所在盘的随机读延迟探测磁盘介质（SSD/NVMe → 4、SATA SSD → 2、
  // 机械盘/探测失败 → 1 串行），每盘符缓存一次；1 = 串行（机械硬盘/移动硬盘
  // 的手动保守档，避免多路大文件读盘争抢 I/O）；2-4 手动档
  hashWarmupConcurrency: AUTO_WARMUP_CONCURRENCY,
  // 自动定期元数据备份（OPT-07）：每日对当前库做一次「仅标注」备份写入
  // .modelvault/backups/（KB 级小文件，滚动保留最近 5 份），误删库/磁盘
  // 故障时有最近的标注兜底可恢复；关闭后仍可手动导出
  autoBackup: true,
  // 智能视图（组合筛选收藏）：{id, name, search, typeFilter, subFilter,
  //   showFavoritesOnly, sortBy, sortAsc} 快照数组，侧栏一键切换
  savedViews: [],
  // 自定义全局快捷键（F4）：动作键 → 绑定文本（如 { focusSearch: 'Ctrl+K' }）。
  // 仅存与默认不同的覆盖项；解析/冲突校验见 shared/shortcuts.js，
  // 非法或与其它动作冲突的条目在规范化阶段丢弃并回退默认
  shortcutOverrides: Object.freeze({}),
})

/** 引导层设置键（随系统留存、不属于任何模型库），库层字段派生时排除 */
export const BOOTSTRAP_SETTING_KEYS = Object.freeze([
  'modelsFolder',
  'modelsFolders',
  // O6：网络代理是机器级配置（同一台电脑共用一套代理），库文件夹换机
  // 打开时不应继承原机器的代理端口——与引导层同样的「不随库走」语义
  'proxyMode',
  'proxyUrl',
  // F2：绘画工具目录同样是「这台电脑上的工具路径」，换机打开库不应继承
  'toolDir',
])

/**
 * 库层设置键清单（单一来源）：默认库设置与主进程规范化据此对齐。
 * 由 DEFAULT_SETTINGS 派生，新增设置项只需在上面的默认值中登记。
 */
export const LIBRARY_SETTING_KEYS = Object.freeze(
  Object.keys(DEFAULT_SETTINGS).filter(
    (key) => !BOOTSTRAP_SETTING_KEYS.includes(key),
  ),
)

/**
 * 设置页可编辑字段（单一来源）：表单初值、打开时填充、脏检测快照均由
 * 本清单驱动，新增字段只需在此登记，避免表单/填充/快照三处漏改。
 * - key：表单字段名（与 settings 同名时 source 省略）
 * - source：对应的 settings 字段（excludeText 为 excludeDirs 的文本镜像）
 * - kind：boolean / text / array / number / string
 * - defaultWhenMissing：boolean 字段缺省取值（true = 非 false 即开）
 * - fallback：缺失/非法字符串或数字的回退值
 * - min：number 字段合法下限
 * 未列入本清单的库字段（viewMode / sortAsc / autoCheckUpdate / savedViews）
 * 由其它入口维护，不属于设置页表单。
 * O6：proxyMode / proxyUrl 虽为引导层（机器级）字段，仍随本表单一起编辑
 * 与提交——保存时由主进程 updateSettings 按 BOOTSTRAP_SETTING_KEYS 分层落盘。
 */
export const SETTINGS_FORM_FIELDS = Object.freeze([
  { key: 'autoScan', kind: 'boolean', defaultWhenMissing: true },
  { key: 'autoRescan', kind: 'boolean', defaultWhenMissing: false },
  { key: 'excludeText', source: 'excludeDirs', kind: 'text' },
  { key: 'theme', kind: 'string', fallback: 'dark' },
  { key: 'language', kind: 'string', fallback: 'zh-CN' },
  { key: 'accentColor', kind: 'string', fallback: 'blue' },
  { key: 'cardSize', kind: 'string', fallback: 'normal' },
  { key: 'sortBy', kind: 'string', fallback: 'name' },
  { key: 'scanExtensions', kind: 'array' },
  { key: 'showSize', kind: 'boolean', defaultWhenMissing: true },
  { key: 'showMtime', kind: 'boolean', defaultWhenMissing: true },
  { key: 'showParams', kind: 'boolean', defaultWhenMissing: true },
  { key: 'civitaiEnabled', kind: 'boolean', defaultWhenMissing: true },
  { key: 'nsfwBlur', kind: 'string', fallback: 'blur' },
  { key: 'hideNsfwModels', kind: 'boolean', defaultWhenMissing: false },
  { key: 'hashWarmup', kind: 'string', fallback: 'candidates' },
  {
    key: 'hashWarmupConcurrency',
    kind: 'number',
    // 合法取值全集 = {0 自动} ∪ [1, MAX]；min 取 0（自动档哨兵）
    min: AUTO_WARMUP_CONCURRENCY,
    max: MAX_WARMUP_CONCURRENCY,
    fallback: DEFAULT_SETTINGS.hashWarmupConcurrency,
  },
  { key: 'autoBackup', kind: 'boolean', defaultWhenMissing: true },
  // O6 网络代理：mode 为三段枚举（system/direct/manual），地址仅在 manual 生效；
  // 保存后主进程立即 session.setProxy 生效（无需重启）
  { key: 'proxyMode', kind: 'string', fallback: 'system' },
  { key: 'proxyUrl', kind: 'string', fallback: '' },
  // F2 绘画工具目录：路径由「选择目录」对话框写入（表单仅承载当前值）
  { key: 'toolDir', kind: 'string', fallback: '' },
])
