import path from 'node:path'
import fs from 'node:fs/promises'
import { app } from 'electron'
import logger from '../logger'
import { atomicWriteFile } from './atomic-write'
import { notifyStoreSaveError } from './store-events'
import {
  backoffMs,
  isSettledWithin,
  samePathIgnoreCase,
  unrefTimeout,
} from '../utils'
import { SETTINGS_FILE, getLibSettingsFilePath } from './store-paths'
import { errorCode } from '../../shared/error-text'

/**
 * 应用设置的持久化层（自 store-settings.js 拆出）：
 * 引导层/库层两条串行写盘链、防抖合并、flush 等待与失败通知。内存态
 * （bootstrap/library）由门面 store-settings.js 持有，本模块只接收
 * 「调用同步段捕获的快照」，避免迟到的落盘读取已被切库替换的全局状态。
 */

/** 引导层全局设置文件绝对路径（%APPDATA%/modelvault/settings.json） */
export function getSettingsFilePath() {
  return path.join(app.getPath('userData'), SETTINGS_FILE)
}

/**
 * 目标库目录是否可用（O5：离线库跳过库设置写入，避免重建 .modelvault）
 * @param {string} dir 目标目录绝对路径
 */
export async function isDirectoryAvailable(dir) {
  try {
    return (await fs.stat(dir)).isDirectory()
  } catch {
    return false
  }
}

/**
 * 设置落盘串行队列（A1）：并发写入依次落盘，最终落盘必为最新合并快照。
 * 单次写失败经监听器上报后队列继续服务后续写入，不被中断。
 * 引导层与库层各自独立排队。
 */
let bootstrapWriteChain = Promise.resolve()
let libraryWriteChain = Promise.resolve()

/** 库/引导层设置写盘防抖窗口（ms，OPT-4）：与元数据侧 SAVE_DELAY 同值 */
const SETTINGS_SAVE_DELAY_MS = 500
/** 防抖最长等待（ms）：持续变更（滑块连点）时保证有限时间内落盘 */
const SETTINGS_SAVE_MAX_WAIT_MS = 2000

/** 防抖窗口（测试可注入小值；0 表示下一个宏任务即冲刷） */
let settingsSaveDelayMs = SETTINGS_SAVE_DELAY_MS

/**
 * 注入设置写盘防抖窗口（仅供单元测试使用；生产代码严禁调用）
 * @param {number} ms 毫秒
 */
export function setSettingsSaveDelayForTests(ms) {
  settingsSaveDelayMs =
    Number.isFinite(ms) && ms >= 0 ? ms : SETTINGS_SAVE_DELAY_MS
}

/**
 * 防抖窗口内待落盘的快照（OPT-4）。快照与 root 均在 updateSettings 的调用
 * 同步段捕获（B-02 语义保持：迟到的落盘只写「本次调用所属库」的内容）；
 * 防抖仅延迟「入队写盘链」的时机：
 * - 引导层全量快照最新者胜（窗口内多次更新合并为一次写）；
 * - 库层按序保留且 root 随条目走——防切库窗口内跨库丢写，同库多条目
 *   由写盘链串行自然「后写覆盖」。
 */
/** @type {string | null} */
let pendingBootstrapSnapshot = null
/** @type {Array<{root: string, snapshot: string}>} */
const pendingLibrarySaves = []
/** @type {ReturnType<typeof setTimeout> | null} */
let settingsSaveTimer = null
let firstPendingAt = 0

/** 是否仍有未入队的待写快照（扣押中的条目不计入——flush 等待不得被其卡死） */
function hasPendingSettingsSaves() {
  return pendingBootstrapSnapshot !== null || pendingLibrarySaves.length > 0
}

/** 安排防抖冲刷（重复调用顺延，但受最长等待约束保证前进） */
function scheduleSettingsSaveFlush() {
  const now = Date.now()
  if (!firstPendingAt) firstPendingAt = now
  if (settingsSaveTimer) clearTimeout(settingsSaveTimer)
  const elapsed = now - firstPendingAt
  const delay = Math.max(
    0,
    Math.min(settingsSaveDelayMs, SETTINGS_SAVE_MAX_WAIT_MS - elapsed),
  )
  settingsSaveTimer = unrefTimeout(() => {
    settingsSaveTimer = null
    flushPendingSettingsSaves()
  }, delay)
}

/* ---------------- 写盘失败自动重试与不可读扣押（O1/O4） ----------------
 * 与元数据侧（store-meta-persist OPT-15）同一风险模型：
 * - 杀毒/索引器占用（EPERM/EBUSY）等瞬时故障与库目录暂时离线同属
 *   「暂时不可写」，失败快照按指数退避自动补写（10s 起，封顶 5 分钟，
 *   连续超限后暂停），成功后计数归零；
 * - 重试只补写「最后一次失败」的快照；期间任何更新入队（防抖冲刷）即
 *   视为更新快照胜出，作废旧重试——绝不把旧值写回覆盖新值；
 * - 库设置加载暂不可读（O1）时该根进入扣押：待写快照从 flush 队列摘出
 *   挂起（不计入 flush 等待），加载成功解除扣押时归还队列补写。
 */

/** 写盘异常自动重试的起始间隔（ms）与退避上限 */
const SETTINGS_SAVE_RETRY_BASE_MS = 10000
const SETTINGS_SAVE_RETRY_MAX_MS = 5 * 60 * 1000
/** 写盘异常连续失败自动重试上限：超过后暂停（修改保留在内存） */
const SETTINGS_SAVE_RETRY_MAX_FAILURES = 6

/** 重试基准间隔（测试可注入缩小；生产代码严禁调用注入器） */
let settingsRetryBaseMs = SETTINGS_SAVE_RETRY_BASE_MS

/**
 * 注入设置写盘重试基准间隔（指数退避由此起算；仅供单元测试使用）
 * @param {number} ms 毫秒
 */
export function setSettingsSaveRetryDelayForTests(ms) {
  settingsRetryBaseMs =
    Number.isFinite(ms) && ms >= 0 ? ms : SETTINGS_SAVE_RETRY_BASE_MS
}

/** @typedef {{kind: 'bootstrap', snapshot: string} | {kind: 'library', root: string, snapshot: string}} RetryEntry */

/** 待重试的引导层/库层失败快照（各留最新一份，后到的失败覆盖前者） */
/** @type {RetryEntry|null} */
let bootstrapRetryPending = null
/** @type {RetryEntry|null} */
let libraryRetryPending = null
/** 重试定时器（两层共用一个，unref 不阻止退出） */
/** @type {ReturnType<typeof setTimeout> | null} */
let settingsRetryTimer = null
/** 连续失败计数（两层共享；任一成功归零） */
let settingsRetryFailures = 0

/** 库设置暂不可读的根目录集合（小写；O1 加载失败登记，加载成功解除） */
const unavailableSettingRoots = new Set()
/** 扣押中的库设置待写快照（该根暂不可读期间不入 flush 队列） */
/** @type {Array<{root: string, snapshot: string}>} */
const blockedLibrarySaves = []

/**
 * 该根的库设置是否处于「暂不可读」扣押态（O1）
 * @param {string} root 库根目录
 */
export function isLibrarySettingsUnavailable(root) {
  return (
    typeof root === 'string' && unavailableSettingRoots.has(root.toLowerCase())
  )
}

/**
 * 登记库设置暂不可读（O1 加载失败时调用）：扣押该根的待写快照与在途重试，
 * 防止以默认值派生的快照在磁盘恢复后覆盖真实 settings.json。
 * @param {string} root 库根目录
 */
export function markLibrarySettingsUnavailable(root) {
  if (typeof root !== 'string' || !root) return
  unavailableSettingRoots.add(root.toLowerCase())
  // 防抖队列中的该根快照转入扣押
  for (let i = pendingLibrarySaves.length - 1; i >= 0; i--) {
    const save = /** @type {{root: string, snapshot: string}} */ (
      pendingLibrarySaves[i]
    )
    if (samePathIgnoreCase(save.root, root)) {
      pendingLibrarySaves.splice(i, 1)
      blockedLibrarySaves.push(save)
    }
  }
  // 在途重试同样转入扣押
  if (
    libraryRetryPending?.kind === 'library' &&
    samePathIgnoreCase(libraryRetryPending.root, root)
  ) {
    blockedLibrarySaves.push({
      root: libraryRetryPending.root,
      snapshot: libraryRetryPending.snapshot,
    })
    libraryRetryPending = null
  }
}

/**
 * 解除库设置暂不可读（O1 加载成功时调用）：归还扣押快照到防抖队列并安排
 * 一次冲刷——磁盘已确认可读，写回安全。
 * @param {string} root 库根目录
 */
export function markLibrarySettingsAvailable(root) {
  if (typeof root !== 'string' || !root) return
  if (!unavailableSettingRoots.delete(root.toLowerCase())) return
  const restored = []
  for (let i = blockedLibrarySaves.length - 1; i >= 0; i--) {
    const save = /** @type {{root: string, snapshot: string}|undefined} */ (
      blockedLibrarySaves[i]
    )
    if (!save) continue
    if (samePathIgnoreCase(save.root, root)) {
      blockedLibrarySaves.splice(i, 1)
      restored.push(save)
    }
  }
  if (restored.length > 0) {
    logger.info(
      `库设置恢复可读，归还扣押的待写快照 ${restored.length} 条: ${root}`,
    )
    pendingLibrarySaves.push(...restored)
    scheduleSettingsSaveFlush()
  }
}

/**
 * 安排一次失败快照的重试（指数退避；两层共用单定时器，重复失败只更新
 * 各自的待重试快照并保持最早计划）。
 * @param {RetryEntry} entry 失败的写盘条目
 */
function scheduleSettingsRetry(entry) {
  settingsRetryFailures += 1
  if (settingsRetryFailures === SETTINGS_SAVE_RETRY_MAX_FAILURES + 1) {
    logger.warn(
      `设置写盘连续失败 ${SETTINGS_SAVE_RETRY_MAX_FAILURES} 次，已暂停自动重试（修改保留在内存，再次修改设置或重启后仍会尝试）`,
    )
  }
  if (settingsRetryFailures > SETTINGS_SAVE_RETRY_MAX_FAILURES) {
    if (entry.kind === 'bootstrap') bootstrapRetryPending = null
    else libraryRetryPending = null
    return
  }
  if (entry.kind === 'bootstrap') bootstrapRetryPending = entry
  else libraryRetryPending = entry
  if (settingsRetryTimer) return
  const delay = backoffMs(
    settingsRetryBaseMs,
    settingsRetryFailures,
    SETTINGS_SAVE_RETRY_MAX_MS,
  )
  settingsRetryTimer = unrefTimeout(() => {
    settingsRetryTimer = null
    flushSettingsRetry()
  }, delay)
}

/**
 * 重试到期：把各层待重试快照重新入队写盘链（绕过防抖，直接入链）。
 * 扣押中的根不入链（快照转扣押保留）；恢复抑制窗口内的丢弃（与既有
 * queueLibrarySave 同一口径——恢复副本不得被旧快照覆盖）。
 */
function flushSettingsRetry() {
  const bootstrap = bootstrapRetryPending
  bootstrapRetryPending = null
  if (bootstrap) {
    observeSaveOutcome(bootstrap, enqueueBootstrapWrite(bootstrap.snapshot))
  }
  const library = libraryRetryPending
  libraryRetryPending = null
  if (library && library.kind === 'library') {
    if (isLibrarySaveSuppressed(library.root)) return
    if (isLibrarySettingsUnavailable(library.root)) {
      // 该根已被扣押（O1）：转扣押保留，解除后随归还流程补写
      blockedLibrarySaves.push({
        root: library.root,
        snapshot: library.snapshot,
      })
      return
    }
    observeSaveOutcome(
      library,
      enqueueLibraryWrite(library.root, library.snapshot),
    )
  }
}

/**
 * 观察一次写盘结果（替代裸 notifySaveFailure）：
 * 成功 → 连续失败计数归零并清掉对应层的待重试快照（数据已在磁盘，
 * 旧失败快照不得再补写）；失败 → 通知用户并安排指数退避重试。
 * @param {RetryEntry} entry 本次写盘条目
 * @param {Promise<unknown>} task 写盘任务
 */
function observeSaveOutcome(entry, task) {
  task.then(
    () => {
      settingsRetryFailures = 0
      if (entry.kind === 'bootstrap') bootstrapRetryPending = null
      else if (
        libraryRetryPending?.kind === 'library' &&
        samePathIgnoreCase(libraryRetryPending.root, entry.root)
      ) {
        libraryRetryPending = null
      }
    },
    (err) => {
      scheduleSettingsRetry(entry)
      notifyStoreSaveError(
        Object.assign(new Error(`设置保存失败: ${err.message}`)),
      )
    },
  )
}

/** 重置重试与扣押状态（仅供单元测试隔离使用；生产代码严禁调用） */
export function resetSettingsSaveRetryForTests() {
  if (settingsRetryTimer) {
    clearTimeout(settingsRetryTimer)
    settingsRetryTimer = null
  }
  bootstrapRetryPending = null
  libraryRetryPending = null
  settingsRetryFailures = 0
  unavailableSettingRoots.clear()
  blockedLibrarySaves.length = 0
}

/**
 * 登记一份待落盘的引导层快照（最新者胜）。
 * @param {string} snapshot 已序列化的设置 JSON
 */
export function queueBootstrapSave(snapshot) {
  pendingBootstrapSnapshot = snapshot
  scheduleSettingsSaveFlush()
}

/**
 * 库设置写盘抑制（#47，与元数据侧 B-02/#152 saveSuppressedRoot 同口径）：
 * 全量恢复的流式解压可达分钟级，目录交换（.modelvault → .bak → 临时目录上位）
 * 期间防抖到期的库设置写入会在让位后用非递归 mkdir 把 .modelvault 重建为
 * 只含 settings.json 的空目录，令交换与回滚双双失败。恢复窗口内对目标根
 * 开启抑制：目标根的待写快照在入队与冲刷两处丢弃（修改保留在内存，恢复
 * 目标为当前库时随重载对齐恢复结果），其他根的写入不受影响。
 */
/** @type {string} 抑制中的目标库根目录（空串=未抑制） */
let librarySaveSuppressedRoot = ''

/**
 * 目标根是否处于恢复抑制窗口
 * @param {string|null} root 目标库根目录
 */
function isLibrarySaveSuppressed(root) {
  return (
    librarySaveSuppressedRoot !== '' &&
    typeof root === 'string' &&
    samePathIgnoreCase(root, librarySaveSuppressedRoot)
  )
}

/**
 * 开启/解除指定根的库设置写盘抑制（备份恢复目录交换窗口专用）。
 * @param {string|null} root 抑制的目标库根目录；null 解除抑制
 */
export function suppressLibrarySettingsSave(root) {
  librarySaveSuppressedRoot = typeof root === 'string' && root ? root : ''
}

/**
 * 登记一份待落盘的库层快照（root 随条目走，跨库保持先后顺序）。
 * 扣押中的根（O1 暂不可读）不入防抖队列，直接转扣押保留。
 * @param {string} root 目标库根目录
 * @param {string} snapshot 已序列化的设置 JSON
 */
export function queueLibrarySave(root, snapshot) {
  if (isLibrarySaveSuppressed(root)) return
  if (isLibrarySettingsUnavailable(root)) {
    blockedLibrarySaves.push({ root, snapshot })
    return
  }
  pendingLibrarySaves.push({ root, snapshot })
  scheduleSettingsSaveFlush()
}

/** 立即将全部待写快照入队写盘链（flushSettingsSave/防抖到期共用） */
function flushPendingSettingsSaves() {
  if (settingsSaveTimer) {
    clearTimeout(settingsSaveTimer)
    settingsSaveTimer = null
  }
  firstPendingAt = 0
  const bootstrapSnapshot = pendingBootstrapSnapshot
  pendingBootstrapSnapshot = null
  if (bootstrapSnapshot) {
    // O4：新的入队即「更新快照胜出」——同层在途旧重试作废
    bootstrapRetryPending = null
    observeSaveOutcome(
      { kind: 'bootstrap', snapshot: bootstrapSnapshot },
      enqueueBootstrapWrite(bootstrapSnapshot),
    )
  }
  const librarySaves = pendingLibrarySaves.splice(0)
  if (librarySaves.length > 0) {
    // 同根多条目合并为最新一份（全量快照，旧份严格过时）；跨根保持先后
    // 顺序（Map 插入序，原地更新 snapshot 不改变次序）
    const latestByRoot = new Map()
    for (const save of librarySaves) {
      // 抑制开启前已排队、冲刷时机落入抑制窗口的残留快照同样丢弃
      // （防抖到期与抑制开启的竞态；root 随条目走，按目标根判定）
      if (isLibrarySaveSuppressed(save.root)) continue
      const key = save.root.toLowerCase()
      const prev = latestByRoot.get(key)
      if (prev) prev.snapshot = save.snapshot
      else latestByRoot.set(key, { root: save.root, snapshot: save.snapshot })
    }
    for (const { root, snapshot } of latestByRoot.values()) {
      // O1：扣押中的根不入链——快照转扣押保留，解除后归还补写
      if (isLibrarySettingsUnavailable(root)) {
        blockedLibrarySaves.push({ root, snapshot })
        continue
      }
      // O4：该根新的入队即「更新快照胜出」，作废同根在途旧重试
      if (
        libraryRetryPending?.kind === 'library' &&
        samePathIgnoreCase(libraryRetryPending.root, root)
      ) {
        libraryRetryPending = null
      }
      observeSaveOutcome(
        { kind: 'library', root, snapshot },
        enqueueLibraryWrite(root, snapshot),
      )
    }
  }
}

/**
 * 将引导层快照排入写盘链（唯一的引导层写入通道，与库层同一串行化语义）
 * @param {string} snapshot 已序列化的设置 JSON
 */
function enqueueBootstrapWrite(snapshot) {
  const task = bootstrapWriteChain.then(() =>
    atomicWriteFile(getSettingsFilePath(), snapshot),
  )
  bootstrapWriteChain = task.catch(() => {})
  return task
}

/**
 * 立即写入引导层快照（加载迁移等需要等待落定的路径使用）
 * @param {string} snapshot 已序列化的设置 JSON
 */
export function writeBootstrapNow(snapshot) {
  return enqueueBootstrapWrite(snapshot)
}

/**
 * 将库设置文本排入库层写盘链（唯一的库设置写入通道）。
 * @param {string} root 目标库根目录
 * @param {string} text 已序列化的设置快照
 * @returns {Promise<void>} 本次写入完成（失败时 reject，链本身继续服务后续写入）
 */
function enqueueLibraryWrite(root, text) {
  const task = libraryWriteChain.then(async () => {
    // O5：执行时再次确认库目录可用（排队期间可能被移动/卸载）；
    // 抛出后由 updateSettings 统一经 notifyStoreSaveError 告知用户
    if (!(await isDirectoryAvailable(root))) {
      throw new Error(`模型库目录不可用，已跳过设置落盘: ${root}`)
    }
    const file = getLibSettingsFilePath(root)
    try {
      // 非递归 mkdir：库根离线时返回 ENOENT，绝不重建根目录树
      await fs.mkdir(path.dirname(file))
    } catch (err) {
      if (errorCode(err) !== 'EEXIST') throw err
    }
    await atomicWriteFile(file, text, { createDirs: false })
  })
  libraryWriteChain = task.catch(() => {})
  return task
}

/**
 * 立即写入库设置（初始化/备份恢复等需要等待落定的路径使用）
 * @param {string} root 目标库根目录
 * @param {string} text 已序列化的设置快照
 */
export function writeLibraryNow(root, text) {
  return enqueueLibraryWrite(root, text)
}

/**
 * 等待设置写盘链完全静止（B-02）：
 * 切库、备份导出/恢复、退出等需要「磁盘已是最新设置」的场景调用。
 * 先冲刷防抖窗口内尚未入队的待写快照，再循环比较链引用——覆盖等待期间
 * 又有新写入入队（或新待写产生）的情况。
 */
export async function flushSettingsSave() {
  for (;;) {
    flushPendingSettingsSaves()
    const bootstrapTask = bootstrapWriteChain
    const libraryTask = libraryWriteChain
    // 两条链在入队时已 catch（失败经监听器上报），此处等待不会 reject
    await Promise.all([bootstrapTask, libraryTask])
    if (
      bootstrapTask === bootstrapWriteChain &&
      libraryTask === libraryWriteChain &&
      !hasPendingSettingsSaves()
    )
      return
  }
}

/**
 * 设置写盘链的 flush 等待上限（ms，B3）：与元数据 flush 同一底线
 * （store-meta-persist.FLUSH_AWAIT_TIMEOUT_MS）——挂起磁盘上的写链
 * 可能永不 settle，持锁路径直接 await 会永久卡死全局维护锁。
 */
let settingsFlushAwaitTimeoutMs = 5000

/**
 * 注入设置 flush 等待上限（仅供单元测试使用）
 * @param {number} ms 毫秒
 */
export function setSettingsFlushAwaitTimeoutForTests(ms) {
  settingsFlushAwaitTimeoutMs = Number.isFinite(ms) && ms >= 0 ? ms : 5000
}

/**
 * 有等待上限的设置写盘链静止（B3）：超时返回 false——写链不取消也不
 * 截断，在途写入仍在后台续跑（链式追加语义，后续写入排在其后，不存在
 * 覆盖窗口）；调用方按 false 中止敏感操作或如实告知。
 * @param {number} [timeoutMs] 等待上限
 * @returns {Promise<boolean>} true=写盘链已在时限内静止；false=超时
 */
export async function flushSettingsSaveBounded(
  timeoutMs = settingsFlushAwaitTimeoutMs,
) {
  const settled = await isSettledWithin(flushSettingsSave(), timeoutMs)
  if (!settled) {
    logger.warn(
      '设置写盘链等待超时（磁盘无响应），按未静止处理（写盘仍在后台续跑）',
    )
  }
  return settled
}
