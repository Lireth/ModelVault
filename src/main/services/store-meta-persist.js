import fs from 'node:fs/promises'
import path from 'node:path'
import logger from '../logger'
import {
  isSettledWithin,
  samePathIgnoreCase,
  unrefTimeout,
  backoffMs,
} from '../utils'
import { atomicWriteFile } from './atomic-write'
import { getLastStoreSaveError, notifyStoreSaveError } from './store-events'
import { isUnsafeModelKey } from './store-meta-normalize'
import { removeJournalDir } from './store-meta-journal'
import { metaState } from './store-meta-state'
import { serializeJsonOffThread } from './json-serializer'
import {
  getCurrentRoot,
  getDataDir,
  getDataFilePath,
  getJournalDir,
} from './store-paths'
import { errorCode, errorMessage } from '../../shared/error-text'

/**
 * 关联存储落盘链（O5/O1 自 store-meta.js 拆出）：
 * 防抖保存（SAVE_DELAY）→ 统一写盘入口 runSave → 增量日志或全量快照：
 * - 背景保存只写变化键的增量日志（.modelvault/journal/），累计条目达到
 *   随快照体积自适应的合并阈值（200~1000 条）时自动合并为紧凑快照并清空日志；
 * - 写盘并发排队：写盘进行中收到的新请求登记 pendingSave/pendingSnapshot，
 *   完成后补写一次，绝不丢失；
 * - 库目录离线（被移动/盘符未挂载）时跳过序列化与写盘，脏数据保留在内存
 *   并安排恢复后的自动补写——绝不重建模型根目录树（O5）；
 * - 写盘异常（EPERM/EBUSY 等瞬时占用，OPT-15）与离线同属「暂时不可写」：
 *   同样自动重试（指数退避封顶 5 分钟，连续超限后暂停），成功后计数归零；
 * - 恢复屏障窗口（saveSuppressedRoot，B-02/#152，按根作用域）内丢弃保存
 *   请求：旧内存不得写回刚恢复的文件。
 */

/** 防抖落盘延迟（ms） */
const SAVE_DELAY = 500

/**
 * 增量日志合并阈值（O5/PERF）：背景保存累计的脏键/日志条目达到阈值即写一次
 * 全量快照并清空日志；退出、备份、切库、备份恢复等路径强制快照。
 *
 * 阈值随快照体积自适应：固定 200 条时，单位编辑的摊还写盘量 = 快照字节 / 200，
 * 大库（数 MB 快照）相当于每次编辑额外多写数十 KB。这里按「上次快照字节数 ÷
 * 单次编辑摊销预算」换算，使摊还量稳定在预算量级；小库仍按下限 200 条
 * （避免日志文件过多），超大库封顶 1000 条（避免快照长期不合并、回放变慢）。
 * 快照体积未知（首次快照前）时取下限。
 */
const JOURNAL_COMPACT_ENTRIES_MIN = 200
const JOURNAL_COMPACT_ENTRIES_MAX = 1000
/** 单次编辑允许摊还的快照写盘预算（字节） */
const JOURNAL_COMPACT_BYTES_PER_ENTRY = 8 * 1024

/**
 * 计算当前库的增量日志合并阈值：快照越大，允许累计的日志条目越多，
 * 保证「每次编辑摊还的快照写盘量」不随库规模增长。
 * @param {number} [snapshotBytes] 上次快照文本字节数（缺省读内存状态）
 * @returns {number} 合并阈值（条目数，夹在 200~1000）
 */
export function computeJournalCompactThreshold(
  snapshotBytes = metaState.snapshotBytes,
) {
  const bytes =
    Number.isFinite(snapshotBytes) && snapshotBytes > 0 ? snapshotBytes : 0
  const entries = Math.ceil(bytes / JOURNAL_COMPACT_BYTES_PER_ENTRY)
  return Math.min(
    JOURNAL_COMPACT_ENTRIES_MAX,
    Math.max(JOURNAL_COMPACT_ENTRIES_MIN, entries),
  )
}

/**
 * 全量快照超过该模型数时把 JSON.stringify 移入序列化线程（OPT-03）：
 * 大库快照可达数十 MB，主线程同步序列化会造成窗口/进度条卡顿。
 */
const SNAPSHOT_WORKER_THRESHOLD = 2000
/** 快照 worker 阈值（测试可注入 0 强制走 worker） */
let snapshotWorkerThreshold = SNAPSHOT_WORKER_THRESHOLD

/**
 * 注入快照 worker 阈值（仅供单元测试使用；生产代码严禁调用）
 * @param {number} count 模型数阈值
 */
export function setSnapshotWorkerThresholdForTests(count) {
  snapshotWorkerThreshold =
    Number.isFinite(count) && count >= 0 ? count : SNAPSHOT_WORKER_THRESHOLD
}

/**
 * 根目录可用性探测缓存（O5）的有效期：只缓存「可用」结果，避免正常落盘前
 * 每次都 stat；离线时不缓存负结果，库恢复后下一次保存立即生效。
 */
const ROOT_PROBE_TTL_MS = 1000
/** 离线跳过后自动重试落盘的间隔（ms）：库恢复可用时无需用户再次编辑即可补写 */
const OFFLINE_RETRY_MS = 10000
/**
 * 写盘异常自动重试的起始间隔（ms）与退避上限（OPT-15）：杀毒/索引器占用
 * store.json（EPERM/EBUSY）等瞬时故障与离线同属「暂时不可写」，同样自动
 * 补写；指数退避（10s 起）封顶 5 分钟，防止长期占用时的无限刷日志。
 */
const SAVE_RETRY_BASE_MS = 10000
const SAVE_RETRY_MAX_MS = 5 * 60 * 1000
/** 写盘异常连续失败自动重试上限：超过后暂停（修改保留在内存，编辑/退出仍会尝试） */
const SAVE_RETRY_MAX_FAILURES = 6

/**
 * 快照写入前的磁盘空间保留余量（O2）：除快照本体与临时文件的峰值占用外，
 * 再预留一段空间给增量日志/库设置/日志文件，避免「刚好写完快照就把盘写满」。
 */
const SNAPSHOT_SPACE_RESERVE_BYTES = 8 * 1024 * 1024

/**
 * 是否为磁盘空间类失败（O2）：ENOSPC/EDQUOT 与 EPERM/EBUSY 等瞬时占用不同，
 * 退避重试通常无意义（空间不会自己变多），需要单独降级为「等待用户释放」。
 * @param {unknown} err 捕获的异常
 * @returns {boolean}
 */
function isDiskSpaceError(err) {
  const code = errorCode(err)
  return code === 'ENOSPC' || code === 'EDQUOT'
}

/**
 * 快照写入前的磁盘空间预检（O2）：所需空间按「快照文本字节数 × 2」
 * （临时文件与旧快照并存期间的峰值）加保留余量估算。
 * statfs 在个别文件系统/平台上不可用时不做拦截（交由写入失败路径兜底），
 * 因此本检查只会提前拦下必然失败的写入，不会误伤正常写盘。
 * @param {string} dir 写入目标目录
 * @param {number} bytes 待写入内容的字节数
 * @returns {Promise<boolean>} 空间充足（或无法判定）时为 true
 */
async function hasSpaceForSnapshot(dir, bytes) {
  try {
    const stats = await fs.statfs(dir)
    const free = Number(stats.bavail) * Number(stats.bsize)
    return free >= bytes * 2 + SNAPSHOT_SPACE_RESERVE_BYTES
  } catch {
    return true
  }
}

/** 重试基准间隔（测试可注入缩小；生产代码严禁调用注入器） */
let saveRetryBaseMs = SAVE_RETRY_BASE_MS

/**
 * 注入写盘异常重试的基准间隔（指数退避由此起算；仅供单元测试使用）
 * @param {number} ms 毫秒
 */
export function setSaveRetryDelayForTests(ms) {
  saveRetryBaseMs = Number.isFinite(ms) && ms >= 0 ? ms : SAVE_RETRY_BASE_MS
}

/**
 * 当前模型根目录是否可用（O5/OPT-14 共享写链门禁）：
 * 离线库跳过落盘，不重建目录树。成功结果短 TTL 缓存（ROOT_PROBE_TTL_MS）；
 * 失败不缓存——每次写入重新探测。与各写入点的「非递归 mkdir」配合构成
 * 双保险：即便门禁通过后根目录恰好消失，非递归 mkdir 也只是失败（ENOENT）
 * 而非把整棵根目录树重建到失效路径。
 */
async function isCurrentRootAvailable() {
  const root = getCurrentRoot()
  if (!root) return false
  const now = Date.now()
  if (
    metaState.rootProbe.root === root &&
    now - metaState.rootProbe.at < ROOT_PROBE_TTL_MS
  ) {
    return true
  }
  try {
    const stat = await fs.stat(root)
    if (!stat.isDirectory()) return false
    metaState.rootProbe = { root, at: now }
    return true
  } catch {
    return false
  }
}

/**
 * 确保库关联存储下的子目录存在（OPT-14 共享原语，供封面/缩略图/civ 缓存
 * 写入点复用）：根可用性门禁 + 两层非递归 mkdir（.modelvault → 子目录）。
 * 根离线时返回 false 且绝不重建目录树；门禁与 mkdir 之间根恰好消失时，
 * 非递归 mkdir 失败（ENOENT）同样返回 false——双保险下不存在任何能
 * 在失效路径重建目录树的代码路径。
 * @param {string} dir 目标子目录绝对路径（须位于当前根的 .modelvault 下）
 * @returns {Promise<boolean>} 子目录可用时为 true
 */
export async function ensureLibrarySubdir(dir) {
  if (!(await isCurrentRootAvailable())) return false
  try {
    await fs.mkdir(getDataDir())
  } catch (err) {
    if (errorCode(err) !== 'EEXIST') return false
  }
  try {
    await fs.mkdir(dir)
  } catch (err) {
    if (errorCode(err) !== 'EEXIST') return false
  }
  return true
}

/**
 * 确保 .modelvault 已存在（O5）：使用非递归 mkdir——父目录（模型根）离线时
 * 返回 ENOENT 而不是被 recursive 重建；调用方随后以 createDirs=false 原子写。
 * @returns {Promise<boolean>} 目录可用时为 true
 */
async function ensureDataDir() {
  try {
    await fs.mkdir(getDataDir())
    return true
  } catch (err) {
    if (errorCode(err) === 'EEXIST') return true
    logger.warn(`关联存储目录不可用，已跳过元数据落盘: ${errorMessage(err)}`)
    return false
  }
}

/**
 * 恢复屏障判定（#152，与设置侧 librarySaveSuppressedRoot 同口径）：
 * 仅当 root 为被抑制的根（即恢复目标 = 当前激活根）时生效——按根作用域
 * 保证恢复到其他库、或窗口中途切库后，当前激活根的保存照常调度。
 * @param {string | null} root 待判定的根目录（写盘目标根）
 * @returns {boolean} 该根处于恢复屏障窗口内时为 true
 */
export function isMetaSaveSuppressed(root) {
  return (
    !!root &&
    !!metaState.saveSuppressedRoot &&
    samePathIgnoreCase(root, metaState.saveSuppressedRoot)
  )
}

/** 离线跳过后安排一次自动重试（库恢复可用时自动补写内存中的修改） */
function scheduleOfflineRetry() {
  if (metaState.offlineRetryTimer || isMetaSaveSuppressed(getCurrentRoot()))
    return
  metaState.offlineRetryTimer = unrefTimeout(() => {
    metaState.offlineRetryTimer = null
    // 屏障按触发时刻的当前根判定：窗口中途切库后，新根的补写照常进行
    if (getCurrentRoot() && !isMetaSaveSuppressed(getCurrentRoot())) {
      saveStoreDeltaNow().catch(notifyStoreSaveError)
    }
  }, OFFLINE_RETRY_MS)
}

export function clearOfflineRetry() {
  if (!metaState.offlineRetryTimer) return
  clearTimeout(metaState.offlineRetryTimer)
  metaState.offlineRetryTimer = null
}

/**
 * 写盘异常后的自动重试（OPT-15）：与离线补写共用 offlineRetryTimer 单飞，
 * 按连续失败次数指数退避（SAVE_RETRY_BASE_MS 起，SAVE_RETRY_MAX_MS 封顶），
 * 连续超过 SAVE_RETRY_MAX_FAILURES 次后暂停自动重试——修改仍保留在内存，
 * 用户下次编辑（scheduleSave）与退出落盘路径仍会尝试写入。
 */
function scheduleSaveRetry() {
  metaState.saveRetryFailures += 1
  if (metaState.saveRetryFailures === SAVE_RETRY_MAX_FAILURES + 1) {
    logger.warn(
      `元数据写盘连续失败 ${SAVE_RETRY_MAX_FAILURES} 次，已暂停自动重试（修改保留在内存，恢复后重新编辑或退出时仍会落盘）`,
    )
  }
  if (metaState.saveRetryFailures > SAVE_RETRY_MAX_FAILURES) return
  if (metaState.offlineRetryTimer || isMetaSaveSuppressed(getCurrentRoot()))
    return
  const delay = backoffMs(
    saveRetryBaseMs,
    metaState.saveRetryFailures,
    SAVE_RETRY_MAX_MS,
  )
  metaState.offlineRetryTimer = unrefTimeout(() => {
    metaState.offlineRetryTimer = null
    if (getCurrentRoot() && !isMetaSaveSuppressed(getCurrentRoot())) {
      saveStoreDeltaNow().catch(notifyStoreSaveError)
    }
  }, delay)
}

/** 防抖保存：短时间内多次修改只落盘一次 */
export function scheduleSave() {
  // O1 fail-closed：关联存储暂不可读（I/O 读取失败）时丢弃调度——内存
  // 快照基于空基线，落盘会用空数据覆盖磁盘上的真实 store.json
  if (metaState.loadUnavailable) return
  // 恢复屏障窗口内不调度：定时器携带的是恢复前的旧内存（按当前激活根判定，
  // 恢复到其他库或窗口中途切库后本根保存不受影响，#152）
  if (isMetaSaveSuppressed(getCurrentRoot())) return
  if (metaState.saveTimer) clearTimeout(metaState.saveTimer)
  // 记录调度时的根目录（A6）：定时器触发时若根已切换，本次防抖携带的
  // 是旧根数据，直接落盘会写进新根目录的 store.json（跨库污染）——丢弃。
  // 正常流程下切库前已由 switchDataRoot 静止写盘链，此处为兜底
  const scheduledRoot = getCurrentRoot()
  metaState.saveTimer = setTimeout(() => {
    metaState.saveTimer = null
    // 大小写不敏感同根判定（单一实现见 utils.samePathIgnoreCase）：
    // 根仅大小写变化（对话框与设置文件对同一目录的两种拼写）不是跨库
    // 切换，不应误判丢弃——数据不丢，但本次修改会延迟到下一次变更才落盘
    if (!samePathIgnoreCase(getCurrentRoot(), scheduledRoot)) {
      logger.warn('丢弃跨根目录的迟到防抖保存（数据已在切库前落盘）')
      return
    }
    // O5：防抖保存只落「变化键」增量日志，不再每次全量 pretty 序列化；
    // 达到阈值/退出/备份/切库时由写盘链合并为紧凑快照
    saveStoreDeltaNow().catch(notifyStoreSaveError)
  }, SAVE_DELAY)
}

/**
 * 写全量快照（O5：紧凑 JSON，不再 pretty 缩进）+ 清空增量日志。
 * 快照携带 journalSeq：即使快照成功后清理日志失败，加载时也会跳过
 * seq ≤ snapshotSeq 的旧批次，不会用旧 delta 回滚快照内容。
 * @param {string} rootAtStart 发起本次保存时的根目录（OPT-19 同根守卫判据）
 */
async function writeSnapshot(rootAtStart) {
  // 调用方 runSave 已校验内存数据存在；防御性早退与 runSave 同一口径
  if (!metaState.data) return false
  if (!(await ensureDataDir())) return false
  // OPT-19 同根守卫：切库 flush 超时放弃后，挂起的写入会在根目录切换后
  // 续跑——此时 getDataFilePath() 已指向新根而 metaState.data 仍是旧根
  // 数据（loadData 尚未完成），直接写入会把旧库标注写进新库的 store.json。
  // 目标路径显式固定为守卫通过时的取值，后续 await 期间切根也不漂移
  if (!samePathIgnoreCase(getCurrentRoot(), rootAtStart)) {
    logger.warn('写盘期间根目录已切换，丢弃本次快照写入（防跨库污染）')
    return false
  }
  const dataFile = getDataFilePath()
  // 版本快照必须在序列化/写盘之前捕获：序列化与写盘 await 期间若有新变更，
  // dirtyKeys 不能整体清空（否则丢失尚未落盘的修改）
  const versionAtWrite = metaState.mutationVersion
  const payload = {
    version: 1,
    models: metaState.data.models,
    journalSeq: metaState.journalSeq,
  }
  // OPT-03：大库全量快照序列化交给 worker，避免主进程长时间阻塞
  const text =
    Object.keys(metaState.data.models).length >= snapshotWorkerThreshold
      ? (await serializeJsonOffThread(payload)).text
      : JSON.stringify(payload)
  // O2 空间预检：磁盘已无足够空间时直接降级为「保留在内存 + 明确提示」，
  // 不再把一版必然失败的快照写进去（半写临时文件还会挤占所剩无几的空间）
  const snapshotBytes = Buffer.byteLength(text)
  if (!(await hasSpaceForSnapshot(getDataDir(), snapshotBytes))) {
    metaState.diskFull = true
    notifyStoreSaveError(
      new Error(
        '磁盘空间不足，标注数据尚未写入模型库；请释放磁盘空间后继续编辑或重新打开模型库以自动补写',
      ),
    )
    return false
  }
  // createDirs=false（O5）：目录已由 ensureDataDir 确认，写入阶段绝不重建根目录树
  await atomicWriteFile(dataFile, text, { createDirs: false })
  // 写盘 await（fsync/rename 退避）期间根目录同样可能已切换：收尾的状态
  // 变更与日志目录清理只允许作用于写入时的同一根——否则会清掉新根刚回放
  // 过的增量日志（快照自身已写入旧根路径，内容一致，无需收尾）
  if (!samePathIgnoreCase(getCurrentRoot(), rootAtStart)) {
    logger.warn('快照写盘期间根目录已切换，跳过收尾状态变更（防跨库污染）')
    return true
  }
  metaState.hasSnapshot = true
  metaState.journalEntryCount = 0
  // 记录快照体积：下一次增量日志合并阈值按它换算（大库不在 200 条就整库重写）
  metaState.snapshotBytes = snapshotBytes
  if (metaState.mutationVersion === versionAtWrite) metaState.dirtyKeys.clear()
  // O2：落盘成功即解除空间不足降级（用户释放空间后的首次写盘恢复常态）
  metaState.diskFull = false
  await removeJournalDir()
  return true
}

/**
 * 写一批增量日志（O5）：只序列化自上次快照以来发生变化的键。
 * 每个批次经 atomicWriteFile 原子落盘（独立文件），避免 append 半行；
 * seq 单调递增，快照合并后旧批次按代际跳过。
 * @param {string[]} keys 脏键列表
 * @param {string} rootAtStart 发起本次保存时的根目录（OPT-19 同根守卫判据）
 */
async function writeDeltaJournal(keys, rootAtStart) {
  // 调用方 runSave 已校验内存数据存在；防御性早退与 runSave 同一口径
  if (!metaState.data) return false
  // 版本快照与 writeSnapshot 同一口径（#154）：ensureDataDir 的 await 期间
  // 可能有新脏键登记，空批次收尾不得无条件清空 dirtyKeys（否则对应变更
  // 永不落盘，重载/重启即丢失）
  const versionAtWrite = metaState.mutationVersion
  if (!(await ensureDataDir())) return false
  const seq = metaState.journalSeq + 1
  const entries = []
  /** 写入内容对应的元数据引用：写盘期间被再次修改的键必须保留为脏 */
  const written = new Map()
  for (const key of keys) {
    if (isUnsafeModelKey(key)) continue
    const meta = metaState.data.models[key] || null
    written.set(key, meta)
    entries.push(meta ? { op: 'set', key, meta } : { op: 'del', key })
  }
  if (entries.length === 0) {
    // 全批命中 isUnsafeModelKey 过滤：无可写条目。仅当目录探测等待期间无
    // 新变更时才清空脏键（与 writeSnapshot 收尾同一守卫口径，#154）——
    // await 间隙登记的新脏键必须保留，由后续落盘轮次持久化
    if (metaState.mutationVersion === versionAtWrite) {
      metaState.dirtyKeys.clear()
    }
    return true
  }
  const journalDir = getJournalDir()
  try {
    await fs.mkdir(journalDir)
  } catch (err) {
    if (errorCode(err) !== 'EEXIST') {
      logger.warn(`增量日志目录不可用，已跳过元数据落盘: ${errorMessage(err)}`)
      return false
    }
  }
  // OPT-19 同根守卫：同 writeSnapshot——目录句柄指向守卫通过时的根，
  // 挂起续跑后绝不把旧根增量写进新根的 journal/
  if (!samePathIgnoreCase(getCurrentRoot(), rootAtStart)) {
    logger.warn('写盘期间根目录已切换，丢弃本次增量日志写入（防跨库污染）')
    return false
  }
  const file = path.join(
    journalDir,
    `delta-${String(seq).padStart(12, '0')}.json`,
  )
  await atomicWriteFile(file, JSON.stringify({ seq, entries }), {
    createDirs: false,
  })
  if (!samePathIgnoreCase(getCurrentRoot(), rootAtStart)) {
    logger.warn('增量日志写盘期间根目录已切换，跳过收尾状态变更（防跨库污染）')
    return true
  }
  metaState.journalSeq = seq
  metaState.journalEntryCount += entries.length
  // O2：增量日志写入成功同样解除空间不足降级（批量删除等小写入可能仍成功）
  metaState.diskFull = false
  for (const [key, metaAtWrite] of written) {
    // 引用一致 = 写盘期间未再修改该键；否则保留脏标记，下次增量补写最新值
    if (
      metaAtWrite === null
        ? !metaState.data.models[key]
        : metaState.data.models[key] === metaAtWrite
    ) {
      metaState.dirtyKeys.delete(key)
    }
  }
  return true
}

/**
 * 写盘链尾（P0-3）：每轮 runSave（含 finally 中补写续跑的一轮）都把本轮
 * promise 续接到链尾。flushStoreSave 等待链尾即等待「本轮 + 全部补写」
 * 完成——替代旧的 setImmediate 忙轮询：挂起磁盘（死亡网络盘）上 saving
 * 永不复位时，轮询以最大频率空转烧 CPU 且无终止条件；等待真实 promise
 * 则处于挂起态（零 CPU 占用），有界等待路径超时后也仅是挂起而非自旋。
 * @type {Promise<void>}
 */
let saveChainTail = Promise.resolve()

/**
 * 单轮写盘（无链尾续接；所有调用方必须经 runSave 续链）。
 * @param {boolean} forceSnapshot 是否强制写全量快照
 */
async function runSaveOnce(forceSnapshot) {
  // 根目录在守卫前一并捕获（同根守卫判据 rootAtStart）：守卫与原先的
  // getCurrentRoot() 调用之间无任何异步间隙，取值与切换时序完全一致
  const rootAtStart = getCurrentRoot()
  if (!metaState.data || !rootAtStart || isMetaSaveSuppressed(rootAtStart))
    return
  // O1 fail-closed：暂不可读根的一切落盘（防抖/强制快照/补写）统一短路，
  // 防止空内存快照经任何入口覆盖磁盘上的真实数据
  if (metaState.loadUnavailable) {
    logger.warn('关联存储暂不可读，已跳过本轮落盘（写入保护生效中）')
    return
  }
  if (metaState.saving) {
    // 写盘进行中又有新修改：标记待补写；若其中有强制快照请求，补写也必须快照
    metaState.pendingSave = true
    metaState.pendingSnapshot = metaState.pendingSnapshot || forceSnapshot
    return
  }
  metaState.saving = true
  try {
    // OPT-19 同根守卫判据：挂起磁盘上的 stat/fsync 可阻塞数十秒，期间
    // 切库 flush 可能超时放弃并切换根目录——迟到的续跑绝不能把本次捕获的
    // 内存数据写进切换后的根目录（跨库污染），由 writeSnapshot/
    // writeDeltaJournal 按此判据丢弃（rootAtStart 已在守卫处捕获）
    // O5：库目录离线（被移动/盘符未挂载）时跳过序列化与写盘，
    // 脏数据保留在内存，并安排恢复后的自动补写——绝不重建模型根目录树
    if (!(await isCurrentRootAvailable())) {
      if (metaState.dirtyKeys.size > 0 || metaState.journalEntryCount > 0)
        scheduleOfflineRetry()
      return
    }
    const keys = [...metaState.dirtyKeys]
    let wrote = true
    if (
      forceSnapshot ||
      !metaState.hasSnapshot ||
      metaState.journalEntryCount + keys.length >=
        computeJournalCompactThreshold()
    ) {
      wrote = await writeSnapshot(rootAtStart)
    } else if (keys.length > 0) {
      wrote = await writeDeltaJournal(keys, rootAtStart)
    }
    if (wrote) {
      metaState.saveRetryFailures = 0
      clearOfflineRetry()
    } else if (
      // O2：空间不足时不做 10s 周期的自动重试（写进去必然失败，只会刷日志
      // 与制造临时文件碎片），改由用户释放空间后的下一次编辑/重开模型库触发
      !metaState.diskFull &&
      (metaState.dirtyKeys.size > 0 || metaState.journalEntryCount > 0)
    ) {
      scheduleOfflineRetry()
    }
  } catch (err) {
    // O2 空间不足专项降级：与 EPERM/EBUSY 等瞬时占用不同，退避重试不会让
    // 磁盘变空——置位 diskFull 后不再排自动重试，只保留可执行提示；脏数据
    // 仍留在内存，用户释放空间后的编辑/重开模型库会立即重试
    if (isDiskSpaceError(err)) {
      metaState.diskFull = true
      notifyStoreSaveError(
        new Error(
          `磁盘空间不足（${errorMessage(err)}），标注数据尚未写入模型库；请释放磁盘空间后继续编辑或重新打开模型库以自动补写`,
        ),
      )
      return
    }
    notifyStoreSaveError(err)
    // OPT-15：异常路径（EPERM/EBUSY 等瞬时占用）与离线路径同为「暂时不可写」
    // ——不重试则脏数据滞留内存，用户不再编辑则退出前不落盘，期间崩溃即丢失
    scheduleSaveRetry()
  } finally {
    metaState.saving = false
    if (metaState.pendingSave) {
      metaState.pendingSave = false
      const force = metaState.pendingSnapshot
      metaState.pendingSnapshot = false
      // 补写读取的是当前最新 data，覆盖写盘期间的任何后续修改；
      // 若已进入恢复屏障窗口则丢弃（按发起保存的根判定，#152），
      // 绝不把旧内存写回刚恢复的文件
      if (!isMetaSaveSuppressed(rootAtStart)) {
        ;(force ? runSave(true) : runSave(false)).catch(notifyStoreSaveError)
      }
    }
  }
}

/**
 * 统一写盘入口：增量日志或全量快照（每次调用续接写盘链尾，P0-3）。
 * @param {boolean} forceSnapshot 是否强制写全量快照
 */
function runSave(forceSnapshot) {
  const current = runSaveOnce(forceSnapshot)
  // 链尾续接：忽略链上此前的任何失败（inner 已自行兜底上报），推进到本轮；
  // 补写在上一轮 finally 中同步续链，因此链尾读取方必然看到全部排队写入
  saveChainTail = saveChainTail.then(
    () => current,
    () => current,
  )
  return current
}

/**
 * 增量落盘（防抖保存路径）：只写脏键日志；达到阈值时自动合并快照。
 * @returns {Promise<void>}
 */
export async function saveStoreDeltaNow() {
  return runSave(false)
}

/**
 * 立即写全量快照（原子写入：临时文件 -> 重命名；并发请求排队补写，不会丢失）。
 * 退出、备份、切库、备份恢复等需要磁盘为完整快照的场景使用。
 */
export async function saveStoreNow() {
  return runSave(true)
}

/**
 * 等待元数据写盘链完全静止（退出路径专用，替代直接 await saveStoreNow）：
 * saveStoreNow 在写盘进行中仅登记 pendingSave 立即返回，退出流程若直接 await
 * 会过早 quit 中断在途写入，且 finally 中的补写永无机会执行，导致最后一批
 * 元数据修改丢失。本函数先取消未触发的防抖定时器、触发一次落盘请求
 * （空闲则立即写入，写盘中则登记补写），随后等待写盘与补写全部完成。
 */
export async function flushStoreSave() {
  const hadPendingTimer = metaState.saveTimer !== null
  if (metaState.saveTimer) {
    clearTimeout(metaState.saveTimer)
    metaState.saveTimer = null
  }
  // 无待落盘内容时不要“为写而写”：空库首次导出/退出不应凭空创建 store.json。
  // 存在增量日志时必须强制快照——备份/退出读取的是 store.json 快照本身。
  if (
    !hadPendingTimer &&
    !metaState.saving &&
    !metaState.pendingSave &&
    metaState.dirtyKeys.size === 0 &&
    metaState.journalEntryCount === 0
  ) {
    return
  }
  await saveStoreNow()
  // P0-3：链尾静止等待（替代 setImmediate 忙轮询）。补写在每轮 finally
  // 中经 runSave 续链，链尾快照在等待期间可能被后续补写延长——循环至
  // 链尾不再变化，语义与旧轮询等价（退出时无在途/待补写写盘）。挂起磁盘
  // 上等待的是真实 promise（挂起态，零 CPU），不再以最大频率空转烧 CPU
  for (;;) {
    const tail = saveChainTail
    await tail
    if (saveChainTail === tail) return
  }
}

/**
 * 持久化状态快照（O16 持久化状态中心）：经 models:persistenceStatus 通道
 * 供渲染层浮条展示「标注数据是否已安全落盘」。口径：
 * - dirtyKeys：内存已变更但尚未写入任何磁盘介质（防抖窗口/写失败滞留）；
 * - journalEntries：已写入增量日志（已持久化、加载时可回放）但未合并进
 *   store.json 快照——不代表会丢，仅说明快照落后；
 * - loadUnavailable：写入保护中（O1 fail-closed），本根一切落盘暂停；
 * - retryPaused：写盘连续失败超过上限，自动重试已暂停（编辑/退出仍会尝试）；
 * - diskFull：磁盘空间不足降级中（O2），自动重试已停止，需用户释放空间；
 * - journalQuarantined：本次加载中因损坏被隔离的增量日志批次数（O1），
 *   大于 0 表示有增量变更丢失，可经 repairMetaStore 一键重建快照收口；
 * - lastErrorAt/lastErrorMessage：最近一次持久化失败快照（store-events 记录）。
 * @returns {{dirtyKeys: number, journalEntries: number, loadUnavailable: boolean,
 *   saveRetryFailures: number, retryPaused: boolean, diskFull: boolean,
 *   journalQuarantined: number, lastErrorAt: number, lastErrorMessage: string}}
 */
export function getStorePersistenceStatus() {
  const lastError = getLastStoreSaveError()
  return {
    dirtyKeys: metaState.dirtyKeys.size,
    journalEntries: metaState.journalEntryCount,
    loadUnavailable: metaState.loadUnavailable,
    saveRetryFailures: metaState.saveRetryFailures,
    retryPaused: metaState.saveRetryFailures > SAVE_RETRY_MAX_FAILURES,
    diskFull: metaState.diskFull,
    journalQuarantined: metaState.journalQuarantined.length,
    lastErrorAt: lastError.at,
    lastErrorMessage: lastError.message,
  }
}

/**
 * flush 等待上限（ms，B3）：与切库 SWITCH_FLUSH_TIMEOUT_MS、退出
 * FLUSH_TIMEOUT_MS 同一底线——挂起磁盘（死亡网络盘/半挂载 USB）上的
 * stat/fsync 可在内核层阻塞数十秒，持锁路径（恢复）直接 await
 * flushStoreSave 会把全局维护锁与全部互斥操作永久卡死。
 */
const FLUSH_AWAIT_TIMEOUT_MS = 5000

/** flush 等待上限（测试可注入；生产代码严禁调用注入器） */
let flushAwaitTimeoutMs = FLUSH_AWAIT_TIMEOUT_MS

/**
 * 注入 flush 等待上限（仅供单元测试使用）
 * @param {number} ms 毫秒
 */
export function setFlushAwaitTimeoutForTests(ms) {
  flushAwaitTimeoutMs =
    Number.isFinite(ms) && ms >= 0 ? ms : FLUSH_AWAIT_TIMEOUT_MS
}

/**
 * 有等待上限的元数据写盘链静止（B3）：与超时赛跑，超时不取消也不截断
 * 在途写入——写盘链仍在后台续跑，磁盘恢复后正常落盘（迟到写入的跨库
 * 污染由 writeSnapshot/writeDeltaJournal 的同根守卫拦截），挂起期间的新
 * 修改继续经防抖/重试排队，不存在被覆盖或截断的窗口。
 * @param {number} [timeoutMs] 等待上限（默认 FLUSH_AWAIT_TIMEOUT_MS）
 * @returns {Promise<boolean>} true=写盘链已在时限内静止；false=超时（数据可能尚未落盘）
 */
export async function flushStoreSaveBounded(timeoutMs = flushAwaitTimeoutMs) {
  const settled = await isSettledWithin(flushStoreSave(), timeoutMs)
  if (!settled) {
    logger.warn(
      '元数据写盘链等待超时（磁盘无响应），按未静止处理（写盘仍在后台续跑）',
    )
  }
  return settled
}
