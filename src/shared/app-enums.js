/**
 * 排序方式与卡片尺寸枚举（A-12 主/渲染单一来源）：
 * 主进程设置校验用 key 集合，渲染层顶栏/设置页用展示定义。纯数据模块。
 */

/**
 * 排序方式展示定义。
 * directional: false 表示固定语义排序（收藏/高分恒在前），
 * 方向翻转会使语义反转，UI 据此禁用方向切换。
 */
export const SORT_OPTION_DEFS = [
  { key: 'name', label: '按名称' },
  { key: 'type', label: '按分类' },
  { key: 'size', label: '按大小' },
  { key: 'mtime', label: '按修改时间' },
  { key: 'added', label: '按添加时间' },
  { key: 'lastOpened', label: '最近使用' },
  { key: 'openCount', label: '按使用次数' },
  { key: 'favorite', label: '收藏优先', directional: false },
  { key: 'rating', label: '按评分', directional: false },
]

/** 合法排序 key 集合（主进程校验用） */
export const SORT_BY_KEYS = new Set(SORT_OPTION_DEFS.map((d) => d.key))

/** 卡片尺寸展示定义（min/gap 为渲染层网格参数，主进程仅校验 key） */
export const CARD_SIZE_DEFS = [
  { key: 'compact', label: '紧凑' },
  { key: 'normal', label: '标准' },
  { key: 'large', label: '宽松' },
]

/** 合法卡片尺寸 key 集合（主进程校验用） */
export const CARD_SIZE_KEYS = new Set(CARD_SIZE_DEFS.map((d) => d.key))

/** 首页视图模式：网格卡片 / 紧凑列表（A-12 单一来源，主进程校验用） */
export const VIEW_MODE_DEFS = [
  { key: 'grid', label: '网格' },
  { key: 'list', label: '列表' },
]

/** 合法视图模式 key 集合 */
export const VIEW_MODE_KEYS = new Set(VIEW_MODE_DEFS.map((d) => d.key))

/**
 * 后台哈希预热策略（O1/OP-C 单一来源：主进程校验与设置页展示共用）：
 * - candidates：同尺寸组内先按头尾快指纹筛选，仅对指纹相同的候选组计算
 *   全量 SHA256（内容相同的文件必然同大小、指纹必然相同）；
 * - full：全库缺失哈希都计算（旧行为，识别预加速）；
 * - off：后台不预热，仅详情页/识别按需计算。
 */
export const HASH_WARMUP_DEFS = [
  { key: 'candidates', label: '仅重复候选' },
  { key: 'full', label: '全库' },
  { key: 'off', label: '关闭' },
]

/** 合法哈希预热策略 key 集合（主进程校验用） */
export const HASH_WARMUP_KEYS = new Set(HASH_WARMUP_DEFS.map((d) => d.key))

/**
 * Civitai 未收录负缓存静默期（OP-D）：同哈希识别 404（模型未被 Civitai
 * 收录）后，静默期内识别链路跳过网络反查——全库批量识别对自训/其他来源
 * 的模型零请求（此前每轮重付 1.2s 节流 + API 往返）。详情页手动识别
 * force 绕过缓存取最新结果；模型被作者上架后最迟次日批量识别恢复。
 * 取 24h 与哈希失败负缓存的退避封顶一致。
 */
export const CIVITAI_MISS_TTL_MS = 24 * 60 * 60 * 1000

/**
 * 单次批量标注/标签 IPC 的条目上限（C1 单一来源）：
 * main 的 payload schema 与渲染层的分块大小共用此值。5000 条 × 典型绝对
 * 路径（约 200B）≈ 1MB 载荷，兼顾万级批量与主进程结构化克隆开销；超过
 * 上限由渲染层按此值分块，不截断、不丢项。
 */
export const MAX_BATCH_META_IDS = 5000

/**
 * 单次拖拽导入的文件路径上限（F-4 单一来源）：
 * 渲染层按此值截断并提示，主进程 payload schema 使用同一上限拒绝超量输入。
 * 500 条 × 典型绝对路径（约 200B）≈ 100KB，远低于批量标注载荷；
 * 拖入整文件夹通常为数十个模型，上限只用于防御异常输入。
 */
export const MAX_IMPORT_PATHS = 500

/**
 * NSFW 示例图模糊样式（A-12 单一来源：主进程校验与设置页分段选择共用）：
 * - off：不模糊，仅显示红色 NSFW 标记；
 * - blur：标准模糊（默认，与旧版开启时一致）；
 * - heavy：重度模糊（高码），加重模糊强度使内容不可辨。
 */
export const NSFW_BLUR_DEFS = [
  { key: 'off', label: '关闭' },
  { key: 'blur', label: '模糊' },
  { key: 'heavy', label: '高码' },
]

/** 合法 NSFW 模糊样式 key 集合（主进程校验用） */
export const NSFW_BLUR_KEYS = new Set(NSFW_BLUR_DEFS.map((d) => d.key))

/**
 * 哈希预热并发数选项（OPT-3/OP-B；A-12 单一来源）：设置页分段选择与
 * 主进程 normalize（store-settings 收口）共用同一清单。
 * - 0 = 自动（默认）：drain 启动时按目标文件所在盘的随机读延迟探测磁盘
 *   介质（SSD/NVMe → 4、SATA SSD → 2、机械盘/探测失败 → 1），每盘符缓存；
 * - 1 = 串行：机械硬盘/移动硬盘的保守手动档；
 * - 2-4：手动档，上限 4——并发收益受磁盘随机读限制，更高并发只放大
 *   内存与句柄占用。
 */
export const AUTO_WARMUP_CONCURRENCY = 0
export const WARMUP_CONCURRENCY_OPTIONS = [
  { key: AUTO_WARMUP_CONCURRENCY, label: '自动' },
  { key: 1, label: '串行' },
  { key: 2, label: '2' },
  { key: 3, label: '3' },
  { key: 4, label: '4' },
]

/**
 * 手动档合法区间（由选项派生，避免多处硬编码 1/4）。
 * 注意 MIN 只约束手动档：0（自动）由 AUTO_WARMUP_CONCURRENCY 哨兵表达，
 * 合法取值全集 = {0} ∪ [MIN, MAX]。
 */
export const MIN_WARMUP_CONCURRENCY = Math.min(
  ...WARMUP_CONCURRENCY_OPTIONS.filter(
    (o) => o.key !== AUTO_WARMUP_CONCURRENCY,
  ).map((o) => o.key),
)
export const MAX_WARMUP_CONCURRENCY = Math.max(
  ...WARMUP_CONCURRENCY_OPTIONS.map((o) => o.key),
)

/**
 * 模型自由标签上限（F-5 单一来源）：主进程规范化、IPC 前置校验与
 * 渲染层编辑器共用，避免三端各自维护 20/32 两份魔数。
 */
export const MAX_TAGS = 20
/** 单个标签文本长度上限（trim 后截断） */
export const MAX_TAG_LEN = 32

/** 智能视图数量与名称长度上限（主进程规范化与渲染层前置校验共用） */
export const MAX_SAVED_VIEWS = 20
export const MAX_SAVED_VIEW_NAME = 30

/**
 * 自由标签筛选数量上限（同时约束「智能视图保存」与「当前筛选」，单一来源）：
 * 两处同值是有意为之——保证当前生效的多标签筛选永远能存成智能视图。
 * 主进程 schema（settings:savedViews.tagFilters）与渲染层切换入口共用。
 */
export const MAX_VIEW_TAG_FILTERS = 20

/** 单次导入 Civitai 示例图数量上限（schema、handler 与详情页文案共用） */
export const MAX_IMPORT_IMAGES = 20

/**
 * 模型库路径长度上限（#165 单一来源）：settings:update 的 payload schema
 * 与引导设置规范化（store-settings-normalize）共用同一值——此前 schema
 * 放行 1000 而规范化过滤 500，深层库路径保存后从白名单静默消失，后续
 * 扫描/局部扫描被 isRegisteredLibrary 拒绝。
 */
export const MAX_LIBRARY_PATH_LENGTH = 1000

/**
 * 网络代理模式（O6 单一来源）：看齐 Electron session.setProxy 的三种口径——
 * system 跟随系统代理（默认，net.fetch 原生行为）/ direct 直连（显式绕过
 * 系统代理）/ manual 手动指定（使用 settings.proxyUrl）。
 * 代理属机器级设置，存放在引导层（不随模型文件夹迁移）。
 */
export const PROXY_MODE_KEYS = new Set(['system', 'direct', 'manual'])

/** 手动代理地址长度上限（schema 与规范化共用） */
export const MAX_PROXY_URL_LEN = 200
