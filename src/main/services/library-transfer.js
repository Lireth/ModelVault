import fs from 'node:fs/promises'
import path from 'node:path'
import { BrowserWindow } from 'electron'
import logger from '../logger'
import { atomicWriteFile } from './atomic-write'
import { parseJsonOffThread, serializeJsonOffThread } from './json-serializer'
import { runMaintenance } from './maintenance-lock'
import { statSidecarSet } from './scanner'
import { getCurrentRoot, toRelKey } from './store-paths'
import {
  isPathRealWithin,
  resolveRealPath,
  runWithConcurrency,
  sameResolvedPathIgnoreCase,
} from '../utils'
import { isDeltaBatchName } from './store-meta-journal'
import {
  flushStoreSaveBounded,
  getModelMeta,
  normalizeStoreDataAsync,
  removeModelMeta,
} from './store-meta'
import { getSettings } from './store-settings'
import { errorCode, errorMessage } from '../../shared/error-text'

/**
 * 跨库移动/复制模型（F-3）：把当前库的模型（文件 + 同名 sidecar + 封面 +
 * 元数据）传输到另一个已保存的模型库，保持相对路径与元数据关联。
 *
 * 设计约定：
 * - **相对路径镜像**：目标相对路径 = 源相对路径（含子目录），因此元数据键
 *   与封面引用（`.modelvault/covers/*` 库相对路径）天然兼容、零重写；
 *   目标已存在同相对路径文件时该模型计入 skipped（不编号、不覆盖——迁移是
 *   整理操作，保持结构镜像比强行合并更安全）；
 * - **封面随条目走**：条目元数据引用的封面文件复制到目标库 covers/（不覆盖
 *   已有同名）；源库封面文件保留（可能被其他条目引用，孤儿由源库健康检查
 *   治理——与删除模型不删封面的既有语义一致）；
 * - **move = 复制成功后清理源**：源文件/已复制 sidecar 直接删除（目标已有
 *   完整副本），源元数据移除；先 try rename（同卷瞬时完成），跨卷回退
 *   copy+delete；任一模型文件传输失败仅影响自身，其余继续；
 * - **目标库元数据离线写回**：目标库 store.json 读取（fail-closed：仅不存在
 *   视为空库，读失败/损坏即中止迁移，防覆盖写回清空目标库既有标注）→
 *   normalizeStoreData 清洗 → 合并成功项条目 → 一次写回。目标库存在未合并
 *   journal（上次以该库为激活库的会话异常退出残留 delta）时拒绝迁移——
 *   delta 重放会覆盖离线写入，须先打开一次目标库让加载链路合并日志；
 * - **维护锁互斥**：整个传输在 'import' 维护锁内执行，防止传输期间切库到
 *   目标库造成 store.json 并发读写。
 * - **预检（F5）**：precheckTransfer 复用同一套前置校验与规划口径，在用户
 *   确认前给出冲突/缺失/空间报告，硬性阻断与传输完全一致。单条判定
 *   （归属/stat/目标占用）收敛为 inspectTransferItem 并经有界并发池执行；
 *   预检与传输各自重新判定（确认间隔内文件系统可能变化——目标文件新增、
 *   junction 改指向），不复用跨调用的判定结论，避免用过期结果跳过或覆盖。
 */

/**
 * 跨库传输的来源与目标前置校验（传输与预检共用，单一实现）：
 * 根目录/入参/白名单/同路径/目标可达/未合并日志逐项 fail-fast。
 * @param {any[]|undefined} ids 源模型绝对路径
 * @param {any} targetRoot 目标库根目录
 * @param {any} mode 'copy' | 'move'
 * @returns {Promise<{error: string} | {currentRoot: string, sourceReal: string,
 *   transferMode: 'copy'|'move'}>}
 */
async function validateTransferRequest(ids, targetRoot, mode) {
  const currentRoot = getCurrentRoot()
  if (!currentRoot) return { error: '尚未设置模型文件夹' }
  if (!Array.isArray(ids) || ids.length === 0)
    return { error: '没有可传输的模型' }
  if (typeof targetRoot !== 'string' || !targetRoot)
    return { error: '无效的目标库' }
  if (sameResolvedPathIgnoreCase(targetRoot, currentRoot)) {
    return { error: '目标库不能是当前模型库' }
  }
  // 目标必须是已保存的模型库（settings.modelsFolders），防止任意目录写入
  const saved = (getSettings().modelsFolders || []).some(
    (/** @type {any} */ f) =>
      typeof f === 'string' && sameResolvedPathIgnoreCase(f, targetRoot),
  )
  if (!saved) {
    return { error: '目标文件夹不是已保存的模型库，请先在侧栏添加该库' }
  }
  const transferMode = mode === 'move' ? 'move' : 'copy'
  // O6：源文件按真实路径校验（库内 junction 指向库外时拒绝传输/删除）
  const sourceReal = await resolveRealPath(currentRoot)
  if (!sourceReal) return { error: '当前模型库目录不可访问' }
  try {
    await fs.access(targetRoot)
  } catch {
    return { error: '目标库文件夹不存在或不可访问' }
  }
  if (await hasPendingJournal(targetRoot)) {
    return {
      error:
        '目标库有未完成的同步（上次会话异常退出），请先打开一次该模型库再试',
    }
  }
  return { currentRoot, sourceReal, transferMode }
}

/**
 * 目标目录可用空间（字节）：statfs 不可用（平台/文件系统不支持）时返回
 * null，调用方按「无法判定、不阻断」处理——空间不足最终由写入失败兜底。
 * @param {string} dir 目录
 * @returns {Promise<number|null>}
 */
async function freeSpaceBytes(dir) {
  try {
    const stats = await fs.statfs(dir)
    return Number(stats.bavail) * Number(stats.bsize)
  } catch {
    return null
  }
}

/** 预检的磁盘保留余量：除模型本体外给元数据/封面/临时文件留出空间 */
const PRECHECK_SPACE_RESERVE_BYTES = 64 * 1024 * 1024

/**
 * 规划阶段的系统调用并发上限：归属校验（realpath）/stat/占用探测均为纯读，
 * 有界并发可重叠磁盘等待；结果按输入下标回填，输出顺序与串行实现逐项一致。
 * 上限取 8——与扫描/监控的目录遍历并发同量级，避免大库批量时瞬时句柄峰值。
 */
const TRANSFER_PLAN_CONCURRENCY = 8

/**
 * 单条模型的可传输性判定（预检与传输规划共用的单一实现，只读）：
 * 归属校验（库内 junction 指向库外时判越界）→ 源文件 stat → 目标同名占用。
 * @param {any} id 模型绝对路径
 * @param {{sourceReal: string, targetRoot: string}} ctx 来源真实根与目标库根
 * @returns {Promise<{kind: 'outside' | 'missing'} |
 *   {kind: 'conflict' | 'ok', relKey: string, size: number}>}
 *   outside 越界；missing 源文件已不存在；conflict 目标已有同名文件；
 *   ok 可传输（size 为源文件字节数）
 */
async function inspectTransferItem(id, { sourceReal, targetRoot }) {
  // isInRoot 本质是 toRelKey 的布尔包装：提升 relKey 计算一次，
  // 供归属判定、目标路径与元数据键共用同一值（判定结果与原先一致）
  const relKey = toRelKey(id)
  if (
    typeof id !== 'string' ||
    !relKey ||
    !(await isPathRealWithin(id, sourceReal))
  ) {
    return { kind: 'outside' }
  }
  let size
  try {
    const stat = await fs.stat(id)
    size = stat.size
  } catch {
    return { kind: 'missing' }
  }
  try {
    await fs.access(path.join(targetRoot, relKey))
    return { kind: 'conflict', relKey, size }
  } catch {
    return { kind: 'ok', relKey, size }
  }
}

/**
 * 并发判定整批模型：结果按输入下标回填（顺序确定），取消信号在每个任务
 * 开始前检查——已取消的项不产生结果，与串行实现的 break 语义一致
 * （已完成项仍参与结果汇总，绝不产生任何写入）。
 * @param {any[]} ids 模型绝对路径
 * @param {{sourceReal: string, targetRoot: string}} ctx 判定上下文
 * @param {AbortSignal|null} [signal] 取消信号
 * @returns {Promise<Array<{kind: string, relKey?: string, size?: number}|undefined>>}
 */
async function inspectTransferItems(ids, ctx, signal = null) {
  /** @type {Array<{kind: string, relKey?: string, size?: number}|undefined>} */
  const outcomes = new Array(ids.length)
  await runWithConcurrency(
    ids.map((id, index) => ({ id, index })),
    async ({ id, index }) => {
      if (signal?.aborted) return
      outcomes[index] = await inspectTransferItem(id, ctx)
    },
    TRANSFER_PLAN_CONCURRENCY,
  )
  return outcomes
}

/**
 * 跨库传输预检（F5）：只读规划，不改动任何文件——在用户确认前把「会不会
 * 被跳过/会不会失败/空间够不够」讲清楚。与传输主链路的规划阶段同口径：
 * - conflicts：目标库已存在同相对路径文件（传输时会被跳过，不覆盖）；
 * - missing：源文件已不存在（传输时会失败）；
 * - outside：源路径不在当前库内（含 junction 越界，传输时会失败）；
 * - spaceOk：目标盘可用空间是否覆盖待复制字节（move 同盘为 rename，
 *   不占用额外空间；statfs 不可用时不阻断）。
 * 硬性阻断（目标库未保存/有未合并日志等）直接返回 { error }，与传输一致。
 * @param {{ids?: any[], targetRoot?: any, mode?: any}} [options]
 * @returns {Promise<{error: string} | {targetRoot: string, mode: 'copy'|'move',
 *   total: number, transferable: number, totalBytes: number,
 *   conflicts: Array<{id: string, relKey: string}>,
 *   missing: Array<{id: string}>, outside: Array<{id: string}>,
 *   freeBytes: number|null, spaceOk: boolean}>}
 */
export async function precheckTransfer({ ids, targetRoot, mode } = {}) {
  const guard = await validateTransferRequest(ids, targetRoot, mode)
  if ('error' in guard) return guard
  const { sourceReal, transferMode } = guard
  const list = /** @type {any[]} */ (ids)
  /** @type {Array<{id: string, relKey: string}>} */
  const conflicts = []
  /** @type {Array<{id: string}>} */
  const missing = []
  /** @type {Array<{id: string}>} */
  const outside = []
  let totalBytes = 0
  // 有界并发判定（顺序仍按输入回填）：批量较大时重叠 realpath/stat/access 等待
  const outcomes = await inspectTransferItems(list, {
    sourceReal,
    targetRoot: /** @type {string} */ (targetRoot),
  })
  for (let i = 0; i < list.length; i++) {
    const outcome = outcomes[i]
    if (!outcome) continue
    const id = list[i]
    if (outcome.kind === 'outside') {
      outside.push({ id: String(id) })
      continue
    }
    if (outcome.kind === 'missing') {
      missing.push({ id })
      continue
    }
    // 冲突项同样计入待复制字节（与旧实现口径一致：stat 成功即累加）
    totalBytes += /** @type {number} */ (outcome.size)
    if (outcome.kind === 'conflict') {
      conflicts.push({
        id,
        relKey: /** @type {string} */ (outcome.relKey),
      })
    }
  }
  // move 同盘为 rename（瞬时且不额外占空间），只有跨盘 move 才等同复制
  const sameVolume =
    transferMode === 'move' &&
    path.parse(/** @type {string} */ (targetRoot)).root.toLowerCase() ===
      path.parse(getCurrentRoot() || '').root.toLowerCase()
  const freeBytes = sameVolume ? null : await freeSpaceBytes(targetRoot)
  const spaceOk =
    sameVolume ||
    freeBytes === null ||
    freeBytes >= totalBytes + PRECHECK_SPACE_RESERVE_BYTES
  return {
    targetRoot: /** @type {string} */ (targetRoot),
    mode: transferMode,
    total: list.length,
    transferable:
      list.length - conflicts.length - missing.length - outside.length,
    totalBytes,
    conflicts,
    missing,
    outside,
    freeBytes,
    spaceOk,
  }
}

/**
 * 传输计划条目（规划阶段产出、逐模型执行的单位）。
 * @typedef {{id: string, meta: Record<string, any>|null, targetPath: string,
 *   relKey: string, size: number, copiedSidecars?: string[]}} TransferItem
 */

/**
 * 目标库 journal 目录中未合并 delta 的检测（残留即拒绝迁移）。
 * fail-closed：仅「目录不存在」（目标库从未产生增量日志）视为无残留；
 * 其余读失败（EACCES/EBUSY——杀毒/索引器占用目录等）无法证明没有未合并
 * delta，按存在残留拒绝迁移——否则 writeTargetStore 覆盖 store.json 会
 * 静默丢弃目标库尚未合并的增量标注，恰是本检测要防的场景。
 * @param {string} targetRoot 目标库根目录
 * @returns {Promise<boolean>}
 */
async function hasPendingJournal(targetRoot) {
  const journalDir = path.join(targetRoot, '.modelvault', 'journal')
  let names
  try {
    names = await fs.readdir(journalDir)
  } catch (err) {
    if (errorCode(err) === 'ENOENT') return false
    logger.warn(
      `目标库增量日志目录不可读，按存在未合并日志处理: ${journalDir} ${errorMessage(err)}`,
    )
    return true
  }
  return names.some(isDeltaBatchName)
}

/**
 * 读取目标库 store.json 并规范化（不存在时为空库）。
 * fail-closed（与 hasPendingJournal 同一防线策略）：仅 ENOENT（目标库尚无
 * 元数据文件）允许按空库继续；其余读失败（EACCES/EBUSY——杀毒/索引器占用
 * 等）与解析失败（文件损坏）抛出由调用方中止迁移——此处的失败若按空库
 * 返回，writeTargetStore 会整体覆盖 store.json，静默清空目标库其他模型的
 * 标注与封面引用。损坏文件不在此处越权处理：目标库自身的加载链路
 * （loadData）已具备「备份损坏文件后重置」的自愈流程，先打开一次目标库即可。
 * @param {string} targetRoot 目标库根目录
 * @returns {Promise<{version: number, models: Record<string, object>}>}
 * @throws {Error} 读失败（非 ENOENT）或文件损坏时抛出，调用方必须中止迁移
 */
async function readTargetStore(targetRoot) {
  const file = path.join(targetRoot, '.modelvault', 'store.json')
  let text
  try {
    text = await fs.readFile(file, 'utf-8')
  } catch (err) {
    if (errorCode(err) === 'ENOENT') return { version: 1, models: {} }
    throw err
  }
  try {
    // B-04：磁盘文件同样按不可信输入处理（与 loadData 的损坏口径一致：
    // 解析与清洗任一失败均视为损坏，normalizeStoreDataAsync 本身不抛异常）。
    // B1/P0-4：大库 store.json 的解析移出主线程（阈值内仍在主线程，
    // 语义不变）——数十 MB 元数据不再冻结主进程数百 ms 到秒级；
    // PERF-NORMALIZE：规范化分片让出事件循环，跨库传输读取目标库标注期间
    // 主线程保持响应
    return await normalizeStoreDataAsync(await parseJsonOffThread(text))
  } catch (err) {
    throw new Error(
      `目标库元数据文件损坏，无法解析: ${file} ${errorMessage(err)}`,
      {
        cause: err,
      },
    )
  }
}

/**
 * 写回目标库 store.json（目录不存在时创建）
 * @param {string} targetRoot 目标库根目录
 * @param {{version: number, models: Record<string, object>}} store 待写回的元数据表
 */
async function writeTargetStore(targetRoot, store) {
  const dataDir = path.join(targetRoot, '.modelvault')
  await fs.mkdir(dataDir, { recursive: true })
  // O6：全量写回的序列化移出主线程——万级目标库合并后的 store.json 可达
  // 数十 MB，主线程 stringify 会冻结主进程；worker 不可用时自动回退主线程
  const text = (await serializeJsonOffThread(store)).text
  await atomicWriteFile(path.join(dataDir, 'store.json'), text, {
    createDirs: false,
  })
}

/**
 * 复制单个文件（目标存在时跳过，返回 false）。
 * @param {string} src 源文件路径
 * @param {string} dest 目标文件路径
 * @returns {Promise<boolean>} 是否实际复制
 */
async function copyIfMissing(src, dest) {
  try {
    await fs.access(dest)
    return false
  } catch {
    /* 不存在，复制 */
  }
  await fs.copyFile(src, dest)
  return true
}

/**
 * 移动单个文件：先 try rename（同卷瞬时），跨卷（EXDEV）或失败回退 copy+rm。
 * @param {string} src 源文件路径
 * @param {string} dest 目标文件路径
 * @returns {Promise<void>}
 */
async function moveFile(src, dest) {
  try {
    await fs.rename(src, dest)
    return
  } catch (err) {
    if (errorCode(err) !== 'EXDEV') throw err
  }
  await fs.copyFile(src, dest)
  await fs.rm(src, { force: true })
}

/** 跨库传输进度推送节流间隔（ms，OPT-18）：批量解压级的高频完成不刷爆 IPC */
const TRANSFER_PROGRESS_INTERVAL_MS = 200
/** copy 模式的文件级并发（OPT-18）：重叠磁盘等待；move 保持串行（语义见下） */
const TRANSFER_COPY_CONCURRENCY = 3
/**
 * 单个模型内部 sidecar 的传输并发：存在的 sidecar 通常只有 0~2 个，
 * 小并发即可重叠其 stat/复制等待，又不至于与模型级并发叠出过多在途句柄。
 */
const SIDECAR_TRANSFER_CONCURRENCY = 3

/**
 * 向全部存活窗口广播传输进度（与 warmupProgress 同一广播模式）
 * @param {{done: number, total: number, bytes: number, totalBytes: number,
 *   canceled: boolean}} progress 进度快照
 */
function broadcastTransferProgress(progress) {
  for (const win of BrowserWindow.getAllWindows()) {
    if (!win.isDestroyed()) {
      win.webContents.send('models:transferProgress', progress)
    }
  }
}

/**
 * 跨库传输模型（IPC 入口）。
 * @param {{ids: string[], targetRoot: string, mode: 'copy'|'move',
 *   signal?: AbortSignal|null|undefined}} payload
 *   ids 为当前库内模型绝对路径；targetRoot 必须是已保存的其他模型库；
 *   mode='copy' 复制（源不动）/ 'move' 移动（成功后清理源文件与源元数据）；
 *   signal 为 OPT-18 opId 取消信号——模型间隙检查，已传输部分保留，
 *   计划内未传输条目的目标元数据回滚（先写后传顺序的配套）
 * @returns {Promise<{transferred: number, mode: string, targetRoot: string,
 *   failed: Array<{id: string, error: string}>, skipped: Array<{id: string, reason: string}>,
 *   canceled?: boolean}
 *   | {error: string}>}
 */
export async function transferModelsToLibrary({
  ids,
  targetRoot,
  mode,
  signal,
}) {
  // 前置校验与预检共用同一实现（F5），保证「预检通过即传输不会因前置条件失败」
  const guard = await validateTransferRequest(ids, targetRoot, mode)
  if ('error' in guard) return guard
  const { currentRoot, sourceReal, transferMode } = guard

  return runMaintenance('import', targetRoot, async () => {
    const failed = []
    const skipped = []
    /** @type {TransferItem[]} */
    const planned = []
    const aborted = () => signal?.aborted === true
    /** @type {TransferItem[]} */
    const transferred = []
    const rollbackKeys = []
    // OPT-18：进度节流推送（done/total/字节）； planning 阶段的失败/跳过
    // 同样计入 done——用户看到的是「已处理/总数」而非仅成功数
    let lastProgressAt = 0
    let transferredBytes = 0
    let totalBytes = 0
    const reportProgress = (force = false) => {
      const now = Date.now()
      if (!force && now - lastProgressAt < TRANSFER_PROGRESS_INTERVAL_MS) return
      lastProgressAt = now
      broadcastTransferProgress({
        done: transferred.length + failed.length + skipped.length,
        total: ids.length,
        bytes: transferredBytes,
        totalBytes,
        canceled: aborted(),
      })
    }
    // 有界并发判定（顺序按输入回填）：realpath/stat/access 重叠执行，
    // 批量迁移的规划等待从「模型数 × 单次 IO」降到「并发窗口数 × 单次 IO」
    const outcomes = await inspectTransferItems(
      /** @type {any[]} */ (ids),
      { sourceReal, targetRoot },
      signal || null,
    )
    for (let i = 0; i < ids.length; i++) {
      // 下标在数组范围内，元素必然存在（cast 仅收窄类型）
      const id = /** @type {string} */ (ids[i])
      const outcome = outcomes[i]
      // 已取消的项不产生结果（与旧串行 break 语义一致：不写任何文件）
      if (!outcome) continue
      if (outcome.kind === 'outside') {
        failed.push({ id: String(id), error: '模型不在当前库内' })
        continue
      }
      if (outcome.kind === 'missing') {
        failed.push({ id, error: '模型文件不存在' })
        continue
      }
      // 冲突与可传输项都计入待复制字节（进度总量口径与旧实现一致）
      totalBytes += /** @type {number} */ (outcome.size)
      if (outcome.kind === 'conflict') {
        skipped.push({ id, reason: '目标库已存在同名文件' })
        continue
      }
      const relKey = /** @type {string} */ (outcome.relKey)
      planned.push({
        id,
        meta: /** @type {Record<string, any>|null} */ (getModelMeta(id)),
        targetPath: path.join(targetRoot, relKey),
        relKey,
        size: /** @type {number} */ (outcome.size),
      })
    }
    reportProgress(true)
    // 取消于规划阶段：未写任何目标元数据、未复制任何文件，干净退出
    if (aborted()) {
      return {
        canceled: true,
        transferred: 0,
        mode: transferMode,
        targetRoot,
        failed,
        skipped,
      }
    }

    // 先写目标库元数据（一次写回，仅计划内且带元数据的条目；封面文件先复制），
    // 再传输文件——崩溃窗口下最多残留「目标库指向缺失文件的条目」（健康检查
    // 可清），不会出现「源文件已删而标注未迁移」的标注丢失
    let metaWritten = 0
    if (planned.length > 0) {
      // fail-closed：目标库元数据读不出（被占用/损坏）就中止——此时尚未复制
      // 封面、未写任何元数据、未传输文件，干净回退；若按空库继续，合并写回
      // 会静默清空目标库其他模型的全部标注
      let store
      try {
        store = await readTargetStore(targetRoot)
      } catch (err) {
        logger.error(`目标库元数据读取失败，已中止迁移: ${errorMessage(err)}`)
        return {
          error: `目标库元数据读取失败（可能被占用或损坏），已中止传输: ${errorMessage(err)}`,
        }
      }
      // PERF-TRANSFER：封面准备改为独立任务 + 有界并发（与后续模型复制共用
      // 同一资源上限）。原实现逐模型、逐封面串行 await mkdir/copy，数百封面
      // 在机械盘/网络盘上线性叠加等待；同名不覆盖（copyIfMissing）、失败仅
      // 告警（元数据引用照常写入）与取消语义保持不变。
      /** @type {Array<{rel: string, src: string, dest: string}>} */
      const coverTasks = []
      const queuedCoverRels = new Set()
      for (const item of planned) {
        if (!item.meta || typeof item.meta !== 'object') continue
        // 封面引用（.modelvault/covers/*）指向的文件复制到目标库（同名不覆盖）
        const coverRefs = [...(item.meta.covers || []), item.meta.cover].filter(
          (rel) => typeof rel === 'string' && rel.startsWith('.modelvault/'),
        )
        for (const rel of coverRefs) {
          // 同一封面被多个模型引用时只安排一次复制（目标路径相同）
          if (queuedCoverRels.has(rel)) continue
          queuedCoverRels.add(rel)
          coverTasks.push({
            rel,
            src: path.join(currentRoot, rel),
            dest: path.join(targetRoot, rel),
          })
        }
      }
      await runWithConcurrency(
        coverTasks,
        async (task) => {
          // 取消后不再复制剩余封面：取消收尾会回滚未传输项的目标元数据
          if (aborted()) return
          try {
            await fs.mkdir(path.dirname(task.dest), { recursive: true })
            await copyIfMissing(task.src, task.dest)
          } catch (err) {
            logger.warn(
              `封面跨库复制失败（引用保留）: ${task.rel} ${errorMessage(err)}`,
            )
          }
        },
        TRANSFER_COPY_CONCURRENCY,
      )
      for (const item of planned) {
        if (!item.meta || typeof item.meta !== 'object') continue
        store.models[item.relKey] = item.meta
        metaWritten += 1
      }
      if (metaWritten > 0) {
        try {
          await writeTargetStore(targetRoot, store)
        } catch (err) {
          logger.error(`目标库元数据写入失败: ${errorMessage(err)}`)
          return {
            error: `目标库元数据写入失败，已中止传输: ${errorMessage(err)}`,
          }
        }
      }
    }

    // 逐模型传输文件（主文件 + 存在的 sidecar；目标已存在的 sidecar 跳过不覆盖）。
    // OPT-18：取消在模型间隙检查——在途的单个文件传输不打断，已完成部分保留
    const transferItem = async (/** @type {TransferItem} */ item) => {
      const { id, targetPath, relKey } = item
      try {
        // copyFile/rename 不创建父目录：先确保目标相对目录存在（相对路径镜像）
        await fs.mkdir(path.dirname(targetPath), { recursive: true })
        if (transferMode === 'move') {
          await moveFile(id, targetPath)
        } else {
          await fs.copyFile(id, targetPath)
        }
        /** @type {string[]} */
        const copiedSidecars = []
        // sidecar 存在性由 statSidecarSet 一次并行 stat 得出：候选固定为
        // 文本/info + 7 个预览图扩展名，绝大多数并不存在，原实现逐候选串行
        // access 让每个模型各付 9 次串行往返。实际存在的 sidecar 再经有界
        // 并发传输——模型级并发之外，单个模型内部也不再串行等待。
        // 各 sidecar 相互独立（源名与目标名一一对应），并发不改变传输结果。
        const { files: sidecarFiles, stats: sidecarStats } =
          await statSidecarSet(id)
        await runWithConcurrency(
          sidecarFiles.filter((_, i) => sidecarStats[i] !== null),
          async (sidecar) => {
            // sidecar 由库内 id 派生（同目录换扩展名），toRelKey 必为非空
            const dest = path.join(
              targetRoot,
              /** @type {string} */ (toRelKey(sidecar)),
            )
            try {
              if (transferMode === 'move') {
                await moveFile(sidecar, dest)
              } else {
                await copyIfMissing(sidecar, dest)
              }
              copiedSidecars.push(sidecar)
            } catch (err) {
              // sidecar 传输失败不阻塞模型本体
              logger.warn(
                `sidecar 跨库传输失败（不影响模型）: ${sidecar} ${errorMessage(err)}`,
              )
            }
          },
          SIDECAR_TRANSFER_CONCURRENCY,
        )
        item.copiedSidecars = copiedSidecars
        transferred.push(item)
        transferredBytes += item.size
      } catch (err) {
        failed.push({ id, error: `文件传输失败: ${errorMessage(err)}` })
        rollbackKeys.push(relKey)
        // move 半途失败（如跨盘拷贝中断）：rename 原子（源仍在）或 copy 已删源
        // （目标半文件），清掉目标半成品
        try {
          await fs.rm(targetPath, { force: true })
        } catch {
          /* 清理失败留待目标库健康检查 */
        }
      }
      reportProgress()
    }
    if (transferMode === 'copy') {
      // copy 模式 3 路并发（OPT-18）：文件级 copyFile 相互独立，重叠磁盘等待；
      // 已取消后未开始的项直接跳过（worker 顶部检查）
      await runWithConcurrency(
        planned,
        async (item) => {
          if (aborted()) return
          await transferItem(item)
        },
        TRANSFER_COPY_CONCURRENCY,
      )
    } else {
      // move 保持串行：源清理与「先写后传」回滚语义依赖确定性顺序
      for (const item of planned) {
        if (aborted()) break
        await transferItem(item)
      }
    }
    // 取消收尾（OPT-18）：计划内未传输的条目回滚目标元数据——否则目标库
    // 残留「有标注无文件」的幽灵条目（先写后传顺序的配套措施）
    if (aborted() && metaWritten > 0) {
      const settledIds = new Set([
        ...transferred.map((i) => i.id),
        ...failed.map((f) => f.id),
      ])
      for (const item of planned) {
        if (!settledIds.has(item.id)) rollbackKeys.push(item.relKey)
      }
    }
    // 失败项回滚目标元数据条目（先写后传顺序的配套措施）
    if (rollbackKeys.length > 0 && metaWritten > 0) {
      try {
        const store = await readTargetStore(targetRoot)
        for (const relKey of rollbackKeys) delete store.models[relKey]
        await writeTargetStore(targetRoot, store)
      } catch (err) {
        logger.warn(
          `失败项元数据回滚失败（目标库健康检查可清理无效条目）: ${errorMessage(err)}`,
        )
      }
    }

    // move 模式：清理源（源元数据 + 已不存在于源位置的文件无需处理）
    if (transferMode === 'move') {
      for (const item of transferred) {
        removeModelMeta(item.id)
      }
      if (transferred.length > 0) {
        try {
          // B3：有等待上限——挂起磁盘上超时按未静止降级（防抖链会重试补写），
          // 不卡死 'import' 维护锁
          await flushStoreSaveBounded()
        } catch (err) {
          logger.warn(
            `源库元数据落盘失败（防抖链会重试）: ${errorMessage(err)}`,
          )
        }
      }
    }

    logger.info(
      `跨库${transferMode === 'move' ? '移动' : '复制'}${aborted() ? '已取消' : '完成'}: ${transferred.length} 个 → ${targetRoot}` +
        `（跳过 ${skipped.length}，失败 ${failed.length}，元数据迁移 ${metaWritten} 条）`,
    )
    reportProgress(true)
    return {
      transferred: transferred.length,
      mode: transferMode,
      targetRoot,
      failed,
      skipped,
      ...(aborted() ? { canceled: true } : {}),
    }
  })
}
