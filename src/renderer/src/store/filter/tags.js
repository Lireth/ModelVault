import { computed, isProxy, toRaw } from 'vue'
import { state } from '../state'
import { toast } from '../toast'
import { visibleModels } from './visibility'
import { zhCollator } from './collator'
import { MAX_VIEW_TAG_FILTERS } from '../../../../shared/app-enums'

/**
 * 标签计数与分类计数派生（O6 自 filter.js 拆出）：
 * 全库/可见口径的自由标签池与侧栏分类计数，以及标签筛选切换动作。
 */

/**
 * 切换单个标签的选中态（多标签为 AND 语义，F6 标签云与结果栏共用）。
 * 数组整体替换保持 shallowReactive 的数组级响应约定。
 * 上限与智能视图 schema 同源（MAX_VIEW_TAG_FILTERS）：当前筛选总能存成视图。
 * @param {string} tag 标签
 */
export function toggleTagFilter(tag) {
  if (
    !state.tagFilters.includes(tag) &&
    state.tagFilters.length >= MAX_VIEW_TAG_FILTERS
  ) {
    toast('warn', `最多同时筛选 ${MAX_VIEW_TAG_FILTERS} 个标签`)
    return
  }
  state.tagFilters = state.tagFilters.includes(tag)
    ? state.tagFilters.filter((t) => t !== tag)
    : [...state.tagFilters, tag]
}

/**
 * 模型数组的元素级依赖订阅（PERF-COUNTS）：
 * 逐元素 for-of 会经代理逐个读取下标（万级库实测约 3.7ms/次），而计数的
 * 响应式部分只需在「元素被整体替换」时失效。数组 includes/indexOf 在
 * @vue/reactivity 的 arrayInstrumentations 中先对原始数组登记数组迭代依赖
 * （ARRAY_ITERATE_KEY）再扫描，下标赋值（state.models[i] = …）正好触发该
 * 依赖——因此用一个永不入库的哨兵登记一次依赖即可，计数本身改在 toRaw
 * 快照上遍历，避免代理 get 成为主成本。
 */
const ARRAY_TRACK_PROBE = Symbol('modelvault.arrayTrackProbe')

/**
 * 登记「模型数组元素变更」依赖（见 ARRAY_TRACK_PROBE 注释）。
 * 返回值恒为 false（哨兵不在列表内），仅取登记副作用。
 * @param {any[]} models 模型数组（响应式代理；哨兵为 Symbol，故收窄为 any[]）
 */
function trackModelArray(models) {
  models.includes(ARRAY_TRACK_PROBE)
}

/**
 * 标签计数结果缓存（PERF-COUNTS）：
 * 元素整体替换（备注/参数/别名/基底回填等保存）会让数组级依赖失效，使
 * tagCounts → visibleTagCounts → visibleTags 整条链重算并重排标签池，尽管
 * 绝大多数保存并未改动标签。这里以「各模型 tags 数组引用」为判据：引用
 * 序列与上次一致时直接复用同一个 Map 实例（下游 computed 因值未变不再
 * 传播），仅在标签真正变化时重建。
 * 判据与项目既有的不可变约定同源：标签变更必走元素整体替换并携带新数组
 * （writeModelTags/applyMetaUpdates 都以主进程返回的新数组赋值），原位
 * push 既不触发响应更新、也不在本约定内。
 */
/** @type {any[]} 上次计算时各模型的 tags 引用（按 models 下标对齐） */
let tagEntryRefs = []
/** @type {Map<string, number>|null} 上次计算的计数结果 */
let tagCountsCache = null

/**
 * 当前模型的 tags 引用序列是否与上次计算一致（长度 + 逐项引用）。
 * 入参为 toRaw 快照：直接读原始元素属性，零代理开销。
 * @param {Array<Record<string, any>>} models 原始模型数组
 * @returns {boolean} 一致返回 true（可复用上次结果）
 */
function sameTagEntries(models) {
  if (models.length !== tagEntryRefs.length) return false
  for (let i = 0; i < models.length; i++) {
    if (models[i]?.tags !== tagEntryRefs[i]) return false
  }
  return true
}

/**
 * 全库自由标签使用计数（F4 标签管理面板数据源）：标签 -> 使用模型数。
 */
export const tagCounts = computed(() => {
  /** @type {Array<Record<string, any>>} */
  const models = state.models
  trackModelArray(models)
  /** @type {Array<Record<string, any>>} */
  const raw = toRaw(models)
  if (tagCountsCache && sameTagEntries(raw)) return tagCountsCache
  const counts = new Map()
  const refs = new Array(raw.length)
  for (let i = 0; i < raw.length; i++) {
    const m = raw[i]
    const tags = m?.tags
    refs[i] = tags
    if (!Array.isArray(tags)) continue
    for (const t of tags) {
      counts.set(t, (counts.get(t) || 0) + 1)
    }
  }
  tagEntryRefs = refs
  tagCountsCache = counts
  return counts
})

/**
 * 全库自由标签池（F-5）：按使用次数降序（同频按中文名稳定排序），不截断——
 * 标签管理（重命名/合并/移除）与可检索选择器的完整数据源；标签由详情页
 * 编辑器维护，随元数据即时落盘。筛选下拉的默认快选展示由消费方自行限制，
 * 避免把「库内标签存在但不可管理/不可检索」的状态固化在数据层。
 * O-4：先物化 [标签, 计数] 数组再排序——原实现在比较器内两次 tagCounts.get()
 * 查表，全库标签量级下把 Map 查找乘进比较次数。
 */
export const allTags = computed(() =>
  [...tagCounts.value.entries()]
    .sort((a, b) => b[1] - a[1] || zhCollator.compare(a[0], b[0]))
    .map(([tag]) => tag),
)

/**
 * 当前可见模型的自由标签计数/标签池（OPT-03）：隐藏 NSFW 后筛选下拉不得
 * 出现「只属于隐藏模型、选中必为空」的标签。标签管理面板仍使用全库
 * tagCounts/allTags（需要能管理隐藏模型的标签）。
 */
const visibleTagCounts = computed(() => {
  // 关闭隐藏开关时与全库计数完全一致，直接复用，避免多一遍 O(n)
  if (state.settings?.hideNsfwModels !== true) return tagCounts.value
  const counts = new Map()
  for (const m of visibleModels.value) {
    for (const t of m.tags || []) {
      counts.set(t, (counts.get(t) || 0) + 1)
    }
  }
  return counts
})

/** 当前可见标签池（排序口径与 allTags 一致，不截断；快选/检索由消费方处理） */
export const visibleTags = computed(() =>
  [...visibleTagCounts.value.entries()]
    .sort((a, b) => b[1] - a[1] || zhCollator.compare(a[0], b[0]))
    .map(([tag]) => tag),
)

/**
 * 各分类的数量（可见模型口径，OPT-03）：隐藏 NSFW 后侧栏计数与列表命中
 * 范围一致。收藏/搜索条件不参与（切分类时计数保持稳定，避免数字闪烁）。
 *
 * PERF-COUNTS：与 tagCounts 同一思路——以「可见列表引用 + 逐项 type」为
 * 判据复用上一次结果对象。关闭隐藏 NSFW 时 visibleModels 直接返回
 * state.models 引用，元素替换不会改变该引用，仅 type 变化（重扫换身）才
 * 重建；开启隐藏时 visibleModels 每次都是新数组，判据立即失配、行为与
 * 旧实现一致，不额外增加开销。
 */
/** 上次计算时的可见列表引用 */
/** @type {any[]|null} */
let typeListRef = null
/** @type {any[]} 上次计算时各模型的 type（按列表下标对齐） */
let typeEntryValues = []
/** @type {({ all: number } & Record<string, number>)|null} */
let typeCountsCache = null

/**
 * 可见列表与逐项 type 是否与上次计算一致（type 比对在 toRaw 快照上进行）
 * @param {any[]} list 当前可见模型列表（可能是响应式代理或过滤出的新数组）
 * @param {any[]} raw 该列表的原始数组（toRaw）
 * @returns {boolean} 一致返回 true（可复用上次结果）
 */
function sameTypeEntries(list, raw) {
  if (list !== typeListRef || raw.length !== typeEntryValues.length) {
    return false
  }
  for (let i = 0; i < raw.length; i++) {
    if (raw[i]?.type !== typeEntryValues[i]) return false
  }
  return true
}

export const typeCounts = computed(() => {
  const list = visibleModels.value
  // 关闭隐藏 NSFW 时 visibleModels 直接返回 state.models（代理），需要自行
  // 登记元素级依赖；开启隐藏时它每次产出新数组，依赖已由其自身建立
  if (isProxy(list)) trackModelArray(list)
  const raw = /** @type {any[]} */ (toRaw(list))
  if (typeCountsCache && sameTypeEntries(list, raw)) return typeCountsCache
  /** @type {{ all: number } & Record<string, number>} */
  const counts = { all: 0 }
  /** @type {any[]} */
  const types = new Array(raw.length)
  for (let i = 0; i < raw.length; i++) {
    const type = raw[i].type
    types[i] = type
    counts.all += 1
    counts[type] = (counts[type] || 0) + 1
  }
  typeListRef = list
  typeEntryValues = types
  typeCountsCache = counts
  return counts
})
