import { app } from 'electron'
import { createHash } from 'node:crypto'
import fs from 'node:fs/promises'
import path from 'node:path'
import logger from '../logger'
import { isEmptyModelMeta, planMetaRelinks, splitRelKey } from './meta-relink'
import { isRelKeyInScope } from '../../shared/scan-dirs'
import {
  isUnsafeModelKey,
  normalizeModelMeta,
  normalizeStoreDataAsync,
} from './store-meta-normalize'
import {
  loadJournal,
  normalizeSnapshotSeq,
  removeJournalDir,
} from './store-meta-journal'
import { parseJsonOffThread } from './json-serializer'
import {
  isSettledWithin,
  preserveCorruptedFile,
  samePathIgnoreCase,
  sameResolvedPathIgnoreCase,
} from '../utils'
import {
  clearOfflineRetry,
  ensureLibrarySubdir,
  flushStoreSave,
  getStorePersistenceStatus,
  saveStoreNow,
  scheduleSave,
} from './store-meta-persist'
import { notifyStoreSaveError } from './store-events'
import { markDirty, metaState } from './store-meta-state'
import {
  COVERS_DIR,
  DATA_DIR,
  LEGACY_STORE_FILE,
  getCoversDir,
  getCurrentRoot,
  getDataDir,
  getDataFilePath,
  setDataRoot,
  toRelKey,
} from './store-paths'
import {
  errorCode,
  errorMessage,
  isCorruptionError,
} from '../../shared/error-text'

/**
 * 关联存储（C2 自 store.js 拆出；O1 二次拆分为五个模块）：
 * 模型的所有用户数据（封面、推荐参数、备注、收藏/评分/NSFW、哈希缓存等）
 * 按相对路径关联，统一存于模型根目录 .modelvault/store.json。
 * 写入采用防抖 + 原子替换；O5 起背景保存只写变化键增量日志
 * （.modelvault/journal/），达到阈值/退出/备份/切库时合并为紧凑快照；
 * store.json 损坏时备份后重置；首次对某根目录启用时自动从旧版全局存储迁移。
 *
 * 模块布局（本文件 = 核心数据操作 + 对外门面，含持久化函数的再导出）：
 * - store-meta-normalize.js  不可信输入规范化（原型污染防御/字段校验/封面自愈）
 * - store-meta-state.js      进程内共享可变状态（内存表/写盘链/离线重试标志）
 * - store-meta-journal.js    增量日志回放与目录清理
 * - store-meta-persist.js    防抖/增量日志/全量快照落盘链与离线挂起补写
 * 既有消费方的导入路径与公共 API 名称保持不变。
 */

/**
 * 加载当前根目录的关联存储数据（O5：store.json 快照 + 增量日志回放）。
 * store.json 不存在时创建空数据，并尝试从旧版全局存储迁移属于该目录的记录。
 */
export async function loadData() {
  // 根目录可用性缓存可能来自旧根/重载前的状态，加载时重置一次
  metaState.rootProbe = { root: null, at: 0 }
  metaState.dataReset = false
  // O1：上一根的「暂不可读」状态不延续到本次加载（成功即复位，见 catch 分支）
  metaState.loadUnavailable = false
  metaState.dirtyKeys = new Set()
  metaState.journalSeq = 0
  metaState.journalEntryCount = 0
  // 快照体积未知（无快照/读取失败）：合并阈值取下限，快照写入后按实际体积换算
  metaState.snapshotBytes = 0
  metaState.hasSnapshot = false
  metaState.pendingSnapshot = false
  metaState.mutationVersion = 0
  // O1：上一次加载的隔离记录不延续（本次回放会重新登记）
  metaState.journalQuarantined = []
  // O2：空间不足降级按根作用域重置
  metaState.diskFull = false
  // 新根从零累计写盘重试计数（OPT-15）：上一根的失败退避不延续到新根
  metaState.saveRetryFailures = 0
  if (!getCurrentRoot()) {
    metaState.data = { version: 1, models: {} }
    return metaState.data
  }
  const file = getDataFilePath()
  let snapshotSeq = 0
  try {
    const text = await fs.readFile(file, 'utf-8')
    // B1：大库 store.json 的解析移出主线程（阈值内仍在主线程，语义不变）
    const parsed = await parseJsonOffThread(text)
    // B-04：磁盘文件同样按不可信输入处理（可能由恶意备份写入或外部编辑）
    // PERF-NORMALIZE：规范化按条目分片并让出事件循环——解析移出主线程后，
    // 逐条重建元数据对象仍是 10 万条级 200ms+ 的同步阻塞，分片后启动/切库
    // 期间主线程保持响应（输出与同步版本逐字段一致）
    metaState.data = await normalizeStoreDataAsync(parsed)
    metaState.hasSnapshot = true
    // PERF：记录快照体积，启动后的增量合并在大库上自动放宽阈值
    metaState.snapshotBytes = Buffer.byteLength(text)
    // journalSeq 属不可信输入（B-04）：越界/非整数回退 0 并从头回放增量自愈，
    // 防止外部编辑出的超大代际让后续正常增量被「快照已包含」静默跳过
    snapshotSeq = normalizeSnapshotSeq(parsed?.journalSeq)
    metaState.journalSeq = snapshotSeq
    logger.info(
      `关联存储加载完成：${Object.keys(metaState.data.models).length} 条记录（${file}）`,
    )
  } catch (err) {
    if (errorCode(err) === 'ENOENT') {
      metaState.data = { version: 1, models: {} }
      await loadJournal(0)
      await migrateLegacyData()
    } else if (!isCorruptionError(err)) {
      // O1 fail-closed（I/O 暂时不可读 ≠ 损坏）：EACCES/EBUSY/EIO 等文件级
      // 失败时不重置、不备份（读不到也无法复制）、不删除增量日志——把可
      // 恢复的现场当作损坏处理会连同未合并 delta 一起清掉。此处以空数据
      // 进入会话并置位 loadUnavailable：写盘链暂停，防止空内存快照在后续
      // 保存中覆盖磁盘上的真实 store.json；修复磁盘后重新打开模型库自愈
      metaState.data = { version: 1, models: {} }
      metaState.dataReset = true
      metaState.loadUnavailable = true
      logger.error(
        `关联存储暂不可读（非损坏，已保留文件与增量日志并暂停本根写入）: ${file} ${errorMessage(err)}`,
      )
      notifyStoreSaveError(
        new Error(
          `关联存储暂不可读，已暂停写入以保护现有数据（${errorMessage(err)}）；修复磁盘后重新打开模型库即可恢复`,
        ),
      )
    } else {
      metaState.data = { version: 1, models: {} }
      metaState.dataReset = true
      // store.json 损坏（如写入中断电、磁盘错误）：先备份原文件再重置，保留手动恢复机会
      // （时间戳命名滚动保留，连续损坏不互相覆盖）。增量日志同时丢弃——在缺失快照
      // 基线时回放 delta 可能把半套数据重新拼起来
      try {
        const backup = await preserveCorruptedFile(file)
        logger.error(
          `关联存储文件损坏，原文件已备份为 ${path.basename(backup)} 后重置: ${errorMessage(err)}`,
        )
      } catch (backupErr) {
        logger.error(
          `关联存储加载失败，已重置（备份失败: ${errorMessage(backupErr)}）: ${errorMessage(err)}`,
        )
      }
      await removeJournalDir()
    }
  }
  if (!metaState.dataReset && metaState.hasSnapshot)
    await loadJournal(snapshotSeq)
  // O1 恢复流程：损坏批次已被隔离删除，其中的变更随之丢失——此前只有日志，
  // 用户对「部分标注没加载出来」零感知。这里经持久化失败通道通知渲染层
  // （状态浮条同时展示隔离批次数并提供「修复」入口）
  if (metaState.journalQuarantined.length > 0) {
    const names = metaState.journalQuarantined.slice(0, 2).join('、')
    const more = metaState.journalQuarantined.length > 2 ? ' 等' : ''
    notifyStoreSaveError(
      new Error(
        `增量日志有 ${metaState.journalQuarantined.length} 个批次损坏，已隔离（${names}${more}），其中的修改可能未加载；建议点击提示条的「修复」按当前数据重建快照`,
      ),
    )
  }
  return metaState.data
}

/**
 * 元数据存储修复（O1 损坏恢复流程）：把「增量日志批次损坏已隔离」的现场
 * 按内存中的健康状态收敛回单一干净快照——写全量快照（成功即清空增量日志
 * 目录）并清空隔离记录，避免半残日志与新写入批次长期并存。
 *
 * 安全前置：
 * - 未选择模型库：无可修复对象；
 * - 存储暂不可读（loadUnavailable）：此时内存基线是空数据，落盘会用空内容
 *   覆盖磁盘上仍完好的 store.json，必须拒绝（与写盘链的 fail-closed 同口径）。
 * @returns {Promise<{repaired: boolean, clearedBatches: number} | {error: string}>}
 */
export async function repairMetaStore() {
  if (!getCurrentRoot()) return { error: '尚未选择模型库' }
  if (metaState.loadUnavailable) {
    return {
      error:
        '关联存储暂不可读，修复会用内存数据覆盖磁盘内容，已取消；请修复磁盘后重新打开模型库',
    }
  }
  const clearedBatches = metaState.journalQuarantined.length
  if (
    clearedBatches === 0 &&
    metaState.dirtyKeys.size === 0 &&
    metaState.journalEntryCount === 0
  ) {
    // 无隔离批次也无可合并内容：不「为写而写」凭空创建/覆盖快照
    return { repaired: true, clearedBatches: 0 }
  }
  // 强制快照：写盘成功即删除增量日志目录，隔离批次造成的半残日志随之收敛
  await saveStoreNow()
  // saveStoreNow 在写盘进行中只登记补写并立即返回，此处等待写盘链静止
  await flushStoreSave()
  const status = getStorePersistenceStatus()
  if (status.dirtyKeys > 0) {
    return {
      error: `修复未能完成：${
        status.lastErrorMessage || '数据尚未写入模型库，请稍后重试'
      }`,
    }
  }
  metaState.journalQuarantined = []
  logger.warn(
    `元数据存储已按内存状态重建快照（清理增量日志，隔离批次 ${clearedBatches} 个）`,
  )
  return { repaired: true, clearedBatches }
}

/** 元数据是否因损坏被重置（孤儿封面清理前应检查，避免误删） */
export function wasDataReset() {
  return metaState.dataReset
}

/**
 * 恢复重载等待在途写盘的上限（ms，B3）：与 FLUSH_AWAIT_TIMEOUT_MS/
 * SWITCH_FLUSH_TIMEOUT_MS 同一底线——挂起磁盘上的原子写可在内核层阻塞
 * 数十秒，恢复路径持有的全局维护锁不能为此永久卡死。
 */
const RELOAD_SAVE_WAIT_TIMEOUT_MS = 5000

/** 恢复重载写盘等待上限（测试可注入；生产代码严禁调用注入器） */
let reloadSaveWaitTimeoutMs = RELOAD_SAVE_WAIT_TIMEOUT_MS

/**
 * 注入恢复重载的写盘等待上限（仅供单元测试使用）
 * @param {number} ms 毫秒
 */
export function setReloadSaveWaitTimeoutForTests(ms) {
  reloadSaveWaitTimeoutMs =
    Number.isFinite(ms) && ms >= 0 ? ms : RELOAD_SAVE_WAIT_TIMEOUT_MS
}

/**
 * 恢复屏障窗口内落下的并发写入与删除（#73/#152/#153）：维护锁在
 * restoreLibrary 返回时已释放，解压/交换/awaitThumbDrain/loadData 期间 IPC
 * 元数据写入仍可进入——此时写入落在尚未替换（或已被恢复替换）的 data 对象
 * 上，随整体替换静默丢失。窗口内的写入在此登记（携带写入时刻的根），待新
 * 数据就位后由 endRootReloadWindow 重放。normalized 为 null 表示窗口内落下
 * 的删除（removeModelMeta）：恢复副本会让已删除条目复活并写回磁盘，删除
 * 意图须与新数据对齐后重放。null（数组本身）表示不在恢复屏障窗口内。
 * @type {Array<{relKey: string, normalized: Record<string, any> | null, root: string}> | null}
 */
let reloadPendingWrites = null

/**
 * 建立恢复屏障窗口（#152，与设置侧 suppressLibrarySettingsSave 同一风险模型）：
 * 备份恢复在目录交换前调用，覆盖「交换 → awaitThumbDrain → 内存重载」全程
 * ——此前屏障只从 reloadCurrentRootData 才建立，交换完成到重载之间无锁 IPC
 * 元数据写入经防抖落盘会把恢复前内存写进刚交换出的新 .modelvault（迟到
 * delta 还会被 loadData 回放覆盖恢复结果），防抖定时器落在两次 rename 之间
 * 还会用非递归 mkdir 重建空 .modelvault 令交换与回滚双双失败。
 * 幂等：窗口已开启时保留既有登记，供 restoreLibraryLocked 与
 * reloadCurrentRootData 嵌套复用。
 * @param {string|null} root 恢复目标根目录（须为当前激活根才建立屏障；
 *   空根时直接返回 false，调用方多为 getCurrentRoot() 直传）
 * @returns {boolean} 窗口实际建立（或已处于开启态）时为 true
 */
export function beginRootReloadWindow(root) {
  if (reloadPendingWrites) return true
  // 仅当前激活根需要屏障：恢复到其他库时本根保存照常调度，登记无意义
  if (
    !root ||
    !getCurrentRoot() ||
    !sameResolvedPathIgnoreCase(root, getCurrentRoot())
  ) {
    return false
  }
  if (metaState.saveTimer) {
    clearTimeout(metaState.saveTimer)
    metaState.saveTimer = null
  }
  metaState.saveSuppressedRoot = root
  metaState.pendingSave = false
  metaState.pendingSnapshot = false
  reloadPendingWrites = []
  return true
}

/**
 * 解除恢复屏障窗口并重放窗口内登记的并发写入（#152）。
 * 解除与 IPC 善后链退出绑定（ipc/models/backup.js 的 finally）：恢复成功后
 * 服务层不解除——善后链中的 awaitThumbDrain 可达数分钟，提前解除会让该
 * 窗口内的防抖落盘把恢复前内存覆盖到恢复结果上；恢复失败/取消路径由同一
 * finally 兜底解除（幂等空操作）。
 * @returns {boolean} 窗口处于开启态并已解除时为 true
 */
export function endRootReloadWindow() {
  const pending = reloadPendingWrites
  if (!pending) return false
  reloadPendingWrites = null
  metaState.saveSuppressedRoot = ''
  const currentRoot = getCurrentRoot()
  let replayed = false
  if (pending.length > 0 && metaState.data) {
    // 重放窗口内落下的并发写入与删除（#73/#153）：落在旧对象上的副本已随
    // 整体替换丢弃，这里把写入时的值/删除意图补进重载后的新数据并调度一次
    // 落盘——删除不重放会让恢复副本里的条目复活并写回磁盘。
    // 窗口开启期间可能已切库（#152）：登记携带写入时刻的根，仅重放仍属于
    // 当前根的条目，跨根登记直接丢弃——旧根写入不得污染切库后的新根数据
    for (const { relKey, normalized, root } of pending) {
      if (!currentRoot || !samePathIgnoreCase(root, currentRoot)) continue
      if (normalized) {
        metaState.data.models[relKey] = normalized
      } else {
        delete metaState.data.models[relKey]
      }
      markDirty(relKey)
      replayed = true
    }
  }
  if (replayed) scheduleSave()
  return true
}

/**
 * 从磁盘重载当前根目录的元数据，并丢弃在途的防抖保存（备份恢复到当前根后调用）。
 * 备份恢复直接替换磁盘上的 store.json，若不重载：内存中的旧数据会在下一次
 * setModelMeta → saveStoreNow 时原子覆盖刚恢复的文件，恢复结果被静默回滚。
 * 挂起的防抖定时器必须一并丢弃——它携带的是恢复前的数据上下文，迟到的
 * 落盘同样会覆盖恢复结果。
 * @returns {Promise<object>} 重新加载后的内存数据
 */
export async function reloadCurrentRootData() {
  // 屏障建立/解除复用恢复窗口（#152）：幂等嵌套——外部（restoreLibraryLocked
  // 在交换前）已开启时保留既有登记，本函数仅延续窗口直到重载完成
  beginRootReloadWindow(getCurrentRoot())
  try {
    // B-02 恢复屏障：
    // 1) 丢弃挂起的补写请求，恢复窗口内不再调度新落盘；
    // 2) 等待已开始的原子写结束（其 rename 不可取消），避免读到交换中的文件
    //    （B3：等待有上限——超时按有界 flush 同一降级路径继续重载，绝不卡死
    //    维护锁；写盘仍在后台续跑，迟到收尾由同根守卫与屏障判定拦截）；
    // 3) 之后才从磁盘重载，保证内存基线就是恢复后的内容。
    let awaitingIdle = true
    try {
      const settled = await isSettledWithin(
        (async () => {
          while (awaitingIdle && metaState.saving) {
            await new Promise((resolve) => setImmediate(resolve))
          }
        })(),
        reloadSaveWaitTimeoutMs,
      )
      if (!settled) {
        logger.warn(
          '恢复重载等待写盘链静止超时（磁盘无响应），按未静止继续重载（在途写盘仍在后台续跑）',
        )
      }
    } finally {
      awaitingIdle = false
    }
    // 屏障保持到重载完成（#73）：提前释放会让 loadData 的 readFile/parse
    // 期间进入的并发写入落进旧 data 对象后随整体替换丢失，迟到的 delta
    // 还会把恢复前内存写回刚恢复的文件
    return await loadData()
  } finally {
    endRootReloadWindow()
  }
}

/** 收集元数据中引用的所有封面相对路径（孤儿封面清理的保留名单） */
export function getReferencedCovers() {
  const refs = new Set()
  if (!metaState.data) return refs
  for (const meta of Object.values(metaState.data.models)) {
    if (meta.cover) refs.add(meta.cover)
    for (const c of meta.covers || []) refs.add(c)
  }
  return refs
}

/**
 * 从旧版全局存储（%APPDATA%/modelvault/store.json，绝对路径作键）迁移
 * 属于当前根目录的记录，并复制其封面文件到 <根目录>/.modelvault/covers/。
 */
async function migrateLegacyData() {
  // 调用点（loadData 的 ENOENT 分支）已先置入空数据；防御性早退与
  // getReferencedCovers 等入口同一「无内存数据即跳过」口径
  if (!metaState.data) return
  const oldFile = path.join(app.getPath('userData'), LEGACY_STORE_FILE)
  try {
    const text = await fs.readFile(oldFile, 'utf-8')
    // B1/OPT-03 口径统一（P0-3）：旧版全局 store.json 大库可达数十 MB，
    // 解析走 JSON 线程（小文本自动回退主线程），冷启动迁移不再冻结主进程
    const parsed = await parseJsonOffThread(text)
    let imported = 0
    for (const [absId, meta] of Object.entries(parsed?.models || {})) {
      const relKey = toRelKey(absId)
      if (!relKey || isUnsafeModelKey(relKey)) continue
      // 旧版封面是 %APPDATA% 下的绝对路径，A7 的规范化会将其剔除，
      // 必须在规范化之前先取出原始引用，供下方迁移复制使用
      const legacyCover =
        typeof meta.cover === 'string' && meta.cover
          ? meta.cover
          : typeof meta.covers?.[0] === 'string'
            ? meta.covers[0]
            : ''
      const normalized = normalizeModelMeta(meta)
      if (!normalized) continue

      // 迁移封面文件：旧版为 %APPDATA% 下的绝对路径。
      // 目标文件名用 md5(源绝对路径小写) 命名（与缩略图命名规则一致）：
      // 不同模型的同名封面（如均为 preview.png）互不覆盖；迁移中断重跑幂等。
      if (legacyCover) {
        try {
          await fs.access(legacyCover)
          // OPT-14：库根离线时跳过封面迁移（此前的递归 mkdir 会把根目录树
          // 重建到失效路径）——迁移幂等，库恢复后下次加载重跑补齐
          if (!(await ensureLibrarySubdir(getCoversDir())))
            throw new Error('库根离线')
          const destName = `${createHash('md5').update(legacyCover.toLowerCase()).digest('hex')}${path.extname(legacyCover)}`
          const newRel = `${DATA_DIR}/${COVERS_DIR}/${destName}`
          await fs.copyFile(legacyCover, path.join(getCoversDir(), destName))
          normalized.cover = newRel
          // 迁移后的封面同步进封面列表首位（规范化可能已剔除旧绝对路径条目）
          normalized.covers = [
            newRel,
            ...normalized.covers.filter((c) => c !== newRel),
          ]
        } catch {
          normalized.cover = ''
        }
      }
      metaState.data.models[relKey] = normalized
      imported += 1
    }
    if (imported > 0) {
      await saveStoreNow()
      logger.info(`已从旧版存储迁移 ${imported} 条记录到 ${getDataDir()}`)
    }
  } catch (err) {
    if (errorCode(err) !== 'ENOENT') {
      logger.warn(`旧版存储迁移跳过: ${errorMessage(err)}`)
    }
  }
}

/**
 * 读取单条模型元数据（键为模型绝对路径）
 * @param {string} modelId 模型绝对路径
 */
export function getModelMeta(modelId) {
  if (!metaState.data) return null
  const relKey = toRelKey(modelId)
  return relKey ? metaState.data.models[relKey] || null : null
}

/** 以绝对路径返回模型元数据表（供主进程内部消费，如库体检） */
export function getMetaMapByAbsPath() {
  /** @type {Record<string, any>} */
  const result = {}
  const root = getCurrentRoot()
  if (!metaState.data || !root) return result
  for (const [relKey, meta] of Object.entries(metaState.data.models)) {
    const abs = path.join(root, relKey)
    // 穿越形态键（历史脏数据/外部写入）会产库外绝对路径：与当前根
    // 做归属回验，回验不过的键不参与健康检查/孤儿判定
    if (toRelKey(abs) !== relKey) continue
    result[abs] = meta
  }
  return result
}

/**
 * 当前根目录下全部模型的绝对路径（O1）：
 * 启动预热等仅需 id 列表的场景使用，避免构造并丢弃整张元数据映射表。
 * @returns {string[]} 模型绝对路径列表
 */
export function getModelIdsByAbsPath() {
  const root = getCurrentRoot()
  if (!metaState.data || !root) return []
  const ids = []
  for (const relKey of Object.keys(metaState.data.models)) {
    const abs = path.join(root, relKey)
    // 与 getMetaMapByAbsPath 同一库外路径防线（穿越键不外泄）
    if (toRelKey(abs) !== relKey) continue
    ids.push(abs)
  }
  return ids
}

/**
 * 写入单条已规范化前的元数据（内部原语）：
 * - 归属校验（相对键）与规范化在此统一完成；
 * - 只标记脏键，不调度落盘——单条/批量入口各自决定调度时机。
 * @param {string} modelId 模型绝对路径
 * @param {object} meta 待写入的完整元数据
 * @returns {Record<string, any>|null} 规范化后的元数据；越界/非法返回 null
 */
function writeMetaEntry(modelId, meta) {
  if (!metaState.data) return null
  const relKey = toRelKey(modelId)
  if (!relKey || isUnsafeModelKey(relKey)) return null
  const normalized = normalizeModelMeta(meta)
  if (!normalized) return null
  metaState.data.models[relKey] = normalized
  markDirty(relKey)
  // 恢复屏障窗口内额外登记重放（#73/#152）：上面的原地写入落在尚未替换的旧
  // data 对象上，loadData 整体替换后会丢失，由 endRootReloadWindow 补进新数据；
  // 登记携带写入时刻的根——窗口中途切库后，跨根登记在重放时按根丢弃
  if (reloadPendingWrites) {
    // relKey 非空与「写入时刻根已设置」同时成立（toRelKey 对空根返回 null），
    // 且两处读取之间无 await——收窄仅为类型诚实，登记条目 root 恒为 string
    const root = getCurrentRoot()
    if (root) reloadPendingWrites.push({ relKey, normalized, root })
  }
  return normalized
}

/**
 * 写入单条模型元数据（合并保存，键为模型绝对路径）。
 * @param {string} modelId 模型绝对路径
 * @param {object} meta 完整元数据
 * @returns {Record<string, any>|null} 规范化后的元数据；越界/非法返回 null
 */
export function setModelMeta(modelId, meta) {
  if (!metaState.data || typeof modelId !== 'string' || !modelId) return null
  const normalized = writeMetaEntry(modelId, meta)
  if (!normalized) {
    logger.warn(`模型不在当前根目录内，忽略保存: ${modelId}`)
    return null
  }
  scheduleSave()
  return normalized
}

/**
 * 批量写入模型元数据（C1 单次落盘调度）：
 * 逐条完成归属校验与规范化，但只在全部条目处理完后调用一次 scheduleSave，
 * 避免批量操作触发 N 次防抖调度与重复脏键登记。调用方负责合并已有字段
 * （本函数按整条元数据覆写语义写入）。
 * @param {Array<{id: string, meta: object}>} entries 待写入条目
 * @returns {{updated: Array<{id: string, meta: Record<string, any>}>, failed: Array<{id: string, error: string}>}}
 *   updated 为成功写入的 id 与规范化后的元数据；failed 为逐项失败原因
 */
export function setModelMetaMany(entries) {
  /** @type {Array<{id: string, meta: Record<string, any>}>} */
  const updated = []
  /** @type {Array<{id: string, error: string}>} */
  const failed = []
  if (!metaState.data || !Array.isArray(entries)) return { updated, failed }
  for (const entry of entries) {
    const id = entry?.id
    if (typeof id !== 'string' || !id) {
      failed.push({
        id: typeof id === 'string' ? id : '',
        error: '无效的模型标识',
      })
      continue
    }
    const normalized = writeMetaEntry(id, entry.meta)
    if (!normalized) {
      failed.push({ id, error: '模型不在当前模型根目录内或元数据无效' })
      continue
    }
    updated.push({ id, meta: normalized })
  }
  if (updated.length > 0) scheduleSave()
  if (failed.length > 0) {
    logger.warn(
      `批量元数据保存跳过 ${failed.length} 条（模型不在当前根目录内或元数据无效）`,
    )
  }
  return { updated, failed }
}

/**
 * 删除单条模型元数据（模型文件被移入回收站时调用）
 * @param {string} modelId 模型绝对路径
 */
export function removeModelMeta(modelId) {
  if (!metaState.data) return false
  const relKey = toRelKey(modelId)
  if (!relKey || !metaState.data.models[relKey]) return false
  delete metaState.data.models[relKey]
  markDirty(relKey)
  // 恢复屏障窗口内登记删除意图（#153，与 writeMetaEntry 的写入登记对称）：
  // 原地删除落在尚未替换（或已被恢复替换）的 data 对象上，loadData 整体
  // 替换会让恢复副本里的条目复活并写回磁盘，由 endRootReloadWindow 把删除
  // 意图补进新数据。登记携带删除时刻的根，跨根条目在重放时按根丢弃
  if (reloadPendingWrites) {
    // 与 writeMetaEntry 同一收窄：relKey 非空 ⇒ 根已设置（无 await 间隙）
    const root = getCurrentRoot()
    if (root) {
      reloadPendingWrites.push({
        relKey,
        normalized: null,
        root,
      })
    }
  }
  scheduleSave()
  return true
}

/**
 * 模型文件改名/移动后整体迁移元数据键（F10 禁用后缀 / F11 库内移动）：
 * 键以相对路径关联，绝对路径变了键就失效——重扫时 relink 的 R1/R2
 * 能自愈大多数场景，但改名 .disabled 会使扩展名变化导致两条规则都
 * 不命中；主动迁移保证标注（含哈希履历）即时无缝跟随。
 *
 * 目标键已有残留标注时（调用方均先确认目标文件不存在，残留必为旧文件
 * 删除后遗留的幽灵标注）：跟随实际文件字节的源标注才是正确绑定，
 * 顶替幽灵并记录其摘要——绝不静默。不做字段级合并：规范化后的元数据
 * 字段集合固定，合并等价于整体覆盖，反而让幽灵侧的哈希/封面引用等
 * 身份字段有绑错文件的风险（宁可不绑也绝不绑错）。
 * @param {string} oldId 旧绝对路径
 * @param {string} newId 新绝对路径
 * @returns {boolean} 迁移成功返回 true（无旧数据/越界/不安全键返回 false）
 */
export function renameModelMeta(oldId, newId) {
  if (!metaState.data) return false
  const oldKey = toRelKey(oldId)
  const newKey = toRelKey(newId)
  if (!oldKey || !newKey || oldKey === newKey) return false
  // FIX-6：与 setModelMeta/loadJournal 同一防线（isUnsafeModelKey）——
  // newKey 写入 models 表会触发 __proto__ 原型 setter（内存污染直至重载，
  // journal/快照写侧不持久化但内存已失真）；oldKey 裸读 `models[__proto__]`
  // 会误取 Object.prototype（真值）作为 meta 顶替目标键的真实标注。
  // 概率极低（需字面名为 __proto__ 的文件路径），但写入口防线必须一致
  if (isUnsafeModelKey(oldKey) || isUnsafeModelKey(newKey)) {
    logger.warn(`元数据键迁移涉及不安全键，忽略: ${oldKey} -> ${newKey}`)
    return false
  }
  const meta = metaState.data.models[oldKey]
  if (!meta) return false
  const displaced = metaState.data.models[newKey]
  if (displaced) {
    logger.warn(
      `元数据键迁移顶替了目标键的幽灵标注（alias="${displaced.alias}" ` +
        `note="${String(displaced.note).slice(0, 50)}" ` +
        `favorite=${displaced.favorite} rating=${displaced.rating}）: ${newKey}`,
    )
  }
  metaState.data.models[newKey] = meta
  delete metaState.data.models[oldKey]
  markDirty(oldKey)
  markDirty(newKey)
  scheduleSave()
  return true
}

/**
 * 切库前 flush 的等待上限（ms）：与 quit.js 的 FLUSH_TIMEOUT_MS 同值——
 * 挂起磁盘（死亡网络盘/半挂载 USB）上的 stat/fsync 可在内核层阻塞数十秒，
 * 维护锁期间 UI 卡在「切换中」只能杀进程（退出路径有 5s 底线而切库没有）。
 */
const SWITCH_FLUSH_TIMEOUT_MS = 5000

/** 切库 flush 超时（测试可注入；生产代码严禁调用注入器） */
let switchFlushTimeoutMs = SWITCH_FLUSH_TIMEOUT_MS

/**
 * 注入切库 flush 超时（仅供单元测试使用）
 * @param {number} ms 毫秒
 */
export function setSwitchFlushTimeoutForTests(ms) {
  switchFlushTimeoutMs =
    Number.isFinite(ms) && ms >= 0 ? ms : SWITCH_FLUSH_TIMEOUT_MS
}

/** 当前切库 flush 超时（ensureRootStore 的设置落盘超时共用同一底线） */
export function getSwitchFlushTimeoutMs() {
  return switchFlushTimeoutMs
}

/**
 * 切库代际：每次 switchDataRoot 自增。超时放弃后 flush 的残尾仍会在后台
 * 续跑并经过本函数的收尾段——若期间又发生了新的切库，旧收尾必须整体作废，
 * 否则会把上一个目标根「复活」为当前根（新根数据 + 旧根路径的错配）。
 */
let switchSeq = 0

/**
 * 切换关联存储根目录（全域唯一入口，A6）：
 * 先把旧根待落盘数据写入旧目录并静止写盘链，再切换根目录。
 * 若先 setDataRoot 再等待防抖自然触发，迟到定时器会把旧根数据
 * 写进新根目录的 store.json，造成跨库污染。加载新根数据（loadData）
 * 由调用方在本函数返回后执行。
 *
 * OPT-19：flush 与 SWITCH_FLUSH_TIMEOUT_MS 赛跑——超时按「放弃本次落盘」
 * 处理（脏数据留在内存，挂起磁盘恢复后由离线补写机制兜底；无法写盘的
 * 数据在切库后丢弃，与退出超时同一取舍），继续切库绝不永久卡死维护锁。
 * 迟到残尾的跨库防护由持久层的同根守卫（writeSnapshot/writeDeltaJournal）
 * 拦截，收尾段由切库代际守卫作废。
 * @param {string|null} root 新模型根目录
 */
export async function switchDataRoot(root) {
  const seq = ++switchSeq
  const settled = await isSettledWithin(flushStoreSave(), switchFlushTimeoutMs)
  if (!settled) {
    logger.warn('切库前写盘等待超时，放弃本次落盘继续切换（脏数据保留在内存）')
  }
  if (seq !== switchSeq) return
  // O5：切根后旧根的可用性缓存与离线重试定时器一并作废（含 OPT-15 退避计数）
  clearOfflineRetry()
  metaState.rootProbe = { root: null, at: 0 }
  metaState.saveRetryFailures = 0
  setDataRoot(root)
}

/**
 * 重扫后的元数据重关联（A-02）：
 * 用户在库内移动/重命名模型后，以相对路径为键的标注会失联。本函数对比
 * 「本次扫描消失的旧键（孤儿）」与「无元数据的新模型」，用 planMetaRelinks
 * 的确定性规则（同名移动 / 同目录改名 / 哈希履历 mtime，且均要求唯一候选）
 * 把元数据迁移到新键。封面引用位于 .modelvault/covers，与模型路径无关，
 * 随键迁移后继续有效；哈希缓存一并迁移，去重时无需重算。
 *
 * 无法安全关联的孤儿：不含任何用户数据的空条目自动清理（其封面在下次
 * pruneOrphanCovers 时回收）；含标注/哈希的条目保守保留——文件移回或
 * 改名还原时，下次扫描仍可重新关联。
 *
 * @param {Array<Record<string, any>>} scanned
 *   scanner 本次扫描出的模型列表
 * @param {object} [options]
 * @param {string[]} [options.affectedDirs] 本次扫描覆盖的相对目录（POSIX，'' 为根直属；
 *   A-03 局部重扫）。仅这些目录（含后代）内消失的键才作为孤儿候选；
 *   未扫描目录内的键一律保持原样——局部扫描"看不见"不等于模型被删除。
 *   缺省为全量语义（全部键参与判定）
 * @param {string[]} [options.excludeDirs] 受影响集合内应排除的子树（B5：
 *   读取失败的目录——这些子树本次未能扫描，其中的旧键不作孤儿判定）
 * @returns {{relinked:number, prunedEmpty:number, retainedOrphans:number}}
 *   relinked 迁移条目数；prunedEmpty 清理的空孤儿数；retainedOrphans 保留的数据孤儿数
 */
export function relinkScannedMeta(scanned, options = {}) {
  const zero = { relinked: 0, prunedEmpty: 0, retainedOrphans: 0 }
  if (!metaState.data || !getCurrentRoot() || !Array.isArray(scanned))
    return zero

  const affectedDirs = Array.isArray(options.affectedDirs)
    ? options.affectedDirs
    : null
  const excludeDirs = Array.isArray(options.excludeDirs)
    ? options.excludeDirs
    : null
  /** 键的相对目录是否落在受影响集合内（OP-09 共享实现；null = 全量语义）；
      B5：读取失败的子树排除在外——扫描不到不等于已删除 */
  /** @type {(key: string) => boolean} */
  const keyInScope = (key) =>
    (!affectedDirs || isRelKeyInScope(key, affectedDirs)) &&
    !(excludeDirs && isRelKeyInScope(key, excludeDirs))

  const currentKeys = new Set()
  const newcomers = []
  for (const m of scanned) {
    const key = toRelKey(m.id)
    if (!key) continue
    currentKeys.add(key)
    if (!metaState.data.models[key]) {
      newcomers.push({
        key,
        ...splitRelKey(key),
        size: m.size,
        mtimeMs: m.mtimeMs,
      })
    }
  }

  const orphans = []
  for (const [key, meta] of Object.entries(metaState.data.models)) {
    if (currentKeys.has(key)) continue
    // 局部重扫：范围外的键保持原样，不迁移也不清理
    if (!keyInScope(key)) continue
    orphans.push({
      key,
      ...splitRelKey(key),
      hash: meta.hash || '',
      hashMtime: Number.isFinite(meta.hashMtime) ? meta.hashMtime : 0,
    })
  }
  if (orphans.length === 0) return zero

  const { relinks, unmatchedOrphanKeys } = planMetaRelinks(orphans, newcomers)
  for (const [oldKey, newKey] of relinks) {
    metaState.data.models[newKey] = metaState.data.models[oldKey]
    delete metaState.data.models[oldKey]
    markDirty(oldKey)
    markDirty(newKey)
  }

  let prunedEmpty = 0
  for (const key of unmatchedOrphanKeys) {
    if (isEmptyModelMeta(metaState.data.models[key])) {
      delete metaState.data.models[key]
      markDirty(key)
      prunedEmpty += 1
    }
  }
  const retainedOrphans = unmatchedOrphanKeys.length - prunedEmpty

  if (relinks.length > 0) {
    logger.info(
      `已重新关联 ${relinks.length} 个被移动/重命名模型的标注` +
        (retainedOrphans > 0
          ? `；${retainedOrphans} 个含数据的失效条目已保守保留`
          : ''),
    )
  }
  if (relinks.length > 0 || prunedEmpty > 0) scheduleSave()

  return { relinked: relinks.length, prunedEmpty, retainedOrphans }
}

/* ---------------- 门面再导出（保持 './store-meta' 公共 API 不变） ---------------- */

// 不可信输入规范化（备份恢复/跨库传输直接消费；大库关键路径用分片异步版）
export {
  normalizeStoreData,
  normalizeStoreDataAsync,
} from './store-meta-normalize'
// 落盘链（备份/退出/切库/离线重试等路径消费）
export {
  saveStoreDeltaNow,
  saveStoreNow,
  flushStoreSave,
  flushStoreSaveBounded,
  setFlushAwaitTimeoutForTests,
  getStorePersistenceStatus,
} from './store-meta-persist'
