/**
 * 装饰管线的跨模块共享状态（services 层，供 ipc 装饰/扫描/备份链路读写）。
 *
 * 这些状态在多个链路模块间读写（扫描 / 装饰 / 存储加载），
 * 集中收拢在零本地依赖的本模块中，保证链路模块之间依赖单向无环：
 * - thumbDrainPromise：startThumbDrain（decorate-thumbs）写，
 *   ensureRootStore（store/session）与 models:scan（scan.js）读；
 * - decorateCache / decorateCacheRoot：decorateOne 与 startThumbDrain 读写，
 *   models:scan 切换根目录时清空。
 *
 * decorateCache 为 const Map + clear()（从不整体重新赋值），
 * 因此直接导出 Map 实例共享引用是安全的。
 */

/** 后台缩略图生成任务（扫描响应返回后异步执行，新扫描/切换根目录前需等待其完成） */
/** @type {Promise<unknown>|null} */
let thumbDrainPromise = null

/**
 * 等待进行中的后台缩略图生成完成（无任务时立即返回）。
 * 此前「取 promise + await + catch」逻辑在 scan.js 与 store.js 重复实现
 * （C4 去重），时序约束收敛为本模块上的单一入口。
 */
export async function awaitThumbDrain() {
  if (thumbDrainPromise) {
    await thumbDrainPromise.catch(() => {})
  }
}

/**
 * 设置/清除后台缩略图生成任务 Promise
 * @param {Promise<unknown>|null} p 任务 Promise
 */
export function setThumbDrainPromise(p) {
  thumbDrainPromise = p
}

/**
 * 当前后台缩略图生成任务 Promise（无任务时为 null）。
 * startThumbDrain 据此把新一轮 drain 排队在上一轮之后（B5 修复）：
 * 覆盖式登记会让 awaitThumbDrain 只等最新一轮，旧任务失去切根等待保护。
 */
export function getThumbDrainPromise() {
  return thumbDrainPromise
}

/**
 * 增量扫描装饰结果缓存（会话内 LRU，键=模型绝对路径）。
 * 重复扫描时 mtime 与元数据签名均未变化的模型直接复用上次的装饰结果，
 * 跳过封面逐张 stat、sidecar 查找等重复 IO，扫描耗时与库规模解耦。
 * 缓存仅在会话内有效（不落盘）。
 *
 * 容量有「条数」与「估算字节」双上限（本模块统一维护）：
 * - 条目在写入时携带 bytes（调用方估算，见 decorate.estimateDecorateEntryBytes），
 *   随写入/删除增量维护总字节，不做全量重算；
 * - 只按条数限额时，自动解析信息/多封面/长备注的模型占用不受约束，
 *   同一条数在不同库之间内存占用可能相差数倍——字节预算把这一维度也纳入
 *   淘汰判定，使缓存内存上限可预期；
 * - 淘汰顺序仍是插入序（LRU：命中时由 touchDecorateCacheEntry 刷新位置）。
 * 所有写入/删除都应经本模块的助手函数，绕过它们直接操作 Map 会让字节计数
 * 漂移（只会导致后续淘汰更保守，不影响正确性）。
 */
export const decorateCache = new Map()

/**
 * 装饰缓存默认字节预算（估算口径）：约可容纳 20k~50k 条常规条目
 * （单条约 2~3KB），仅在大字段模型（多封面/长备注/完整张量统计）堆积时
 * 才先于条数上限触发；切库时随缓存一并复位。
 */
export const DECORATE_CACHE_DEFAULT_BUDGET = 128 * 1024 * 1024

/** 当前字节预算（测试可注入小值验证淘汰） */
let decorateCacheBudget = DECORATE_CACHE_DEFAULT_BUDGET

/** 当前缓存条目的估算总字节（随写入/删除增量维护） */
let decorateCacheBytes = 0

/**
 * 索引头部解析快照（IDX-REUSE）：冷启动/切库时由本地索引播种，
 * 键=模型绝对路径，值为「文件 mtime + size + autoInfo + suspect」。
 * safetensors 头部解析结果只依赖文件内容；mtime/size 未变时可直接复用，
 * 避免每次启动/切库对全库模型重复读 2–8MB 头部并 JSON.parse。
 * 仅在会话内有效，随根目录切换与装饰缓存一并清空。
 * @type {Map<string, {mtimeMs: number, size: number, autoInfo: any, suspect: boolean}>}
 */
export const headerInfoCache = new Map()

/**
 * 缓存对应的模型根目录（切换根目录时清空缓存）
 * @type {string|null}
 */
let decorateCacheRoot = null

/** 缓存默认容量（与 decorate.js 的最小容量保持一致） */
export const DECORATE_CACHE_DEFAULT_LIMIT = 8000

/** 当前缓存容量（OPT-04：全量扫描按库规模自适应调整） */
let decorateCacheLimit = DECORATE_CACHE_DEFAULT_LIMIT

/** 获取缓存对应的模型根目录 */
export function getDecorateCacheRoot() {
  return decorateCacheRoot
}

/** 获取当前装饰缓存容量 */
export function getDecorateCacheLimit() {
  return decorateCacheLimit
}

/**
 * 设置装饰缓存容量（由全量扫描按当前模型数调整；切换根目录时复位）。
 * @param {number} limit 容量上限
 */
export function setDecorateCacheLimit(limit) {
  decorateCacheLimit =
    Number.isFinite(limit) && limit >= 1
      ? Math.floor(limit)
      : DECORATE_CACHE_DEFAULT_LIMIT
}

/** 当前缓存条目的估算总字节（诊断/测试用） */
export function getDecorateCacheBytesForTests() {
  return decorateCacheBytes
}

/**
 * 注入字节预算（仅供单元测试使用；生产代码严禁调用）。
 * 注入后立即按新预算裁剪，便于验证「超大条目先于条数上限触发淘汰」。
 * @param {number} bytes 预算字节数（非正数/非法值复位为默认预算）
 */
export function setDecorateCacheBudgetForTests(bytes) {
  decorateCacheBudget =
    Number.isFinite(bytes) && bytes > 0
      ? Math.floor(bytes)
      : DECORATE_CACHE_DEFAULT_BUDGET
  trimDecorateCache()
}

/**
 * 删除一条缓存并同步字节计数（不存在的键静默忽略）。
 * @param {string} key 模型 id
 * @returns {boolean} 是否确有删除
 */
export function deleteDecorateCacheEntry(key) {
  const entry = decorateCache.get(key)
  if (entry === undefined) return false
  // 条目 bytes 由写入方估算；旧条目可能无该字段（历史会话内对象），按 0 计
  decorateCacheBytes -= Number.isFinite(entry.bytes) ? entry.bytes : 0
  if (decorateCacheBytes < 0) decorateCacheBytes = 0
  decorateCache.delete(key)
  return true
}

/** 按 LRU 顺序淘汰最旧条目，直到条数与估算字节都不超过上限 */
export function trimDecorateCache() {
  while (
    decorateCache.size > 0 &&
    (decorateCache.size > decorateCacheLimit ||
      decorateCacheBytes > decorateCacheBudget)
  ) {
    // 仅当 size > 0 时进入循环，首键必然存在
    deleteDecorateCacheEntry(
      /** @type {string} */ (decorateCache.keys().next().value),
    )
  }
}

/**
 * 写入（或整体替换）一条缓存：重复写入先扣旧体积并刷新 LRU 位置，
 * 再按条数与字节双上限淘汰最旧条目。
 * @param {string} key 模型 id
 * @param {{bytes?: number}} entry 缓存条目（bytes 为估算体积，缺省按 0 计）
 */
export function putDecorateCacheEntry(key, entry) {
  deleteDecorateCacheEntry(key)
  decorateCache.set(key, entry)
  decorateCacheBytes += Number.isFinite(entry.bytes)
    ? /** @type {number} */ (entry.bytes)
    : 0
  trimDecorateCache()
}

/**
 * 命中缓存时刷新 LRU 位置（内容与体积不变）：delete + set 把条目移到队尾。
 * @param {string} key 模型 id
 */
export function touchDecorateCacheEntry(key) {
  const entry = decorateCache.get(key)
  if (entry === undefined) return
  decorateCache.delete(key)
  decorateCache.set(key, entry)
}

/**
 * 切换装饰缓存对应根目录：清空缓存并记录新根目录（原子语义，
 * 调用方不得分两步操作 Map 与 root，否则缓存内容与根目录标识会短暂不一致）。
 * 容量与字节预算同步复位到默认值，随后由全量扫描按新库规模重新调整。
 * @param {string} root 新的模型根目录
 */
export function resetDecorateCache(root) {
  decorateCache.clear()
  decorateCacheBytes = 0
  decorateCacheBudget = DECORATE_CACHE_DEFAULT_BUDGET
  headerInfoCache.clear()
  decorateCacheRoot = root
  decorateCacheLimit = DECORATE_CACHE_DEFAULT_LIMIT
}
