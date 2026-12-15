import { reactive, ref, shallowReactive, toRaw } from 'vue'
// A-12 枚举/默认值单一来源（src/shared，渲染层经三级相对路径导入）：
// 分类标签/排序/卡片尺寸/扫描扩展名/默认设置与主进程共用同一份纯数据定义
import {
  SUB_CATEGORY_DEFS,
  LORA_TAG_DEFS,
  CHECKPOINT_TAG_DEFS,
  BASE_FAMILIES,
} from '../../../shared/model-categories'
import {
  SORT_OPTION_DEFS,
  CARD_SIZE_DEFS,
  HASH_WARMUP_DEFS,
  NSFW_BLUR_DEFS,
  WARMUP_CONCURRENCY_OPTIONS as SHARED_WARMUP_CONCURRENCY,
} from '../../../shared/app-enums'
import { MODEL_EXTENSIONS as SHARED_SCAN_EXTS } from '../../../shared/model-extensions'
import { DEFAULT_SETTINGS } from '../../../shared/defaults'

/**
 * 全局响应式状态与静态常量（A-04 自 appStore.js 拆出的叶子模块）。
 * state 为全应用唯一 reactive 单例，其余 store 子模块均从此导入，
 * 经 appStore.js 门面对外保持原有导出路径不变。
 */

/**
 * 模型类型定义：key 与主进程 scanner.js 分类结果一致，
 * 数组顺序即侧栏展示顺序（固定排列）。
 * color 为 CSS 变量引用（inline style 原生支持 var()），取值单一来源于
 * main.css 的 --type-* 系列，消除双端 hex 重复定义。
 */
export const MODEL_TYPES = [
  {
    key: 'checkpoint',
    label: 'Checkpoint/大模型',
    color: 'var(--type-checkpoint)',
  },
  {
    key: 'text_encoder',
    label: 'TextEncoders/文本编码器',
    color: 'var(--type-text_encoder)',
  },
  { key: 'vae', label: 'VAE/变分自编码器', color: 'var(--type-vae)' },
  { key: 'lora', label: 'LoRA', color: 'var(--type-lora)' },
  { key: 'other', label: '其他模型', color: 'var(--type-other)' },
]

/**
 * 「其他模型」的二级分类标签（A-12 单一来源 shared/model-categories.js，
 * 主进程校验与渲染展示共用同一定义）——模块内私有别名，供下方
 * SUB_MAP 构建，无门面导出（渲染层展示经 shared 契约或 LORA_TAGS）。
 */
const SUB_CATEGORIES = SUB_CATEGORY_DEFS

/** LoRA 模型的分类标签 */
export const LORA_TAGS = LORA_TAG_DEFS

/** Checkpoint 模型的自动分类标签（无需手动标注；模块内私有，供 tagsForType 使用） */
const CHECKPOINT_TAGS = CHECKPOINT_TAG_DEFS

/** 基底模型家族选项（F-2 基底筛选；A-12 单一来源 shared/model-categories.js） */
export const BASE_MODEL_FAMILIES = BASE_FAMILIES

/**
 * 排序方式选项（A-12 单一来源 shared/app-enums.js）：顶栏与设置页共用。
 * directional: false 表示固定语义排序（收藏/高分恒在前），方向翻转语义反转，
 * UI 据此禁用方向切换（O1）。
 */
export const SORT_OPTIONS = SORT_OPTION_DEFS

const SORT_MAP = Object.fromEntries(SORT_OPTIONS.map((o) => [o.key, o]))

/**
 * 当前排序方式是否支持方向切换（收藏优先/按评分为固定语义排序，不支持，O1）
 * @param {string} sortBy 排序方式 key
 */
export function sortDirectional(sortBy) {
  return SORT_MAP[sortBy]?.directional !== false
}

/**
 * 卡片尺寸档位的网格参数（最小列宽/间距）。
 * min/gap 须与 main.css 的 .model-grid 相关约定保持视觉一致（纯约定，无编译期校验）。
 */
export const CARD_SIZE_PRESETS = {
  compact: { min: 150, gap: 10 },
  normal: { min: 190, gap: 14 },
  large: { min: 240, gap: 18 },
}

/** 卡片尺寸档位选项（设置页展示用；A-12 单一来源 shared/app-enums.js） */
export const CARD_SIZE_OPTIONS = CARD_SIZE_DEFS

/** 可勾选的扫描文件类型选项（A-12 单一来源 shared/model-extensions.js） */
export const SCAN_EXTENSION_OPTIONS = SHARED_SCAN_EXTS

/** 后台哈希预热策略选项（O1 单一来源 shared/app-enums.js） */
export const HASH_WARMUP_OPTIONS = HASH_WARMUP_DEFS

/** NSFW 示例图模糊样式选项（A-12 单一来源 shared/app-enums.js） */
export const NSFW_BLUR_OPTIONS = NSFW_BLUR_DEFS

/** 哈希预热并发数选项（OPT-3；A-12 单一来源 shared/app-enums.js） */
export const WARMUP_CONCURRENCY_OPTIONS = SHARED_WARMUP_CONCURRENCY

/** 分类标签 key→显示信息映射（搜索域构建复用） */
export const SUB_MAP = Object.fromEntries(
  [...SUB_CATEGORIES, ...LORA_TAGS, ...CHECKPOINT_TAGS].map((t) => [t.key, t]),
)
const TYPE_MAP = Object.fromEntries(MODEL_TYPES.map((t) => [t.key, t]))

/**
 * 按模型类型返回可用的分类标签列表（无标签的类型返回 null）
 * @param {string} type 模型类型 key
 */
export function tagsForType(type) {
  if (type === 'lora') return LORA_TAGS
  if (type === 'checkpoint') return CHECKPOINT_TAGS
  if (type === 'other') return SUB_CATEGORIES
  return null
}

/**
 * 获取类型显示信息
 * @param {string} key 模型类型 key
 */
export function typeInfo(key) {
  // TYPE_MAP 恒含 other 兜底键（MODEL_TYPES 固定排列），返回必为非空对象
  return /** @type {{ key: string, label: string, color: string }} */ (
    TYPE_MAP[key] || TYPE_MAP.other
  )
}

/**
 * 获取二级分类标签显示信息
 * @param {string} key 分类标签 key
 */
export function subCategoryInfo(key) {
  return SUB_MAP[key] || null
}

/**
 * 默认应用设置（A-12 单一来源 shared/defaults.js，与主进程同一定义；
 * 返回可变副本，scanExtensions 复制避免污染冻结常量）
 * @returns {Record<string, any>} 可变的默认设置对象
 */
export function defaultSettings() {
  return {
    ...DEFAULT_SETTINGS,
    scanExtensions: [...DEFAULT_SETTINGS.scanExtensions],
    savedViews: [...DEFAULT_SETTINGS.savedViews],
  }
}

/**
 * 全局响应式状态单例（O3 性能改造）：
 * 顶层用 shallowReactive——数千模型的 models 数组元素不再深度代理，
 * 大库下消除多层 Proxy 读取链与代理内存开销（项目更新模式本就是
 * 「整体替换元素/数组」，深度代理并无必要）。
 * 有嵌套变异的小集合（multiSelect.ids 的 push/splice、toasts、confirm
 * 的逐字段赋值、settings 的深层字段写入如主题/卡片尺寸实时预览）
 * 显式包 reactive 维持深响应——它们体量小，代理成本可忽略。
 * models 的更新约定（必须遵守，否则浅响应下不触发界面更新）：
 * - 数组级：replaceModels(nextArray)（整体替换；助手会包一层 shallowReactive，
 *   直接 `state.models = X` 落入的是原始数组，后续元素级操作将失去响应性）
 * - 元素级：state.models[i] = { ...old, patch }（第一层索引赋值——models 数组
 *   本身是 shallowReactive 代理，索引赋值可触发；元素对象保持原始引用零代理开销）
 * - 禁止：splice/push/sort 等原位变异与 Object.assign(元素, …)（数组代理可拦截
 *   索引赋值，但元素为原始对象，就地改字段不会触发任何依赖）
 */
export const state = shallowReactive({
  folder: '',
  // 启动加载中（B8）：initApp 异步恢复上次的模型库期间为 true，
  // 防止「开始使用」引导页对已配置过文件夹的用户闪现
  booting: true,
  scanning: false,
  // F1：基于本地索引秒开后的后台校验（不显示全屏扫描遮罩，
  // 但参与切库/互斥判断，校验完成后整体替换列表）
  backgroundScanning: false,
  // F2：外部模型导入在途（按钮禁用/提示）
  importing: false,
  // OPT-02：导入任务进度快照（{done,total,bytes,totalBytes,fileName,canceled}），
  // 由主进程 models:importProgress 事件整体替换；null = 无进行中导入
  importProgress:
    /** @type {{ done: number, total: number, bytes: number, totalBytes: number, fileName?: string, canceled?: boolean, canceling?: boolean } | null} */
    (null),
  // P3-1：备份导出/恢复条目级进度快照（{stage:'export'|'restore',done,total}），
  // 由主进程 models:backupProgress 事件整体替换；null = 无进行中备份操作
  backupProgress:
    /** @type {{ stage: string, done: number, total: number, finished?: boolean } | null} */
    (null),
  // 局部增量扫描在途（B-01）：与全量 scanning 分离，不显示全屏扫描遮罩，
  // 但同样参与「切库/再次扫描」的互斥判断，避免旧根结果合并进新库。
  partialScanning: false,
  scanError: '',
  // 库路径失效/离线态（F1-offline）：当前激活库目录不可用（被移动/重命名、
  // 盘符未挂载、网络盘断开）。true 时界面进入离线形态——有缓存模型时 App.vue
  // 顶部离线横幅，空库时 LibraryStates 全屏离线页；与 scanError 互斥
  // （离线语义更明确，展示优先级更高）。扫描成功或重新定位后清除
  folderMissing: false,
  // 失效库根目录清单（小写路径数组，整体替换赋值）：
  // 启动时由 loadStore 的 rootStatuses 回填，扫描成功/切换失效库时增删；
  // 侧栏库列表据此对失效条目灰显标记
  missingRoots: /** @type {string[]} */ ([]),
  progress: { dirs: 0, found: 0, current: '' }, // 每次整体替换，无需深响应
  // { count, durationMs }
  lastScan: /** @type {{ count: number, durationMs: number } | null} */ (null),
  models: /** @type {Array<Record<string, any>>} */ (shallowReactive([])),
  // SCAN-DELTA 列表快照代际：与主进程列表快照注册表配对的握手凭证。
  // { root, gen } = 当前列表对应主进程某次全量下发（loadStore/openLibrary/
  // scan 全量响应的 snap 字段）；null = 无有效快照（扫描请求将走全量下发）。
  // 全量应用后赋值，replaceModels 默认复位（全量应用方在调用后重新记账），
  // 增量应用（applyModelDelta）不改变代际——主进程注册表同步更新，两侧一致
  listSnap: /** @type {{ root: string, gen: number } | null} */ (null),
  // 筛选 / 排序（平铺字段始终为活动视图的镜像，B-02）
  viewMode: 'grid', // 首页视图模式：grid（网格卡片）/ list（紧凑列表）
  typeFilter: 'all',
  subFilter: '', // LoRA 分类筛选（仅 typeFilter 为 lora 时生效）
  // 基底模型家族筛选（F-2，key 为 shared BASE_FAMILIES 之一，'' 为全部）：
  // 命中 normalizeBaseModel(m.baseModel)；typeFilter 切换时随 subFilter 一并清空
  baseFilter: '',
  // 自由标签筛选（F-5/FEAT-01）：命中 m.tags 同时包含数组内全部标签（AND）；
  // 空数组为全部。标签跨类型存在，不随主分类切换清空
  tagFilters: /** @type {string[]} */ ([]),
  showFavoritesOnly: false, // 仅显示收藏的模型
  // 仅显示重复模型（FEAT-1）：文件 SHA256 完全一致（与其他模型互为副本）。
  // 哈希由后台预热渐进就绪，开启前以「重复」筛选入口上的计数为准
  showDuplicatesOnly: false,
  // 仅显示疑似损坏模型（FEAT-01）：装饰阶段判定 0 字节/头部不可解析/
  // 数据区截断的模型；与搜索语法 broken:yes 同语义
  showSuspectOnly: false,
  search: '',
  sortBy: 'name', // name | type | size | mtime | favorite | rating
  sortAsc: true, // 排序方向：true 升序 / false 降序（收藏优先/按评分为固定语义排序，忽略方向，O1）
  // 详情
  selectedId: /** @type {string | null} */ (null),
  detailDirty: false, // 详情页表单有未保存的修改（由 ModelDetail 同步，切换/关闭前确认）
  // 后台哈希预热进度（Civitai 识别加速）：事件推送整体替换快照，无需深响应。
  // 形状与主进程 hash-warmup 的进度事件一致
  warmup: {
    active: false,
    id: '',
    percent: 0,
    hashedBytes: 0,
    totalBytes: 0,
    done: 0,
    remaining: 0,
  },
  // 多选批量操作（E4/E6）：ids 为选中模型 id 数组；busy 表示批量 IPC
  // 批量提交进行中（B6），期间按钮禁用、防连点重复提交；
  // progress 为长耗时批量操作（批量识别/取示例图）的逐个进度文案，空串回退「处理中…」；
  // cancelRequested 为用户请求取消当前串行批量（Esc 触发），串行循环每轮检查后
  // 提前收尾；所有批量操作（含不响应取消的并发型）结束时在 finally 统一复位，
  // 保证标志位生命周期与批量执行严格重合（A3：防跨批量泄漏）
  multiSelect: reactive({
    active: false,
    ids: /** @type {string[]} */ ([]),
    busy: false,
    progress: '',
    cancelRequested: false,
    // 最近一次批量操作的逐项失败明细（B20/F3）：{ op, at, items: [{id, name, error}] }，
    // 无失败为 null；整体替换语义（下一次批量结果覆盖，不叠加旧错误）
    failures:
      /** @type {{ op: string, at: number, items: Array<{ id: string, name: string, error: string }> } | null} */
      (null),
  }),
  // FEAT-9：全库 Civitai 批量识别队列（后台串行，跨视图存续，浮条全局可见）。
  // running 期间按钮禁用/浮条显示；total/done 为队列进度；ok 识别命中数、
  // notFound 未被 Civitai 收录数、filled 实际补全空缺标注数、failed 请求失败数；
  // current 为正在识别的模型名；cancelRequested 由 Esc/浮条按钮置位，
  // 串行循环每轮检查后提前收尾（已完成部分保留）
  civitaiQueue: reactive({
    running: false,
    total: 0,
    done: 0,
    ok: 0,
    notFound: 0,
    filled: 0,
    failed: 0,
    current: '',
    cancelRequested: false,
  }),
  // 设置（深响应：主题/卡片尺寸实时预览等就地改深层字段）
  settings: reactive(defaultSettings()),
  settingsOpen: false,
  // 库统计页（自设置页独立）：与设置页互斥，同占内容区
  statsOpen: false,
  // Toast
  toasts: /** @type {Array<{ id: number, type: string, text: string }>} */ (
    reactive([])
  ),
  // 自定义确认层（U4：confirmDialog 逐字段赋值，需深响应）
  confirm: reactive({
    visible: false,
    text: '',
    resolve:
      /** @type {((value: boolean | PromiseLike<boolean>) => void) | null} */
      (null),
  }),
})

/**
 * 后台哈希预热回填覆盖（O7）：
 * 预热完成事件以「模型 id → SHA256」写入独立响应式映射，不再逐模型整体替换
 * 对象——元素替换会让 filteredModels/typeCounts/tagCounts/duplicateGroups 等
 * 全量派生反复失效并重排，同时使搜索域 WeakMap 缓存随对象换身失效。
 * 消费方统一经 effectiveModelHash 读取「覆盖值优先、模型自带值兜底」。
 */
const hashOverrides = reactive(new Map())

/**
 * 覆盖映射变更版本号：供 O(n) 聚合路径一次性登记依赖。
 * 响应式映射的 `get(key)` 会为每个 key 单独登记依赖并经过集合读取拦截，
 * 全库遍历逐模型读取时这部分常数开销与模型数成正比；改为「登记版本号
 * 这一处依赖 + 裸映射读取」后，任意覆盖写入/删除/清空仍会使读取方失效，
 * 失效语义不变而逐模型开销消除。
 * 版本号必须由下方写入口原语递增——hashOverrides 为模块私有且只经这些
 * 原语变更，因此不存在绕过版本号的写入路径。
 */
const hashOverrideVersion = ref(0)

/**
 * 覆盖映射写入原语（模块内唯一写入口）：写入后递增版本号
 * @param {string} id
 * @param {string} hash
 */
function setHashOverrideEntry(id, hash) {
  hashOverrides.set(id, hash)
  hashOverrideVersion.value += 1
}

/**
 * 覆盖映射删除原语（模块内唯一删除入口）：实际删除时递增版本号
 * @param {string} id
 * @returns {boolean}
 */
function deleteHashOverrideEntry(id) {
  if (!hashOverrides.delete(id)) return false
  hashOverrideVersion.value += 1
  return true
}

/** 覆盖映射清空原语（模块内唯一清空入口）：确有内容时递增版本号 */
function clearHashOverrideEntries() {
  if (hashOverrides.size === 0) return
  hashOverrides.clear()
  hashOverrideVersion.value += 1
}

/**
 * 模型的有效文件哈希（覆盖优先，无覆盖回退模型自带值）
 * @param {Record<string, any>|null} [model] 模型对象
 */
export function effectiveModelHash(model) {
  if (!model) return ''
  return hashOverrides.get(model.id) || model.hash || ''
}

/**
 * 有效哈希的批量读取入口（O(n) 聚合专用）：
 * 一次性登记版本号依赖后返回裸映射读取函数，逐模型读取不再触发响应式
 * 集合读取拦截与按 key 依赖登记。取值口径与 effectiveModelHash 完全一致
 * （覆盖优先、无覆盖回退模型自带值），差异只在依赖登记方式。
 * @returns {(model: Record<string, any>|null|undefined) => string}
 */
export function effectiveModelHashBatchReader() {
  // 登记单一依赖：覆盖映射的任意变更都会使读取方失效
  void hashOverrideVersion.value
  const raw = toRaw(hashOverrides)
  return (model) => (model ? raw.get(model.id) || model.hash || '' : '')
}

/**
 * 写入一条哈希覆盖（调用方已确认 id 属于当前列表）
 * @param {string} id 模型绝对路径
 * @param {string} hash SHA256 哈希
 */
export function setHashOverride(id, hash) {
  if (typeof id !== 'string' || !id || typeof hash !== 'string' || !hash) return
  setHashOverrideEntry(id, hash)
}

/**
 * 清理哈希覆盖：不传 ids 清空全部（全量扫描/切库后扫描结果已携带权威哈希），
 * 传数组时仅清理指定模型（局部扫描返回的新对象自带最新哈希）。
 * @param {Iterable<string>|null} [ids]
 */
export function clearHashOverrides(ids = null) {
  if (!ids) {
    clearHashOverrideEntries()
    return
  }
  for (const id of ids) deleteHashOverrideEntry(id)
}

/**
 * 快捷标注覆盖（O7/P1-1）：收藏 / NSFW / 评分的即时标注走独立响应式映射，
 * 不再整体替换元素——元素替换会让 filteredModels/typeCounts/tagCounts/
 * duplicateGroups 等全量派生反复失效重排（大库下含 O(n log n) 排序），并使
 * 搜索域 WeakMap 缓存随对象换身失效。语义与 hashOverrides 一致：覆盖值 >
 * 模型自带值（扫描装饰 metaDisplayFields 烘焙的权威值兜底，持久化已由
 * IPC 落盘，重扫后覆盖与对象值自然一致）。写方统一经 setMetaOverride
 * 以主进程返回的三元组整体写入，杜绝元素路径与覆盖路径双源分歧。
 */
const metaOverrides = reactive(new Map())

/**
 * 写入一条快捷标注覆盖（三字段整体写入；调用方传入主进程规范化后的 meta）。
 * 仅当前列表内的 id 应写入（调用方负责 modelIndexOf 校验），列表外的
 * 陈旧条目由 replaceModels 统一剪枝。
 * @param {string} id 模型绝对路径
 * @param {{favorite?: boolean, nsfw?: boolean, rating?: number}} flags 标注三元组
 */
export function setMetaOverride(id, flags) {
  if (typeof id !== 'string' || !id || !flags) return
  metaOverrides.set(id, {
    favorite: flags.favorite === true,
    nsfw: flags.nsfw === true,
    rating: Number.isFinite(flags.rating) ? flags.rating : 0,
  })
}

/**
 * 模型的有效收藏态（覆盖优先，无覆盖回退模型自带值）
 * @param {Record<string, any>|null} [model] 模型对象
 */
export function effectiveFavorite(model) {
  if (!model) return false
  const o = metaOverrides.get(model.id)
  return o ? o.favorite === true : model.favorite === true
}

/**
 * 模型的有效 NSFW 标记（覆盖优先，无覆盖回退模型自带值）
 * @param {Record<string, any>|null} [model] 模型对象
 */
export function effectiveNsfw(model) {
  if (!model) return false
  const o = metaOverrides.get(model.id)
  return o ? o.nsfw === true : model.nsfw === true
}

/**
 * 模型的有效评分（0-5 整数；覆盖优先，无覆盖回退模型自带值）
 * @param {Record<string, any>|null} [model] 模型对象
 */
export function effectiveRating(model) {
  if (!model) return 0
  const o = metaOverrides.get(model.id)
  return o ? o.rating || 0 : model.rating || 0
}

/**
 * 清理快捷标注覆盖：不传 ids 清空全部（测试隔离/全量重扫收敛用），
 * 传数组时仅清理指定模型。
 * @param {Iterable<string>|null} [ids]
 */
export function clearMetaOverrides(ids = null) {
  if (!ids) {
    metaOverrides.clear()
    return
  }
  for (const id of ids) metaOverrides.delete(id)
}

/**
 * 模型 id → 数组下标索引（O2）：批量事件回填时避免每次 O(n) findIndex/重建 Map。
 * 仅在 models 数组引用变化时重建；元素级替换不改变 id 与下标，索引保持有效。
 */
/** @type {Array<Record<string, any>> | null} */
let indexedModelsRef = null
let modelIndexById = new Map()

/** 按当前 models 数组重建 id 索引 */
function rebuildModelIndex() {
  indexedModelsRef = state.models
  modelIndexById = new Map()
  for (let i = 0; i < state.models.length; i++) {
    const m = /** @type {Record<string, any>} */ (state.models[i])
    modelIndexById.set(m.id, i)
  }
}

/**
 * 确保索引与当前 models 数组引用一致。
 * 正常链路全部经 replaceModels；此处兜底直接赋值数组的旧调用方/测试，
 * 数组引用变化时惰性重建一次，元素级更新不会触发重建。
 */
function ensureModelIndex() {
  if (indexedModelsRef !== state.models) rebuildModelIndex()
}

/**
 * 查询模型在 state.models 中的下标（O(1)，未找到返回 undefined）。
 * @param {string} id 模型绝对路径
 * @returns {number|undefined}
 */
export function modelIndexOf(id) {
  ensureModelIndex()
  return modelIndexById.get(id)
}

/**
 * 模型库是否被在途任务占用（全量扫描 / 增量扫描 / 后台校验 / 外部导入 /
 * 多选批量操作 / Civitai 识别队列）。
 * 所有「切库、重扫、重新定位」入口共用同一判定，避免各处枚举漏项；
 * 需要区分具体原因时再读取对应标志位。
 * @returns {boolean}
 */
export function isLibraryBusy() {
  return (
    state.scanning ||
    state.partialScanning ||
    state.backgroundScanning ||
    state.importing ||
    state.multiSelect.busy ||
    state.civitaiQueue.running
  )
}

/**
 * 扫描类任务是否在途（全量 / 增量 / 后台校验）（#180）：
 * 文件级操作（删除/禁用/移动）的忙守卫——后台校验完成时会用枚举快照整体
 * 替换列表，交错的文件操作会被旧快照复活或让刷新被入口丢弃。不含
 * multiSelect/civitaiQueue：批量删除内部复用 deleteModel（持有 busy 自身），
 * 识别队列对陈旧目标自带跳过，均不构成快照竞态。
 * @returns {boolean}
 */
export function isScanBusy() {
  return state.scanning || state.partialScanning || state.backgroundScanning
}

/**
 * 整体替换模型列表（models 数组级更新的唯一入口）：
 * 传入数组包一层 shallowReactive 后整体赋值——数组代理负责拦截索引读写
 * 与遍历（元素级 `state.models[i] = {...}` 因此可触发更新），元素对象保持
 * 原始引用（零代理开销，O3 目标不变）。传入已是 shallowReactive 的数组时
 * 幂等（Vue 对已代理目标原样返回）。
 * 同时重建 id→下标索引，后续批量封面/哈希回填均走 O(1) 查找。
 * @param {Array<Record<string, any>>} list 新模型列表（原始数组或已代理数组）
 */
export function replaceModels(list) {
  state.models = shallowReactive(list)
  rebuildModelIndex()
  // 旧快照代际随整体替换作废（SCAN-DELTA）：全量应用方在调用后按响应
  // snap 重新记账；增量合并（partial-scan）与离线清空等路径按需恢复/保持 null。
  // 默认复位保证任何绕过记账的替换都不会携带过期代际（fail-safe）
  state.listSnap = null
  // 覆盖映射只对当前列表内 id 有意义：移除已不存在的条目，避免跨库切换
  // 携带旧库标注、删除模型的覆盖在重扫后复活
  for (const id of hashOverrides.keys()) {
    if (!modelIndexById.has(id)) deleteHashOverrideEntry(id)
  }
  for (const id of metaOverrides.keys()) {
    if (!modelIndexById.has(id)) metaOverrides.delete(id)
  }
  // 选区生命周期与列表生命周期挂钩：整体替换后剔除已不存在的 id——
  // 切库/重扫/删除不留指向旧库或已消失模型的幻影选区（与覆盖映射同口径）
  if (state.multiSelect.ids.length > 0) {
    state.multiSelect.ids = state.multiSelect.ids.filter((id) =>
      modelIndexById.has(id),
    )
  }
}

/**
 * 增量应用模型列表差量（SCAN-DELTA）：全量扫描的差量响应（主进程对
 * 上次下发快照的 upsert/remove）就地合并进当前列表——未变化模型对象
 * 保持引用稳定，搜索域 WeakMap 缓存与 PERF-SORT 排序缓存对新列表继续
 * 复用；列表级整体赋值一次，派生链（筛选/排序/计数）单次重算。
 * @param {{ upsert?: Array<Record<string, any>>, remove?: string[] }} delta
 *   主进程差量载荷（upsert 为瘦身后的最新装饰结果；remove 为已消失模型 id）
 * @returns {{ changed: boolean, upsertedIds: string[], removedIds: string[] }}
 *   changed=false 表示差量为空（未触碰列表，派生链零重算）；
 *   removedIds 仅含实际从列表移除的 id（详情页清理判定用）
 */
export function applyModelDelta(delta) {
  const upsert = Array.isArray(delta?.upsert) ? delta.upsert : []
  const remove = Array.isArray(delta?.remove) ? delta.remove : []
  /** @type {string[]} */
  const upsertedIds = []
  /** @type {string[]} */
  const removedIds = []
  if (upsert.length === 0 && remove.length === 0) {
    return { changed: false, upsertedIds, removedIds }
  }
  const removeSet = new Set(remove)
  const upsertById = new Map()
  for (const m of upsert) {
    if (m && typeof m.id === 'string') upsertById.set(m.id, m)
  }
  // 既有元素就地换身/剔除，保持原顺序：排序键未变的元素在新数组中的
  // 位置不变，filteredModels 的排序缓存（PERF-SORT 逐项 id/键快照比对）
  // 对未变化部分继续命中复用
  /** @type {Array<Record<string, any>>} */
  const next = []
  for (const m of state.models) {
    const id = m?.id
    if (removeSet.has(id)) {
      removedIds.push(id)
      continue
    }
    const updated = upsertById.get(id)
    if (updated !== undefined) {
      upsertById.delete(id)
      upsertedIds.push(id)
      next.push(updated)
    } else {
      next.push(m)
    }
  }
  // 新增模型追加尾部：展示顺序由 filteredModels 统一排序决定，基础数组
  // 顺序仅影响稳定排序的同键并列（全量扫描的目录序本就无展示语义）
  for (const [id, m] of upsertById) {
    upsertedIds.push(id)
    next.push(m)
  }
  state.models = shallowReactive(next)
  rebuildModelIndex()
  // 覆盖映射与选区剪枝（与 replaceModels 同口径，仅作用于本次移除的 id）
  for (const id of removeSet) {
    deleteHashOverrideEntry(id)
    metaOverrides.delete(id)
  }
  if (state.multiSelect.ids.length > 0) {
    state.multiSelect.ids = state.multiSelect.ids.filter((id) =>
      modelIndexById.has(id),
    )
  }
  return { changed: true, upsertedIds, removedIds }
}

/**
 * 就地整体替换应用设置（O3）：settings 的 reactive 包装不得被
 * `state.settings = X` 整体替换绕开（替换后为 raw 对象，深层字段
 * 赋值将失去响应）；统一经 Object.assign 就地合并，保持包装与
 * 响应式依赖不变。
 * @param {Record<string, any>} raw 新设置（通常为主进程规范化返回的完整设置）
 */
export function replaceSettings(raw) {
  Object.assign(state.settings, raw)
}
