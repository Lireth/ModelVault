import { ref, watch } from 'vue'
import { state, SUB_MAP } from '../state'
import { getPinyinSearchText, pinyinReady } from '../pinyin'

/**
 * 搜索域构建与拼音预构建（O6 自 filter.js 拆出）：
 * 合并搜索域缓存（WeakMap 按模型对象引用记忆化）、拼音域缓存与空闲
 * 分片预构建调度、关键词/模糊子序列命中判定。
 *
 * PERF-PINYIN：大库冷查询不再在渲染帧内同步生成全库拼音域——首帧只用
 * 已建成的缓存判定，剩余模型交给 setTimeout 分片补全；构建进度经响应式
 * 版本号驱动过滤派生重算，匹配结果渐进补全，避免同步长任务。
 */

/**
 * 搜索域小写缓存（O3）：按模型对象引用记忆化的小写搜索域，覆盖文件名、
 * 备注名、备注、触发词、分类标签（含中文标签），以换行连接防止跨字段
 * 误匹配。模型对象仅在元数据更新/批量同步/重扫时被整体替换——替换后
 * 新对象自然缓存未命中并重建，未变更模型跨多次按键复用，避免每次搜索
 * 对全库每个模型重复调用 4~5 次 toLowerCase 与 SUB_MAP 查找。
 * F2 扩展：safetensors 自动解析信息（作者/基底模型/训练标签候选）一并
 * 纳入搜索域——数据在扫描装饰阶段已随模型对象携带，此前解析了却搜不到。
 */
const searchHaystackCache = new WeakMap()
/**
 * 拼音搜索域缓存（FEAT-07）：按模型对象引用记忆化，与普通搜索域同一失效约定。
 * O2：引擎就绪后由空闲预构建（prebuildPinyinSearchIndex）提前填充，查询
 * 热路径优先命中缓存；预构建未完成时仍按原有懒计算兜底，结果不受进度影响。
 */
const pinyinHaystackCache = new WeakMap()
/** 拼音域预构建单次最多处理的模型数（与时间预算共同限幅） */
const PINYIN_PREBUILD_BATCH_MAX = 100
/** 拼音域预构建单次时间预算（ms）：空闲回调内不长时间占用主线程 */
const PINYIN_PREBUILD_BUDGET_MS = 6

/* ---------------- 大库冷查询的分片构建（PERF-PINYIN） ---------------- */
// 查询热路径不再同步生成全库拼音域——库规模超过同步兜底上限时，首帧只用
// 已建成的缓存判定，剩余模型由 setTimeout 分片推进（比空闲预构建更积极），
// 每片之间让出事件循环；版本号按节流递增，驱动过滤派生重算补全结果。
/** 查询路径同步兜底上限（含）：不超过该规模时总成本有上界，保持即时结果 */
const PINYIN_SYNC_MAX_MODELS = 400
/** 查询等待期间单片时间预算（ms）与单批上限 */
const PINYIN_URGENT_BUDGET_MS = 12
const PINYIN_URGENT_BATCH_MAX = 600
/** 构建版本最小递增间隔（ms）：避免每片都触发全量重过滤与重排 */
const PINYIN_VERSION_INTERVAL_MS = 200
/** 当前环境是否可异步调度（决定大库冷查询能否分片补全） */
const CAN_SCHEDULE_ASYNC = typeof setTimeout === 'function'

/** 拼音索引构建版本（异步分片推进时递增：过滤派生据此重算补全结果） */
const pinyinIndexVersion = ref(0)
/** 版本最近一次递增时刻（节流判定用） */
let pinyinVersionAt = 0

/**
 * 查询触发的分片构建状态（generation 使列表替换/引擎重置后的旧回调作废）
 * @type {ReturnType<typeof setTimeout> | null}
 */
let pinyinUrgentTimer = null
let pinyinUrgentGeneration = 0
/** @type {Array<Record<string, any>>|null} */
let pinyinUrgentList = null
let pinyinUrgentCursor = 0

/**
 * 模型的可搜索文本片段（普通搜索域与拼音域共用同一来源，顺序/字段一致）。
 * @param {Record<string, any>} m 模型对象
 * @returns {any[]} 字段片段（可能含空值，由调用方过滤）
 */
function searchParts(m) {
  // 基底模型取装饰层合成字段，兼容手工构造/旧数据仅带 autoInfo 的对象
  const parts = [
    m.name,
    m.alias,
    m.note,
    m.triggerWords,
    m.baseModel || m.autoInfo?.baseModel,
  ]
  // 自由标签纳入搜索域（F-5）："那个赛博朋克风格的 LoRA" 直达
  if (Array.isArray(m.tags)) parts.push(...m.tags)
  if (m.subCategory) {
    parts.push(m.subCategory)
    const info = SUB_MAP[m.subCategory]
    if (info) parts.push(info.label)
  }
  if (m.autoInfo) {
    // 作者与训练标签候选是内容检索的自然入口；基底模型已在 parts 中
    // （m.baseModel，safetensors 解析与 Civitai 回填双来源，F-2）
    parts.push(m.autoInfo.author, m.autoInfo.title)
    if (Array.isArray(m.autoInfo.triggerCandidates)) {
      parts.push(...m.autoInfo.triggerCandidates)
    }
  }
  return parts
}

/**
 * 构建并缓存模型的合并小写搜索域
 * @param {Record<string, any>} m 模型对象
 */
function searchHaystack(m) {
  let hay = searchHaystackCache.get(m)
  if (hay !== undefined) return hay
  hay = searchParts(m).filter(Boolean).join('\n').toLowerCase()
  searchHaystackCache.set(m, hay)
  return hay
}

/**
 * 构建并缓存模型的拼音搜索域（FEAT-07）：仅在拼音引擎就绪且模型含中文时
 * 生成；引擎未就绪不写缓存，加载完成后的下一次过滤会自然重建。
 * 同步构建入口：供空闲/查询分片预构建与小库查询兜底使用；大库查询热路径
 * 改走 pinyinHaystackForQuery，避免渲染帧内同步生成全库。
 * @param {Record<string, any>} m 模型对象
 * @returns {string} 全拼+首字母搜索域；不可用时为空串
 */
function pinyinHaystack(m) {
  if (!pinyinReady.value) return ''
  let hay = pinyinHaystackCache.get(m)
  if (hay !== undefined) return hay
  hay = getPinyinSearchText(searchParts(m).filter(Boolean).join('\n'))
  pinyinHaystackCache.set(m, hay)
  return hay
}

/**
 * 查询路径的拼音域读取（PERF-PINYIN）：
 * - 已缓存直接返回，与旧实现零差异；
 * - 延迟补全模式（deferPinyin=true）下，未建成的模型首帧按未命中处理，
 *   绝不在渲染帧内同步生成拼音域，构建由 preparePinyinSearch 登记；
 * - 其余情况同步生成（小库/外部调用方的既有语义）。
 * @param {Record<string, any>} m 模型对象
 * @param {boolean} deferPinyin 是否处于大库冷缓存延迟补全模式
 * @returns {string} 已建成的拼音搜索域；尚未建成时为空串
 */
function pinyinHaystackForQuery(m, deferPinyin) {
  // 延迟补全模式：引擎就绪与调度能力已由 preparePinyinSearch 判定，未建成
  // 即首帧跳过（逐模型只做一次缓存查询，不读取响应式状态）
  if (deferPinyin) {
    const cached = pinyinHaystackCache.get(m)
    return cached === undefined ? '' : cached
  }
  if (!pinyinReady.value) return ''
  const hay = pinyinHaystackCache.get(m)
  if (hay !== undefined) return hay
  return pinyinHaystack(m)
}

/**
 * 过滤派生在进入关键词循环前调用一次（PERF-PINYIN）：
 * - 登记 pinyinIndexVersion 依赖，使分片补全后结果自动重算；
 * - 大库冷缓存时登记分片构建；逐模型成本因此只剩缓存查询，不再重复读取
 *   响应式状态与做调度检查。
 * 由 prepareKeywordSearch 统一调用（过滤派生的唯一入口）。
 * @param {string} keyword 小写查询文本
 * @returns {boolean} 是否处于「大库冷缓存延迟补全」模式：true 时未建成的
 *   拼音域首帧按未命中处理（结果由分片补全后重算）；false 表示小库同步
 *   生成或不涉及拼音，保持即时结果
 */
function preparePinyinSearch(keyword) {
  if (!pinyinReady.value || !LATIN_QUERY_RE.test(keyword)) return false
  const list = state.models
  if (
    !Array.isArray(list) ||
    list.length <= PINYIN_SYNC_MAX_MODELS ||
    !CAN_SCHEDULE_ASYNC
  ) {
    return false
  }
  // 读取版本号：分片推进后过滤派生自动重算（结果由部分补全为完整）
  void pinyinIndexVersion.value
  if (pinyinUrgentTimer === null) requestUrgentPinyinBuild()
  return true
}

/**
 * 增量预构建拼音搜索域（O2）：从 start 起最多处理 max 个未缓存模型，
 * 或达到时间预算后返回下一次起点。已缓存对象直接跳过（WeakMap 按对象
 * 引用失效，模型对象整体替换后自然视为未缓存）。
 *
 * 分片而非一次性遍历：pinyin-pro 对每个模型要生成全拼与首字母两段文本，
 * 万级库一次跑完会在渲染线程形成数十毫秒级长任务。空闲调度器在
 * requestIdleCallback 内逐片推进；大库冷查询由查询侧调度器以 setTimeout
 * 分片补全。两条路径都只写缓存，过滤热路径只读缓存或首帧轻量跳过，
 * 结果正确性不依赖预构建进度（补全后经版本号触发重算）。
 * @param {Array<Record<string, any>>} models 模型列表
 * @param {{start?: number, max?: number, budgetMs?: number}} [options]
 *   start 起始下标；max 本次最多新建数；budgetMs 单次时间预算
 * @returns {{next: number, built: number, done: boolean}}
 *   next 下一次起点；built 本次新建条目数；done 是否已处理完
 */
export function prebuildPinyinSearchIndex(models, options = {}) {
  if (!pinyinReady.value) return { next: 0, built: 0, done: true }
  const list = Array.isArray(models) ? models : []
  // Number.isInteger/isFinite 不是类型守卫：先取局部 const 并以 typeof 收窄
  // （对非数值入参二者本就返回 false，判定结果与语义完全一致）
  const rawStart = options.start
  const start =
    typeof rawStart === 'number' && Number.isInteger(rawStart) && rawStart > 0
      ? Math.min(rawStart, list.length)
      : 0
  const rawMax = options.max
  const max =
    typeof rawMax === 'number' && Number.isFinite(rawMax) && rawMax > 0
      ? Math.max(1, Math.floor(rawMax))
      : PINYIN_PREBUILD_BATCH_MAX
  const rawBudgetMs = options.budgetMs
  const budgetMs =
    typeof rawBudgetMs === 'number' &&
    Number.isFinite(rawBudgetMs) &&
    rawBudgetMs >= 0
      ? rawBudgetMs
      : PINYIN_PREBUILD_BUDGET_MS
  const startedAt = Date.now()
  let cursor = start
  let built = 0
  while (cursor < list.length && built < max) {
    const m = list[cursor]
    cursor += 1
    if (!m || pinyinHaystackCache.has(m)) continue
    pinyinHaystack(m)
    built += 1
    if (Date.now() - startedAt >= budgetMs) break
  }
  return { next: cursor, built, done: cursor >= list.length }
}

/** 递增构建版本（驱动过滤派生重算补全结果） */
function bumpPinyinIndexVersion() {
  pinyinVersionAt = Date.now()
  pinyinIndexVersion.value += 1
}

/** 取消查询触发的分片构建并作废旧代际（在途定时器不会再推进） */
function cancelUrgentPinyinBuild() {
  pinyinUrgentGeneration += 1
  if (pinyinUrgentTimer !== null) {
    clearTimeout(pinyinUrgentTimer)
    pinyinUrgentTimer = null
  }
  pinyinUrgentList = null
  pinyinUrgentCursor = 0
}

/**
 * 安排下一片查询触发的拼音构建：单片在 setTimeout 中执行，片间让出事件
 * 循环（渲染、输入与滚动不被长任务阻塞）；未完成则续排，每片结束后按
 * 节流递增版本号，让过滤派生渐进补全结果。
 */
function scheduleUrgentPinyinBuild() {
  if (pinyinUrgentTimer !== null) return
  if (!CAN_SCHEDULE_ASYNC) return
  const generation = pinyinUrgentGeneration
  pinyinUrgentTimer = setTimeout(() => {
    pinyinUrgentTimer = null
    if (generation !== pinyinUrgentGeneration || !pinyinReady.value) return
    const list = pinyinUrgentList
    // 列表已被替换：旧列表不再推进（新列表由下一次查询重新登记）
    if (!list || list !== state.models) return
    const result = prebuildPinyinSearchIndex(list, {
      start: pinyinUrgentCursor,
      max: PINYIN_URGENT_BATCH_MAX,
      budgetMs: PINYIN_URGENT_BUDGET_MS,
    })
    pinyinUrgentCursor = result.next
    if (result.done) {
      pinyinUrgentList = null
      bumpPinyinIndexVersion()
      return
    }
    if (Date.now() - pinyinVersionAt >= PINYIN_VERSION_INTERVAL_MS) {
      bumpPinyinIndexVersion()
    }
    scheduleUrgentPinyinBuild()
  }, 0)
}

/**
 * 登记一次「查询等待拼音索引」：列表变化时重置进度后从新列表头部推进。
 * 仅登记与调度，不在调用帧内生成拼音域。
 */
function requestUrgentPinyinBuild() {
  if (!pinyinReady.value) return
  const list = state.models
  if (!Array.isArray(list) || list.length === 0) return
  if (pinyinUrgentList !== list) {
    cancelUrgentPinyinBuild()
    pinyinUrgentList = list
    pinyinUrgentCursor = 0
  }
  scheduleUrgentPinyinBuild()
}

/**
 * 空闲预构建调度状态（O2）：同一时刻只推进一个模型列表。
 * - generation：列表替换/引擎重置时递增，旧空闲回调据此作废；
 * - list/cursor：当前预构建列表与下一次起点；
 * - idle：已排队的 requestIdleCallback 句柄（null 表示未排队）。
 */
/** @type {number|null} */
let pinyinPrebuildIdle = null
let pinyinPrebuildGeneration = 0
/** @type {Array<Record<string, any>>|null} */
let pinyinPrebuildList = null
let pinyinPrebuildCursor = 0

/** 取消已排队的空闲预构建并作废旧代际 */
function cancelPinyinPrebuild() {
  pinyinPrebuildGeneration += 1
  if (pinyinPrebuildIdle !== null && typeof cancelIdleCallback === 'function') {
    cancelIdleCallback(pinyinPrebuildIdle)
  }
  pinyinPrebuildIdle = null
  pinyinPrebuildList = null
  pinyinPrebuildCursor = 0
}

/**
 * 安排拼音域空闲预构建（O2）：
 * - 引擎未就绪或环境不支持 requestIdleCallback（node 测试）时直接跳过，
 *   过滤链路仍有懒计算兜底；
 * - 列表整体替换（扫描完成/切库）或引擎首次就绪时重置进度，从新列表
 *   头部开始（WeakMap 缓存命中的模型会被快速跳过）；
 * - 每次空闲回调推进一个分片，未完成则以 timeout 续排，保证窗口隐藏/
 *   空闲时间碎片化时仍能最终完成。
 * @param {Array<Record<string, any>>} [list] 模型列表（默认当前全局列表）
 */
function schedulePinyinPrebuild(list = state.models) {
  // 查询触发的分片构建只对原列表有效：列表已替换（切库/重扫）时作废旧进度，
  // 已按新列表登记（引用一致）的构建则保留，避免与查询调度互相取消
  if (pinyinUrgentList && pinyinUrgentList !== list) cancelUrgentPinyinBuild()
  // 引擎未就绪/空库：作废可能残留的旧列表进度（切库、离线清空）
  if (!pinyinReady.value || !Array.isArray(list) || list.length === 0) {
    cancelPinyinPrebuild()
    cancelUrgentPinyinBuild()
    return
  }
  if (typeof requestIdleCallback !== 'function') {
    cancelPinyinPrebuild()
    return
  }
  // 同一列表已排队：不重复调度（进度由已排队回调继续推进）
  if (pinyinPrebuildList === list && pinyinPrebuildIdle !== null) return
  cancelPinyinPrebuild()
  pinyinPrebuildList = list
  pinyinPrebuildCursor = 0
  const generation = pinyinPrebuildGeneration
  const run = () => {
    pinyinPrebuildIdle = null
    if (generation !== pinyinPrebuildGeneration || !pinyinReady.value) return
    if (pinyinPrebuildList !== list) return
    const result = prebuildPinyinSearchIndex(list, {
      start: pinyinPrebuildCursor,
      max: PINYIN_PREBUILD_BATCH_MAX,
      budgetMs: PINYIN_PREBUILD_BUDGET_MS,
    })
    pinyinPrebuildCursor = result.next
    if (!result.done) {
      pinyinPrebuildIdle = requestIdleCallback(run, { timeout: 1000 })
    }
  }
  pinyinPrebuildIdle = requestIdleCallback(run, { timeout: 1000 })
}

/** 含拉丁字母的查询才尝试拼音域（纯中文查询走普通子串即可） */
const LATIN_QUERY_RE = /[a-z]/i
/** 模糊子序列最短长度：过短会产生大量无关命中 */
const FUZZY_MIN_LENGTH = 3
/** 允许模糊匹配的 token 形态（英文/数字/常见连接符）；中文仍精确子串 */
const FUZZY_TOKEN_RE = /^[a-z0-9._-]+$/i

/**
 * 模糊子序列匹配：按顺序在搜索域中找齐字符（允许间隔）。
 * 例：`sdxl` 可命中 `stable diffusion xl`；`yguang` 可命中 `yueguang`。
 * @param {string} hay 小写搜索域
 * @param {string} token 小写查询 token
 * @returns {boolean}
 */
function fuzzySubsequence(hay, token) {
  let cursor = 0
  for (const ch of token) {
    const next = hay.indexOf(ch, cursor)
    if (next < 0) return false
    cursor = next + 1
  }
  return true
}

/**
 * 单个搜索域是否命中预解析查询（PERF-KEYWORD）：整串包含优先，未命中按
 * token AND。token 列表与各 token 的模糊匹配资格已在 prepareKeywordSearch
 * 中算好，此处只做纯字符串匹配，不再逐模型分词或重测正则。
 * @param {string} hay 小写搜索域
 * @param {PreparedKeywordQuery} q 预解析查询
 * @returns {boolean}
 */
function haystackMatches(hay, q) {
  if (!q.keyword) return true
  if (hay.includes(q.keyword)) return true
  const tokens = q.tokens
  for (let i = 0; i < tokens.length; i++) {
    // 循环上界即 tokens.length，索引必中
    const token = /** @type {string} */ (tokens[i])
    if (hay.includes(token)) continue
    // 不满足模糊匹配资格（过短 / 非英文数字形态）：该 token 判定为未命中
    if (!q.fuzzy[i]) return false
    if (!fuzzySubsequence(hay, token)) return false
  }
  return true
}

/**
 * 预解析的查询（循环不变量）：整串、分词结果与每个词是否允许回退模糊子序列
 * 在整轮过滤中恒定，提升到模型循环外一次计算。
 * @typedef {{keyword: string, tokens: string[], fuzzy: boolean[],
 *   latin: boolean, deferPinyin: boolean}} PreparedKeywordQuery
 */

/**
 * 预解析查询并登记拼音域依赖（PERF-KEYWORD / PERF-PINYIN）：
 * 调用方在进入模型循环前调用一次，把返回值逐模型传给 keywordHit。原先
 * keywordHit 对每个模型各自执行 keyword.split(/\s+/) 与逐 token 的模糊匹配
 * 正则测试，而查询在整轮遍历中不变；提升后循环内只剩字符串包含与子序列匹配。
 * @param {string} keyword 小写查询文本
 * @returns {PreparedKeywordQuery}
 */
export function prepareKeywordSearch(keyword) {
  const tokens = keyword.split(/\s+/).filter(Boolean)
  return {
    keyword,
    tokens,
    // 与原 tokenMatches 的两道早退同一口径：长度达阈值且形态允许才可模糊
    fuzzy: tokens.map(
      (token) => token.length >= FUZZY_MIN_LENGTH && FUZZY_TOKEN_RE.test(token),
    ),
    latin: LATIN_QUERY_RE.test(keyword),
    // 空查询短路：无搜索词时不读取 pinyinReady，避免过滤派生登记多余依赖
    deferPinyin: keyword ? preparePinyinSearch(keyword) : false,
  }
}

/**
 * 模型自由文本命中（FEAT-07）：普通搜索域优先；仅当查询含拉丁字母且
 * 普通域未命中时，再尝试拼音全拼/首字母域（引擎未就绪时自动降级）。
 * PERF-KEYWORD：q 须由 prepareKeywordSearch 在模型循环前生成一次。
 * @param {Record<string, any>} m 模型对象
 * @param {PreparedKeywordQuery} q 预解析查询
 * @returns {boolean}
 */
export function keywordHit(m, q) {
  if (haystackMatches(searchHaystack(m), q)) return true
  // 延迟补全模式由 preparePinyinSearch 保证 keyword 含拉丁字母，免逐模型重测
  if (!q.deferPinyin && !q.latin) return false
  const py = pinyinHaystackForQuery(m, q.deferPinyin)
  return py !== '' && haystackMatches(py, q)
}

/**
 * O2：拼音引擎就绪后启动全库空闲预构建；模型列表整体替换（扫描完成/
 * 切库）后重新推进新列表。元素级替换（标注/封面/详情补全）不整体重排——
 * 新对象在下一次过滤时按原有懒计算补齐，避免高频写入触发全库重扫。
 */
watch(pinyinReady, (ready) => {
  if (ready) schedulePinyinPrebuild(state.models)
  else {
    cancelPinyinPrebuild()
    // 引擎重置（加载失败）：查询触发的分片构建一并作废，待引擎重新就绪后由
    // 下一次查询重新登记
    cancelUrgentPinyinBuild()
  }
})
watch(
  () => state.models,
  (list) => schedulePinyinPrebuild(list),
)
// HMR/测试等场景下引擎可能先于本模块就绪：补一次初始调度
if (pinyinReady.value) schedulePinyinPrebuild(state.models)
