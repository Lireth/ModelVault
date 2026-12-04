import { createHash } from 'node:crypto'
import fs from 'node:fs/promises'
import path from 'node:path'
import logger from '../logger'
import { samePathIgnoreCase, unrefTimeout } from '../utils'
import { atomicWriteFile } from './atomic-write'
import { parseJsonOffThread, serializeJsonOffThread } from './json-serializer'
import { DATA_DIR, getIndexFilePath } from './store-paths'
import { isRelDirInScope } from '../../shared/scan-dirs'
import { errorCode, errorMessage } from '../../shared/error-text'

/**
 * 每库本地扫描索引（F1）：
 *
 * `.modelvault/index.json` 保存上一次全量扫描的装饰结果，用于：
 * - 切换模型库时秒开列表（无需等待整库扫描）；
 * - 启动时先展示上次索引，再后台校验；
 * - 磁盘/网络慢时避免每次切库都卡在全屏扫描。
 *
 * 索引只是展示缓存，绝不是删除/去重/修复的事实来源：
 * - 每次读取都会校验 root/version/记录结构，失效即返回 null；
 * - 任何写失败都只记日志，不影响扫描主流程；
 * - 不纳入备份（可再生产物），恢复/换机后由扫描重建。
 *
 * OPT-03 大库写盘降载：
 * - 内容未变化时按 SHA256 指纹跳过重复写盘（扫描耗时/时间戳不参与指纹）；
 * - 大库模型数组交给 JSON 序列化 worker，避免主进程长时间 JSON.stringify；
 * - 局部扫描索引更新先合并入队，短窗口内多次变更只读改写一次索引。
 *
 * O9 局部更新改为追加式增量日志（index-journal）：
 * - 局部扫描/删除只把「本次变更的模型 + 被移除的 id」写成一个小的
 *   delta 文件，写盘量正比于变更条目，不再读整份索引、不再整库重写；
 * - 读取时按文件名顺序回放 delta（快照内 journalThrough 之后的批次），
 *   逻辑视图与旧「读整份 → 过滤合并 → 整份写回」完全等价；
 * - delta 累计到条目/文件数阈值、退出收尾或全量扫描时合并为完整快照并
 *   清空日志（等价于 LSM 的 compaction）。索引是展示缓存，合并前的崩溃
 *   最多丢失最近若干次局部更新，由下次扫描重建。
 */

export const INDEX_VERSION = 1
/** 索引文件大小上限（防损坏/恶意文件一次性占满主进程内存） */
const MAX_INDEX_BYTES = 64 * 1024 * 1024
/** 模型条数上限（超出拒绝写入，避免异常数据无限膨胀） */
const MAX_INDEX_MODELS = 200000
/** 超过该模型数时把 JSON.stringify 移入 worker（大库主线程降载） */
const INDEX_WORKER_THRESHOLD = 2000
/** 局部索引更新合并窗口（ms）：窗口内多次局部扫描只写一份 delta */
const INDEX_UPDATE_DEBOUNCE_MS = 800
/** 合并最长等待（ms）：持续变更时也保证索引在有限时间内追上 */
const INDEX_UPDATE_MAX_WAIT_MS = 3000
/** 增量日志目录名（位于 .modelvault 下） */
const INDEX_JOURNAL_DIR = 'index-journal'
/** 增量日志合并阈值（条目数）：累计变更达到该值即合并为完整快照 */
const INDEX_JOURNAL_COMPACT_ENTRIES = 200
/** 增量日志文件数阈值：超过即合并（防止大量小更新产生过多文件） */
const INDEX_JOURNAL_COMPACT_FILES = 8
/** 增量状态缓存上限（按库根计，超出淘汰最久未用） */
const INDEX_STATE_CACHE_MAX = 4

/** 每库最近一次成功写入的内容指纹与文件大小（键为根目录小写） */
const lastWrittenHash = new Map()
const lastWrittenSize = new Map()
/**
 * 局部索引更新合并队列条目（键为根目录小写）。
 * @typedef {{
 *   root: string,
 *   upserts: Map<string, object>,
 *   removeIds: Set<string>,
 *   affectedDirs: Set<string>|null,
 *   excludeDirs: Set<string>|null,
 *   timer: ReturnType<typeof setTimeout>|null,
 *   firstQueuedAt: number
 * }} IndexUpdateEntry
 */

/** 每库待合并的局部索引更新 */
/** @type {Map<string, IndexUpdateEntry>} */
const pendingIndexUpdates = new Map()
/** 合并窗口（测试可注入小值） */
let indexUpdateDebounceMs = INDEX_UPDATE_DEBOUNCE_MS
/** worker 阈值（测试可注入 0 强制走 worker） */
let indexWorkerThreshold = INDEX_WORKER_THRESHOLD
/** 最近一次移除判定遍历的 id 映射条数（仅测试观测，见 getLastRemoveScanVisitsForTests） */
let lastRemoveScanVisits = 0

/** 索引读改写串行链（O8）：全量覆盖与增量合并不得交错丢失更新 */
let indexChain = Promise.resolve()

/**
 * 将索引写任务排入全局串行链（失败不阻断后续任务）。
 * @template T
 * @param {() => Promise<T>} task 索引读改写任务
 * @returns {Promise<T>} 任务结果
 */
function serializeIndexTask(task) {
  const run = indexChain.then(task, task)
  indexChain = run.then(
    () => {},
    () => {},
  )
  return run
}

/**
 * 立即触发所有待合并的局部索引更新（退出/切库收尾用）。
 * 调用 updateLibraryIndex 会在同步阶段排入串行链，随后由 flush 等待链尾。
 * @returns {void}
 */
function flushQueuedIndexUpdates() {
  for (const [key, entry] of [...pendingIndexUpdates]) {
    pendingIndexUpdates.delete(key)
    if (entry.timer) clearTimeout(entry.timer)
    entry.timer = null
    void updateLibraryIndex(entry.root, payloadFromEntry(entry))
  }
}

/**
 * 等待索引写链上已排队的全部任务（含合并窗口内尚未触发的更新）落定。
 * 退出/切库收尾时顺带把仍有增量日志的库合并为完整快照：index.json 自洽，
 * 下次启动无需回放（合并失败不影响正确性，日志仍在，读取侧照常回放）。
 * 链尾 promise 永不拒绝：单个任务的失败已被各写入口捕获并记日志。
 * @returns {Promise<void>}
 */
export function flushIndexWrites() {
  flushQueuedIndexUpdates()
  // 待队列中的更新全部执行完后再合并：任务排在串行链尾部，读到的是更新后的
  // 日志计量；逐个把仍有增量日志的库合并为完整快照
  void serializeIndexTask(async () => {
    for (const state of [...indexStates.values()]) {
      if (state.journalFiles > 0) await compactIndex(state.root)
    }
  })
  return indexChain
}

/**
 * 从模型 id 推导库内相对目录（POSIX；旧索引缺 relDir 时兜底）
 * @param {string} root 模型库根目录
 * @param {string} id 模型绝对路径（模型 id）
 * @returns {string} 库内相对目录（越界/同级时为 ''）
 */
function relDirFromId(root, id) {
  const rel = path.relative(root, id)
  if (!rel || rel.startsWith('..') || path.isAbsolute(rel)) return ''
  const dir = path.dirname(rel)
  return dir === '.' ? '' : dir.split(path.sep).join('/')
}

/**
 * 记录结构的最低可信校验（保留装饰层额外字段）
 * @param {any} record 索引中的模型记录
 * @returns {boolean}
 */
function isUsableModel(record) {
  return (
    record &&
    typeof record === 'object' &&
    typeof record.id === 'string' &&
    record.id.length > 0 &&
    typeof record.name === 'string' &&
    typeof record.type === 'string'
  )
}

/* ---------------- O9 增量日志（次要索引） ---------------- */

/** 增量日志目录（与索引文件同库，随库移动/删除）
 * @param {string} root 模型库根目录
 * @returns {string} 日志目录绝对路径
 */
function getIndexJournalDir(root) {
  return path.join(root, DATA_DIR, INDEX_JOURNAL_DIR)
}

/**
 * 每库增量状态（键为根目录小写）：
 * - ids：id（小写）→ 库内相对目录的轻量映射，用于按 affectedDirs 判定移除，
 *   避免每次局部更新都解析整份索引（只存 id 与短相对路径，不持有完整记录）；
 * - fileSig：建立该状态时的 index.json 签名（外部改写即重建）；
 * - journalThrough：已并入快照的最大 delta 文件名（读取时跳过更早批次）；
 * - journalFiles/journalEntries：日志计量，达到阈值即合并。
 * @typedef {{
 *   root: string,
 *   fileSig: {mtimeMs: number, size: number},
 *   ids: Map<string, string>,
 *   journalThrough: string,
 *   journalFiles: number,
 *   journalEntries: number
 * }} IndexState
 */

/** @type {Map<string, IndexState>} */
const indexStates = new Map()

/** 库根缓存键（Windows 大小写不敏感）
 * @param {string} root 模型库根目录
 * @returns {string} 缓存键
 */
function indexStateKey(root) {
  return String(root).toLowerCase()
}

/** 取库根状态（命中时刷新 LRU 位置）
 * @param {string} root 模型库根目录
 * @returns {IndexState|null} 状态；未建立时为 null
 */
function getIndexState(root) {
  const key = indexStateKey(root)
  const state = indexStates.get(key)
  if (!state) return null
  indexStates.delete(key)
  indexStates.set(key, state)
  return state
}

/** 写库根状态（超出上限淘汰最久未用；空值表示删除）
 * @param {string} root 模型库根目录
 * @param {IndexState|null} state 新状态；null 表示清除
 */
function setIndexState(root, state) {
  const key = indexStateKey(root)
  indexStates.delete(key)
  if (!state) return
  indexStates.set(key, state)
  while (indexStates.size > INDEX_STATE_CACHE_MAX) {
    indexStates.delete(indexStates.keys().next().value)
  }
}

/** delta 文件名单调时钟：同一毫秒内多次追加也能保持字典序=写入序 */
let lastDeltaStamp = 0

/**
 * 生成下一个 delta 文件名（字典序即写入顺序）：
 * 13 位毫秒时间戳 + 6 位进程内序号。
 * @returns {string}
 */
function nextDeltaName() {
  lastDeltaStamp = Math.max(Date.now(), lastDeltaStamp + 1)
  return `delta-${String(lastDeltaStamp).padStart(16, '0')}.json`
}

/** index.json 的 stat 签名（不存在/不是文件时为 null）
 * @param {string} root 模型库根目录
 * @returns {Promise<{mtimeMs: number, size: number}|null>}
 */
async function indexFileSig(root) {
  try {
    const stat = await fs.stat(getIndexFilePath(root))
    if (!stat.isFile()) return null
    return { mtimeMs: stat.mtimeMs, size: stat.size }
  } catch {
    return null
  }
}

/** 两个文件签名是否一致（外部改写检测）
 * @param {{mtimeMs: number, size: number}|null} a 签名 A
 * @param {{mtimeMs: number, size: number}|null} b 签名 B
 * @returns {boolean} 一致时为 true
 */
function sameFileSig(a, b) {
  return Boolean(a && b && a.mtimeMs === b.mtimeMs && a.size === b.size)
}

/**
 * 读增量日志目录：返回全部文件名（排序）与可回放批次内容。
 * 单个损坏批次只记日志并跳过——索引是展示缓存，不能因一个坏文件整体不可用。
 * @param {string} root 模型库根目录
 * @param {string} journalThrough 快照已并入的最大 delta 文件名（更早批次跳过）
 * @returns {Promise<{names: string[], applied: string[],
 *   deltas: Array<{upserts?: any[], remove?: any[]}>}>}
 */
async function readIndexJournal(root, journalThrough) {
  const dir = getIndexJournalDir(root)
  let names
  try {
    names = (await fs.readdir(dir))
      .filter((name) => name.startsWith('delta-') && name.endsWith('.json'))
      .sort()
  } catch (err) {
    if (errorCode(err) !== 'ENOENT') {
      logger.warn(`索引增量日志枚举失败（忽略）: ${errorMessage(err)}`)
    }
    return { names: [], applied: [], deltas: [] }
  }
  const deltas = []
  const applied = []
  for (const name of names) {
    if (name <= journalThrough) continue
    const file = path.join(dir, name)
    try {
      const stat = await fs.stat(file)
      if (stat.size > MAX_INDEX_BYTES) {
        logger.warn(`索引增量日志过大，已跳过: ${name}`)
        continue
      }
      const parsed = await parseJsonOffThread(await fs.readFile(file, 'utf-8'))
      if (
        parsed &&
        (Array.isArray(parsed.upserts) || Array.isArray(parsed.remove))
      ) {
        deltas.push(parsed)
        applied.push(name)
      } else {
        logger.warn(`索引增量日志结构异常，已跳过: ${name}`)
      }
    } catch (err) {
      logger.warn(`索引增量日志读取失败（跳过）: ${name}: ${errorMessage(err)}`)
    }
  }
  return { names, applied, deltas }
}

/**
 * 把增量批次回放到快照模型数组（与旧「过滤合并 + upsert 追加」顺序等价）：
 * - remove 按 id 小写匹配删除；
 * - upsert 先删同 id 旧记录再追加到尾部（旧实现的 concat 语义）；
 * - 坏记录剔除，最终条数受 MAX_INDEX_MODELS 限制。
 * @param {any[]} baseModels 快照中的模型数组
 * @param {Array<{upserts?: any[], remove?: any[]}>} deltas 按写入顺序排列的批次
 * @returns {any[]} 回放后的模型数组
 */
function applyIndexDeltas(baseModels, deltas) {
  if (deltas.length === 0) return baseModels
  const byId = new Map()
  for (const model of baseModels)
    byId.set(String(model.id).toLowerCase(), model)
  for (const delta of deltas) {
    for (const id of Array.isArray(delta.remove) ? delta.remove : []) {
      byId.delete(String(id).toLowerCase())
    }
    for (const model of Array.isArray(delta.upserts) ? delta.upserts : []) {
      if (!isUsableModel(model)) continue
      const key = String(model.id).toLowerCase()
      byId.delete(key)
      byId.set(key, model)
    }
  }
  return [...byId.values()].slice(0, MAX_INDEX_MODELS)
}

/**
 * 由模型数组建立增量状态（全量写入/读取后播种）：
 * 只保存 id → 相对目录的轻量映射，不额外持有完整记录。
 * @param {string} root 模型库根目录
 * @param {any[]} models 当前逻辑全量模型
 * @param {{fileSig: {mtimeMs: number, size: number}, journalThrough: string,
 *   journalFiles: number}} meta 状态元信息
 * @returns {IndexState}
 */
function buildIndexState(root, models, meta) {
  const ids = new Map()
  for (const model of models) {
    if (!model || typeof model.id !== 'string' || !model.id) continue
    ids.set(
      model.id.toLowerCase(),
      typeof model.relDir === 'string'
        ? model.relDir
        : relDirFromId(root, model.id),
    )
  }
  return {
    root,
    fileSig: meta.fileSig,
    ids,
    journalThrough: meta.journalThrough,
    journalFiles: meta.journalFiles,
    journalEntries: 0,
  }
}

/** 日志目录内最大的 delta 文件名（目录不存在时为空串）
 * @param {string} root 模型库根目录
 * @returns {Promise<string>}
 */
async function maxIndexJournalName(root) {
  try {
    const names = (await fs.readdir(getIndexJournalDir(root)))
      .filter((name) => name.startsWith('delta-') && name.endsWith('.json'))
      .sort()
    return names.length > 0 ? (names[names.length - 1] ?? '') : ''
  } catch {
    return ''
  }
}

/**
 * 索引数据源签名（供跨库总览等只读消费方做缓存失效判据）：
 * index.json 的 mtime+size 与增量日志最大批次名。日志追加（O9）不改变
 * index.json 的 mtime，故必须一并纳入签名，否则缓存会把局部变更当陈旧数据。
 * @param {string} root 模型库根目录
 * @returns {Promise<{fileSig: {mtimeMs: number, size: number},
 *   journal: string}|null>} 索引文件不存在/不是文件时为 null
 */
export async function getLibraryIndexSignature(root) {
  if (!root || typeof root !== 'string') return null
  const fileSig = await indexFileSig(root)
  if (!fileSig) return null
  return { fileSig, journal: await maxIndexJournalName(root) }
}

/** 清空增量日志目录（快照已包含全部变更后调用，失败只记日志）
 * @param {string} root 模型库根目录
 * @returns {Promise<void>}
 */
async function removeIndexJournal(root) {
  try {
    await fs.rm(getIndexJournalDir(root), { recursive: true, force: true })
  } catch (err) {
    logger.warn(`索引增量日志清理失败（下次合并重试）: ${errorMessage(err)}`)
  }
}

/**
 * 追加一批增量日志：写盘量正比于本次变更条目（upserts + remove），
 * 不再读取/重写整份索引。
 * @param {string} root 模型库根目录
 * @param {{upserts: any[], remove: string[]}} delta 变更批次
 * @returns {Promise<string|null>} 写入的文件名；失败返回 null
 */
async function appendIndexDelta(root, delta) {
  const dir = getIndexJournalDir(root)
  try {
    await fs.mkdir(dir)
  } catch (err) {
    if (errorCode(err) !== 'EEXIST') {
      logger.warn(`索引增量日志目录不可用（跳过写入）: ${errorMessage(err)}`)
      return null
    }
  }
  const name = nextDeltaName()
  try {
    await atomicWriteFile(path.join(dir, name), JSON.stringify(delta), {
      createDirs: false,
    })
    return name
  } catch (err) {
    logger.warn(`索引增量日志写入失败（忽略）: ${errorMessage(err)}`)
    return null
  }
}

/**
 * 读取某模型库的本地索引。
 * @param {string} root 模型库根目录
 * @returns {Promise<{models: object[], savedAt: number, durationMs: number}|null>}
 *   缺失/损坏/版本或根目录不匹配时返回 null（调用方回退全量扫描）
 */
export async function readLibraryIndex(root) {
  if (!root || typeof root !== 'string') return null
  const file = getIndexFilePath(root)
  try {
    const stat = await fs.stat(file)
    if (!stat.isFile() || stat.size > MAX_INDEX_BYTES) {
      logger.warn(`本地索引过大或不是文件，已忽略: ${file}`)
      return null
    }
    // B1：大库索引解析移出主线程（与写侧 worker 阈值对称的读路径降载）
    const parsed = await parseJsonOffThread(await fs.readFile(file, 'utf-8'))
    if (
      !parsed ||
      parsed.version !== INDEX_VERSION ||
      !samePathIgnoreCase(parsed.root, root)
    ) {
      logger.info(`本地索引版本/根目录不匹配，已忽略: ${file}`)
      return null
    }
    if (!Array.isArray(parsed.models)) return null
    const baseModels = parsed.models
      .filter(isUsableModel)
      .slice(0, MAX_INDEX_MODELS)
    // O9：快照 + 增量日志回放得出逻辑全量（快照内 journalThrough 之前的批次
    // 已并入，跳过；日志目录缺失/单个批次损坏只降级，不影响快照可用性）
    const journalThrough =
      typeof parsed.journalThrough === 'string' ? parsed.journalThrough : ''
    const journal = await readIndexJournal(root, journalThrough)
    const models = applyIndexDeltas(baseModels, journal.deltas)
    const savedAt = Number.isFinite(parsed.savedAt) ? parsed.savedAt : 0
    const durationMs = Number.isFinite(parsed.durationMs)
      ? parsed.durationMs
      : 0
    // 播种增量状态：后续局部更新用它判定 affectedDirs 移除，免去整份索引读取。
    // journalThrough 取「快照值」与「本次实际回放的最后一个批次」较大者——
    // 只推进到成功解码的批次，读取瞬时失败的批次下次仍会重试
    const appliedThrough =
      journal.applied.length > 0
        ? /** @type {string} */ (journal.applied[journal.applied.length - 1])
        : journalThrough
    setIndexState(
      root,
      buildIndexState(root, models, {
        fileSig: { mtimeMs: stat.mtimeMs, size: stat.size },
        journalThrough:
          appliedThrough > journalThrough ? appliedThrough : journalThrough,
        journalFiles: journal.names.length,
      }),
    )
    return { models, savedAt, durationMs }
  } catch (err) {
    if (errorCode(err) !== 'ENOENT')
      logger.warn(`本地索引读取失败（忽略）: ${errorMessage(err)}`)
    // 读取失败：丢弃该根缓存状态，避免用陈旧 id 映射做增量移除判定
    setIndexState(root, null)
    return null
  }
}

/**
 * 写入某模型库的本地索引（全量扫描完成后调用）。
 * @param {string} root 模型库根目录
 * @param {{models: object[], durationMs?: number}} payload 装饰后的模型列表与扫描耗时
 * @returns {Promise<boolean>} 是否写入成功（失败不影响扫描结果）
 */
export async function writeLibraryIndex(root, payload) {
  const models = payload?.models
  if (!root || typeof root !== 'string' || !Array.isArray(models)) return false
  if (models.length > MAX_INDEX_MODELS) {
    logger.warn(`本地索引模型数超限（${models.length}），跳过写入`)
    return false
  }
  // 全量扫描结果是完整快照，优先于此前排队的局部更新；清掉同根待合并项，
  // 避免旧局部 affectedDirs 在完整索引写入后又删除新记录
  clearQueuedIndexUpdates(root)
  const durationMs =
    typeof payload.durationMs === 'number' &&
    Number.isFinite(payload.durationMs)
      ? payload.durationMs
      : 0
  return serializeIndexTask(async () => {
    // O9：全量快照覆盖此前的全部增量批次——把目录内最大 delta 名记为
    // journalThrough（即使随后清理日志失败，旧批次也不会被重复回放）
    const journalThrough = await maxIndexJournalName(root)
    const ok = await writeIndexBody(root, models, durationMs, journalThrough)
    if (ok) await removeIndexJournal(root)
    return ok
  })
}

/**
 * 清理某根目录待合并的局部索引更新（全量扫描覆盖时调用）。
 * @param {string} root 模型库根目录
 */
function clearQueuedIndexUpdates(root) {
  if (!root) return
  const key = String(root).toLowerCase()
  const entry = pendingIndexUpdates.get(key)
  if (!entry) return
  if (entry.timer) clearTimeout(entry.timer)
  pendingIndexUpdates.delete(key)
}

/**
 * 序列化模型数组并计算内容指纹（OPT-03）：
 * - 大库交给 JSON worker，避免主线程长时间 stringify；
 * - 指纹只覆盖 version/root/模型数组，不含 savedAt/durationMs，使“内容未变”
 *   能稳定跳过写盘。
 * @param {string} root 模型库根目录
 * @param {object[]} models 装饰后的模型数组
 * @returns {Promise<{text: string, bytes: number, hash: string}>}
 */
async function serializeIndexModels(root, models) {
  const hashPrefix = `${INDEX_VERSION}\u0000${String(root).toLowerCase()}\u0000`
  if (models.length >= indexWorkerThreshold) {
    return serializeJsonOffThread(models, { hash: true, hashPrefix })
  }
  const text = JSON.stringify(models)
  return {
    text,
    bytes: Buffer.byteLength(text, 'utf-8'),
    hash: createHash('sha256').update(hashPrefix).update(text).digest('hex'),
  }
}

/**
 * 索引体统一写入（大小上限 + 内容指纹去重 + 原子写；失败只记日志）。
 * 文件格式保持 {version, root, savedAt, durationMs, models}，并记录
 * journalThrough（该快照已并入的最大增量批次名）；为复用模型数组序列化
 * 结果，前后缀在外部拼接，避免二次 stringify。
 * @param {string} root 模型库根目录
 * @param {object[]} models 模型数组
 * @param {number} durationMs 扫描耗时
 * @param {string} [journalThrough] 本快照已包含的最大 delta 文件名
 * @returns {Promise<boolean>} 是否写入/确认已是最新
 */
async function writeIndexBody(root, models, durationMs, journalThrough = '') {
  try {
    const serialized = await serializeIndexModels(root, models)
    if (serialized.bytes > MAX_INDEX_BYTES - 512) {
      logger.warn('本地索引超过大小上限，跳过写入（不影响扫描）')
      return false
    }
    const key = String(root).toLowerCase()
    if (lastWrittenHash.get(key) === serialized.hash) {
      // 指纹一致：内容已是最新；仅当索引文件仍存在且大小未变时跳过，
      // 文件被外部删除/截断则重写（同尺寸内容篡改仍由读取侧校验兜底）
      try {
        const stat = await fs.stat(getIndexFilePath(root))
        if (stat.isFile() && stat.size === lastWrittenSize.get(key)) {
          seedIndexStateAfterWrite(root, models, journalThrough, {
            mtimeMs: stat.mtimeMs,
            size: stat.size,
          })
          return true
        }
      } catch {
        /* 文件不存在：继续写 */
      }
    }
    const savedAt = Date.now()
    const prefix =
      `{"version":${INDEX_VERSION},"root":${JSON.stringify(root)},` +
      `"savedAt":${savedAt},"durationMs":${durationMs},` +
      `"journalThrough":${JSON.stringify(journalThrough)},"models":`
    const bytes = Buffer.byteLength(prefix, 'utf-8') + serialized.bytes + 1
    if (bytes > MAX_INDEX_BYTES) {
      logger.warn('本地索引超过大小上限，跳过写入（不影响扫描）')
      return false
    }
    const text = `${prefix}${serialized.text}}`
    // OPT-14/O5 对齐：非递归确保 .modelvault（根离线时 mkdir 失败 → 跳过
    // 写入，绝不通过 recursive mkdir 把根目录树重建到失效路径），随后
    // createDirs=false 原子写
    // 目录锚定写入入参的 root（而非当前激活根）：根离线时 mkdir 失败 →
    // 跳过写入（绝不通过 recursive mkdir 把根目录树重建到失效路径）
    try {
      await fs.mkdir(path.join(root, DATA_DIR))
    } catch (err) {
      if (errorCode(err) !== 'EEXIST') {
        logger.warn(`本地索引目录不可用，跳过写入: ${errorMessage(err)}`)
        return false
      }
    }
    await atomicWriteFile(getIndexFilePath(root), text, { createDirs: false })
    lastWrittenHash.set(key, serialized.hash)
    lastWrittenSize.set(key, bytes)
    // 写入成功后按新文件签名播种增量状态：紧随其后的局部更新可直接用
    // id 映射判定移除，无需再读一遍整份索引
    try {
      const stat = await fs.stat(getIndexFilePath(root))
      seedIndexStateAfterWrite(root, models, journalThrough, {
        mtimeMs: stat.mtimeMs,
        size: stat.size,
      })
    } catch {
      setIndexState(root, null)
    }
    return true
  } catch (err) {
    logger.warn(`本地索引写入失败（不影响扫描）: ${errorMessage(err)}`)
    return false
  }
}

/**
 * 完整快照落盘后播种增量状态（日志计量归零：调用方随即将清空日志目录）。
 * @param {string} root 模型库根目录
 * @param {object[]} models 快照内模型
 * @param {string} journalThrough 快照已包含的最大 delta 名
 * @param {{mtimeMs: number, size: number}} fileSig 新文件签名
 */
function seedIndexStateAfterWrite(root, models, journalThrough, fileSig) {
  setIndexState(
    root,
    buildIndexState(root, models, {
      fileSig,
      journalThrough,
      journalFiles: 0,
    }),
  )
}

/**
 * 局部索引写入合并入队（OPT-03/O9）：短窗口内多个局部扫描/变更只写一份
 * 增量日志（不再读改写整份 index.json），降低大库频繁局部变更的读写放大。
 * 语义与 updateLibraryIndex 一致（最后一次 upsert 覆盖同 id，remove 优先）。
 * @param {string} root 模型库根目录
 * @param {{upsertModels?: object[], removeIds?: string[],
 *   affectedDirs?: string[]|null, excludeDirs?: string[]}} payload 局部变更
 * @returns {boolean} 是否成功入队
 */
export function queueLibraryIndexUpdate(root, payload = {}) {
  if (!root || typeof root !== 'string') return false
  const key = String(root).toLowerCase()
  let entry = pendingIndexUpdates.get(key)
  if (!entry) {
    entry = {
      root,
      upserts: new Map(),
      removeIds: new Set(),
      affectedDirs: null,
      excludeDirs: null,
      timer: null,
      firstQueuedAt: Date.now(),
    }
    pendingIndexUpdates.set(key, entry)
  }
  const removeSet = new Set(
    (Array.isArray(payload.removeIds) ? payload.removeIds : [])
      .map((id) => String(id).toLowerCase())
      .filter(Boolean),
  )
  for (const model of Array.isArray(payload.upsertModels)
    ? payload.upsertModels
    : []) {
    if (!isUsableModel(model)) continue
    const idLower = String(/** @type {{id: string}} */ (model).id).toLowerCase()
    entry.upserts.set(idLower, model)
    entry.removeIds.delete(idLower)
  }
  for (const idLower of removeSet) {
    entry.removeIds.add(idLower)
    entry.upserts.delete(idLower)
  }
  if (Array.isArray(payload.affectedDirs)) {
    entry.affectedDirs = entry.affectedDirs || new Set()
    for (const dir of payload.affectedDirs) {
      if (typeof dir === 'string') entry.affectedDirs.add(dir)
    }
  }
  // B5：合并窗内多批次的失败子树一并累积（语义：这些子树一律不移除）
  if (Array.isArray(payload.excludeDirs)) {
    entry.excludeDirs = entry.excludeDirs || new Set()
    for (const dir of payload.excludeDirs) {
      if (typeof dir === 'string') entry.excludeDirs.add(dir)
    }
  }
  if (entry.timer) clearTimeout(entry.timer)
  const elapsed = Date.now() - entry.firstQueuedAt
  const delay = Math.max(
    0,
    Math.min(indexUpdateDebounceMs, INDEX_UPDATE_MAX_WAIT_MS - elapsed),
  )
  entry.timer = unrefTimeout(() => {
    entry.timer = null
    pendingIndexUpdates.delete(key)
    void updateLibraryIndex(root, payloadFromEntry(entry))
  }, delay)
  return true
}

/**
 * 将合并队列条目转换为 updateLibraryIndex 载荷
 * @param {IndexUpdateEntry} entry 合并队列条目
 */
function payloadFromEntry(entry) {
  return {
    upsertModels: [...entry.upserts.values()],
    removeIds: [...entry.removeIds],
    affectedDirs: entry.affectedDirs ? [...entry.affectedDirs] : null,
    excludeDirs: entry.excludeDirs ? [...entry.excludeDirs] : null,
  }
}

/**
 * 强制 worker 序列化路径（仅供单元测试使用；0 表示所有写入走 worker）
 * @param {number} count 阈值
 */
export function setIndexWorkerThresholdForTests(count) {
  indexWorkerThreshold =
    Number.isFinite(count) && count >= 0 ? count : INDEX_WORKER_THRESHOLD
}

/** 清理索引写入缓存/合并队列（仅供单元测试隔离使用） */
export function resetIndexWriteStateForTests() {
  lastWrittenHash.clear()
  lastWrittenSize.clear()
  indexStates.clear()
  lastDeltaStamp = 0
  lastRemoveScanVisits = 0
  for (const entry of pendingIndexUpdates.values()) {
    if (entry.timer) clearTimeout(entry.timer)
  }
  pendingIndexUpdates.clear()
  indexWorkerThreshold = INDEX_WORKER_THRESHOLD
  indexUpdateDebounceMs = INDEX_UPDATE_DEBOUNCE_MS
}

/** 当前待合并的根目录数量（仅供单元测试使用） */
export function getQueuedIndexUpdateCountForTests() {
  return pendingIndexUpdates.size
}

/**
 * 最近一次增量更新的移除判定遍历的 id 映射条数（仅供单元测试使用）：
 * 仅显式 removeIds 的更新按集合直接判定，应为 0；带受影响子树时等于
 * 当时的 id 映射规模。用于锁定「删除路径不再全表扫描」这一性能约束。
 * @returns {number} 遍历条数
 */
export function getLastRemoveScanVisitsForTests() {
  return lastRemoveScanVisits
}

/**
 * 取某根的增量状态：命中且索引文件未被外部改写时直接复用；
 * 否则完整读取一次（顺带回放日志并播种状态）。索引缺失/损坏返回 null。
 * @param {string} root 模型库根目录
 * @returns {Promise<IndexState|null>}
 */
async function ensureIndexState(root) {
  const sig = await indexFileSig(root)
  if (!sig) {
    setIndexState(root, null)
    return null
  }
  const cached = getIndexState(root)
  if (cached && sameFileSig(cached.fileSig, sig)) return cached
  const snapshot = await readLibraryIndex(root)
  if (!snapshot) {
    setIndexState(root, null)
    return null
  }
  // readLibraryIndex 成功时已播种状态；此处防御性兜底（例如状态被并发淘汰）
  return getIndexState(root)
}

/**
 * 把增量日志合并为完整快照并清空日志（compaction）：
 * 读取「快照 + 日志」的逻辑全量 → 整份写入 → 删除日志目录。
 * 合并后索引文件与逻辑视图一致，下次启动无需回放。
 * @param {string} root 模型库根目录
 * @returns {Promise<boolean>} 是否完成合并（失败保留日志，读取侧仍可回放）
 */
async function compactIndex(root) {
  try {
    // 合并前先取「已并入快照」的批次名：日志回放只处理其后的批次
    const through = getIndexState(root)?.journalThrough || ''
    const snapshot = await readLibraryIndex(root)
    if (!snapshot) return false
    const ok = await writeIndexBody(
      root,
      snapshot.models,
      snapshot.durationMs,
      through,
    )
    if (ok) await removeIndexJournal(root)
    return ok
  } catch (err) {
    logger.warn(`本地索引增量日志合并失败（保留待下次）: ${errorMessage(err)}`)
    return false
  }
}

/**
 * 增量维护本地索引（O8/O9）：局部扫描/删除后把变化追加为一条增量日志，
 * 写盘量正比于本次变更条目，不再读整份索引、不再整库重写。
 * 日志累计到阈值或退出收尾时合并为完整快照（compactIndex）。
 * 仅基于已存在的有效索引做增量——索引缺失/损坏时不凭空创建
 * （局部数据不足以构成完整库快照，交由下一次全量扫描重建）。
 * @param {string} root 模型库根目录
 * @param {{upsertModels?: object[], removeIds?: string[],
 *   affectedDirs?: string[]|null, excludeDirs?: string[]|null}} payload
 *   upsertModels 新增/更新的装饰模型；removeIds 需移除的模型绝对路径；
 *   affectedDirs 本次扫描覆盖的相对子树（这些目录内未出现在 upsertModels
 *   的旧记录会被移除，语义与渲染层局部合并一致）；
 *   excludeDirs（B5）受影响集合内应排除的子树——读取失败的目录：其旧记录
 *   保留不移除（本次未能扫描不等于已删除）
 * @returns {Promise<boolean>} 是否完成写入（索引缺失/失败返回 false）
 */
export async function updateLibraryIndex(root, payload = {}) {
  if (!root || typeof root !== 'string') return false
  return serializeIndexTask(async () => {
    lastRemoveScanVisits = 0
    try {
      const state = await ensureIndexState(root)
      if (!state) return false
      const removeSet = new Set(
        (Array.isArray(payload.removeIds) ? payload.removeIds : [])
          .map((id) => String(id).toLowerCase())
          .filter(Boolean),
      )
      const upserts = /** @type {any[]} */ (
        (Array.isArray(payload.upsertModels)
          ? payload.upsertModels
          : []
        ).filter(isUsableModel)
      )
      const upsertIds = new Set(upserts.map((m) => String(m.id).toLowerCase()))
      const affectedDirs = Array.isArray(payload.affectedDirs)
        ? payload.affectedDirs
        : null
      const excludeDirs = Array.isArray(payload.excludeDirs)
        ? payload.excludeDirs
        : null
      // 移除集合 = 显式 removeIds（仅索引内存在的，写入不存在的 id 无意义）
      // + 受影响子树内本次未出现在 upserts 的旧记录（excludeDirs 保护失败子树）。
      // 旧实现在整份模型数组上做同一判定，这里靠 id→relDir 轻量映射完成
      const remove = []
      if (!affectedDirs) {
        // 仅显式 removeIds（删除/改名等）：候选集就是 removeSet，直接按集合
        // 判定即可——原本遍历全部 id 映射时，除少量命中外其余条目都会在
        // 「无受影响子树」分支空转，万级库下每次 delta 写入白付一次 O(n) 扫描
        lastRemoveScanVisits = 0
        for (const idLower of removeSet) {
          if (upsertIds.has(idLower)) continue
          if (state.ids.has(idLower)) remove.push(idLower)
        }
      } else {
        // 子树移除：需要逐条比较 relDir，只能遍历 id 映射（excludeDirs 保护
        // 本次读取失败、未能确认删除的子树）
        lastRemoveScanVisits = state.ids.size
        for (const [idLower, relDir] of state.ids) {
          if (upsertIds.has(idLower)) continue
          if (removeSet.has(idLower)) {
            remove.push(idLower)
            continue
          }
          if (excludeDirs && isRelDirInScope(relDir, excludeDirs)) continue
          if (isRelDirInScope(relDir, affectedDirs)) remove.push(idLower)
        }
      }
      if (remove.length === 0 && upserts.length === 0) return true
      // 结果条数按「现有 - 移除 + 全新 id」估算（同 id 的 upsert 是替换，不增长）
      let added = 0
      for (const model of upserts) {
        if (!state.ids.has(String(model.id).toLowerCase())) added += 1
      }
      if (state.ids.size - remove.length + added > MAX_INDEX_MODELS) {
        logger.warn('本地索引增量更新超限，跳过写入')
        return false
      }
      const name = await appendIndexDelta(root, { upserts, remove })
      if (!name) return false
      // 状态推进：日志计量与 id 映射（与回放语义一致——upsert 覆盖同 id）
      for (const idLower of remove) state.ids.delete(idLower)
      for (const model of upserts) {
        state.ids.set(
          String(model.id).toLowerCase(),
          typeof model.relDir === 'string'
            ? model.relDir
            : relDirFromId(root, model.id),
        )
      }
      state.journalFiles += 1
      state.journalEntries += upserts.length + remove.length
      if (name > state.journalThrough) state.journalThrough = name
      // 达到阈值即合并为完整快照（LSM compaction），把读放大摊到偶发动作
      if (
        state.journalFiles >= INDEX_JOURNAL_COMPACT_FILES ||
        state.journalEntries >= INDEX_JOURNAL_COMPACT_ENTRIES
      ) {
        await compactIndex(root)
      }
      return true
    } catch (err) {
      logger.warn(`本地索引增量更新失败（忽略）: ${errorMessage(err)}`)
      return false
    }
  })
}
