import { BrowserWindow, dialog } from 'electron'
import fs from 'node:fs/promises'
import path from 'node:path'
import logger from '../logger'
import { pruneOldestFiles } from '../utils'
import { runMaintenance } from './maintenance-lock'
import {
  COVERS_DIR,
  DATA_DIR,
  DATA_FILE,
  LIB_SETTINGS_FILE,
  flushSettingsSaveBounded,
  flushStoreSaveBounded,
  getCurrentRoot,
  getModelMeta,
  normalizeLibrarySettings,
  normalizeStoreDataAsync,
  saveLibrarySettings,
  setModelMeta,
  beginRootReloadWindow,
  suppressLibrarySettingsSave,
} from './store'
import { notifyStoreSaveError } from './store-events'
import { LIB_PREFIX, parseBackupManifest } from './backup-format'
import {
  readBackupManifest,
  streamBackupZip,
  unzipBackupEntries,
} from './backup-zip'
import { parseJsonOffThread, serializeJsonOffThread } from './json-serializer'
import { errorCode, errorMessage } from '../../shared/error-text'

/**
 * 备份恢复流程（O2 拆分）：
 * 全量恢复走「流式解出 → 校验规范化 → 目录交换」：既有数据留 .bak 可回滚，
 * 恢复中断/失败不在用户目录留半成品；选择性/元数据备份（FN-08 partial）
 * 走「合并恢复」：只把备份中的模型标注合并进当前库，保留现有封面与其他模型。
 * 全程与扫描/切库互斥（V-02 维护锁）。
 */

/** 备份文件大小上限（O5/B-04）：压缩包本身仍做上限校验，避免超大文件
 * 长时间占用磁盘/CPU；解压侧另有逐条与总量限制（backup-zip） */
const MAX_BACKUP_BYTES = 2 * 1024 * 1024 * 1024

/** 恢复临时目录前缀（解出校验用，成功即改名，残留即垃圾） */
const RESTORE_TMP_PREFIX = `${DATA_DIR}.restore-`
/** 覆盖恢复时旧数据的留存目录前缀 */
const BACKUP_DIR_PREFIX = `${DATA_DIR}.bak-`

/* ---------------- 进度广播（P3-1：条目级，分钟级解压不再无反馈） ---------------- */

/** 进度推送节流间隔（ms）：数百封面的逐条落盘不刷爆 IPC（与导出侧同一口径） */
const RESTORE_PROGRESS_INTERVAL_MS = 200
let lastRestoreProgressAt = 0

/**
 * 向全部存活窗口广播恢复进度（与导出侧 broadcastBackupProgress 同一模式）。
 * force=true 绕过节流（初始帧与结束帧必达）。
 * @param {{stage: string, done: number, total: number, finished?: boolean}} progress 进度快照
 * @param {boolean} [force] 是否绕过节流
 */
function broadcastRestoreProgress(progress, force = false) {
  const now = Date.now()
  if (!force && now - lastRestoreProgressAt < RESTORE_PROGRESS_INTERVAL_MS) {
    return
  }
  lastRestoreProgressAt = now
  for (const win of BrowserWindow.getAllWindows()) {
    if (!win.isDestroyed()) {
      win.webContents.send('models:backupProgress', progress)
    }
  }
}

/**
 * 路径存在性判断（不区分文件/目录）
 * @param {string} p 路径
 * @returns {Promise<boolean>}
 */
async function pathExists(p) {
  try {
    await fs.access(p)
    return true
  } catch {
    return false
  }
}

/**
 * 清理恢复过程的残留目录（OPT-18）：
 * - `.modelvault.restore-*`：解出用临时目录，正常流程结束时应已改名，存在即残留；
 * - `.modelvault.bak-*`：覆盖恢复的旧数据留存，仅保留最新一份（keepBak），
 *   更早的属可重复生成的陈旧副本——不清除会在用户模型目录无限累积
 *   （每份含全部封面，可达数百 MB）。
 * 单项删除失败仅告警，不中断恢复主流程。
 * @param {string} root 目标模型根目录
 * @param {string} keepBakName 本次恢复生成的 .bak 目录名（basename；无既有数据时为空串）
 */
async function pruneRestoreArtifacts(root, keepBakName) {
  let entries
  try {
    entries = await fs.readdir(root)
  } catch {
    return
  }
  // #48：本次恢复目标原本无 .modelvault（keepBakName 为空串）时，现存
  // .bak-* 可能是崩溃于两次 rename 之间遗留的唯一旧数据副本，不得清除
  const canPruneBak = keepBakName !== ''
  for (const name of entries) {
    const isStaleTmp = name.startsWith(RESTORE_TMP_PREFIX)
    const isOldBackup =
      canPruneBak && name.startsWith(BACKUP_DIR_PREFIX) && name !== keepBakName
    if (!isStaleTmp && !isOldBackup) continue
    await fs
      .rm(path.join(root, name), { recursive: true, force: true })
      .catch((err) => {
        logger.warn(`清理恢复残留目录失败: ${err.message}`)
      })
  }
}

/**
 * 从备份恢复库数据到目标模型根目录（流式解出 → 校验 → 目录交换）：
 * 既有数据留 .bak 而非直接删除，恢复中断可回滚；失败即清理本次临时目录，
 * 成功后按「仅保留最新 .bak」治理残留（OPT-18）。
 * OPT-10：封面在解压完成时直接写入临时目录，不再先聚合到内存条目表；
 * store/settings 等小条目仍保留在内存中用于校验与规范化。
 * @param {string} root 目标模型根目录
 * @param {string} filePath 备份 zip 路径
 * @param {number} [skippedCovers] 解压阶段跳过的非法封面条目数（B-04）
 * @param {boolean} [restoreSettings] 是否恢复备份中的库设置（manifest.settings）
 * @param {number} [expectedCovers] 清单声明的封面总数（P3-1 进度分母，未知为 0）
 * @returns {Promise<{root: string, models: number, covers: number, skipped: number,
 *   settingsRestored: boolean}>}
 */
async function restoreLibrary(
  root,
  filePath,
  skippedCovers = 0,
  restoreSettings = true,
  expectedCovers = 0,
) {
  // V-02：恢复会整体替换目标库的 .modelvault，必须与扫描/局部扫描/切库互斥。
  // 拿不到锁时抛出 EBUSY，由 importBackup 转换为「正在…，请稍候」
  return runMaintenance('restore', root, () =>
    restoreLibraryLocked(
      root,
      filePath,
      skippedCovers,
      restoreSettings,
      expectedCovers,
    ),
  )
}

/**
 * 恢复库数据（调用方已持有全局维护锁）。
 * @param {string} root 目标模型根目录
 * @param {string} filePath 备份 zip 路径
 * @param {number} skippedCovers 解压阶段跳过的非法封面条目数
 * @param {boolean} restoreSettings 是否恢复备份中的库设置
 * @param {number} expectedCovers 清单声明的封面总数（P3-1 进度分母）
 */
async function restoreLibraryLocked(
  root,
  filePath,
  skippedCovers = 0,
  restoreSettings = true,
  expectedCovers = 0,
) {
  // 静止两路写盘链（B1/B-02 修复配套）：在途的防抖/原子写完成于目录交换之后时，
  // 其 rename 会把恢复前的旧数据覆盖到刚恢复的 store.json / settings.json 上。
  // 恢复目标为当前激活根时风险最大；对其他根 flush 只是把当前根待落盘数据
  // 写进其自身文件，无副作用。
  // B3：flush 有等待上限——挂起磁盘上无限等待会把恢复持有的全局维护锁永久
  // 卡死；超时必须取消恢复：继续交换目录会让迟到的旧写入落进恢复结果之上
  const [storeFlushed, settingsFlushed] = await Promise.all([
    flushStoreSaveBounded(),
    flushSettingsSaveBounded(),
  ])
  if (!storeFlushed || !settingsFlushed) {
    throw new Error(
      '磁盘无响应：等待在途数据落盘超时，已取消恢复（继续可能让迟到的旧写入覆盖恢复结果）。请检查模型库磁盘连接后重试',
    )
  }

  // B-02 设置侧屏障（#47）：入口 flush 只静止恢复发起时刻的写盘链，流式解压
  // 可达分钟级——期间用户改设置触发的库设置防抖写，会在既有数据让位
  // （.modelvault → .bak）后用非递归 mkdir 把 .modelvault 重建为只含
  // settings.json 的空目录，令目录交换与回滚双双失败。与元数据侧
  // saveSuppressedRoot 同一口径：抑制窗口内丢弃目标根的库设置待写快照
  // （修改保留在内存；恢复目标为当前库时随重载对齐恢复结果），
  // 解除与流程退出绑定（finally），失败路径同样不遗留抑制
  suppressLibrarySettingsSave(root)
  // B-02 元数据侧屏障（#152）：与设置侧同一风险模型——解压可达分钟级，
  // 期间无锁 IPC 元数据写入经防抖落盘会把恢复前内存写进刚交换出的新
  // .modelvault（迟到 delta 还会被 loadData 回放覆盖恢复结果），防抖定时器
  // 落在两次 rename 之间还会用非递归 mkdir 重建空 .modelvault 令交换与
  // 回滚双双失败。屏障仅对当前激活根生效（恢复到其他库时本根保存照常）。
  // 解除不在本层 finally：维护锁在 restoreLibrary 返回时已释放，善后链的
  // awaitThumbDrain 可达数分钟，窗口必须延续到内存重载完成——解除绑定到
  // ipc/models/backup.js 善后链退出的 endRootReloadWindow（幂等，失败/取消
  // 路径由同一 finally 兜底解除）
  beginRootReloadWindow(root)
  const dataDir = path.join(root, DATA_DIR)
  const stamp = Date.now()
  const tmpDir = `${dataDir}.restore-${stamp}`
  const coversDir = path.join(tmpDir, COVERS_DIR)
  let covers = 0
  // P3-1：解压尚未开始先广播初始帧（flush/覆盖确认可能耗时数秒，浮条先出现）
  broadcastRestoreProgress(
    { stage: 'restore', done: 0, total: expectedCovers },
    true,
  )
  try {
    await fs.rm(tmpDir, { recursive: true, force: true })
    await fs.mkdir(coversDir, { recursive: true })
    const stats = { skippedCovers }
    const decoder = new TextDecoder()
    // 封面解压完成即交由有界写队列落盘（O7）：临时目录仅承载文件，
    // 内存中只保留排队/在写的少量封面字节。
    // P3-1：封面落盘进度经节流广播（分母为清单声明的封面总数）
    const unzipped = await streamBackupZip(filePath, {
      stats,
      expectedCovers,
      onProgress: (progress) => broadcastRestoreProgress(progress),
      // name 由 safeCoverName 校验过（不安全条目在解压阶段已跳过），此处可直接落盘
      coverWriter: async (name, data) => {
        await fs.writeFile(path.join(coversDir, name), data)
        covers += 1
      },
    })

    const storeBytes = unzipped[`${LIB_PREFIX}${DATA_FILE}`]
    if (!storeBytes) throw new Error('备份缺少库元数据')
    const storeText = decoder.decode(storeBytes)
    // 落盘前先校验 JSON 并规范化（B-04）：备份来自不可信来源，
    // store.json 的键与字段必须按与磁盘加载相同的规则清洗（原型污染/超大字段）
    // B1：大库备份内的 store.json（上限 256MB）解析移出主线程
    const parsed = await parseJsonOffThread(storeText)
    // PERF-NORMALIZE：规范化分片让出事件循环（与 loadData 同一实现口径），
    // 恢复期间主进程不再因逐条重建元数据而出现数百毫秒长任务
    const sanitized = await normalizeStoreDataAsync(parsed)
    // O6：规范化结果的序列化同样移出主线程——大库 store.json（上限 256MB）
    // 的 stringify 在主线程会持续占用事件循环数百 ms 到秒级；紧凑格式与
    // 缩进格式语义等价，仅磁盘字节差异
    const sanitizedText = (await serializeJsonOffThread(sanitized)).text
    const sourceCount =
      parsed &&
      typeof parsed === 'object' &&
      parsed.models &&
      typeof parsed.models === 'object'
        ? Object.keys(parsed.models).length
        : 0
    if (Object.keys(sanitized.models).length !== sourceCount) {
      logger.warn(
        `备份元数据已清洗: ${sourceCount} → ${Object.keys(sanitized.models).length} 条（剔除非法键/字段）`,
      )
    }
    await fs.writeFile(path.join(tmpDir, DATA_FILE), sanitizedText)

    let settingsRestored = false
    if (restoreSettings && unzipped['settings.json']) {
      // 库设置随备份恢复（设置随模型库走）：写入临时目录，随目录交换原子生效
      const parsedSettings = await parseJsonOffThread(
        decoder.decode(unzipped['settings.json']),
      )
      const normalizedSettings = normalizeLibrarySettings(parsedSettings)
      await fs.writeFile(
        path.join(tmpDir, LIB_SETTINGS_FILE),
        // O6：与 store.json 同一卸载口径，复用单例 worker
        (await serializeJsonOffThread(normalizedSettings)).text,
      )
      settingsRestored = true
    }

    // 交换：既有目录让位到 .bak，临时目录上位；上位失败则回滚，目标目录不留半成品
    let bakDir = ''
    if (await pathExists(dataDir)) {
      bakDir = `${dataDir}.bak-${stamp}`
      await fs.rename(dataDir, bakDir)
      try {
        await fs.rename(tmpDir, dataDir)
      } catch (err) {
        await fs.rename(bakDir, dataDir)
        throw err
      }
    } else {
      await fs.rename(tmpDir, dataDir)
    }

    // 残留治理（OPT-18）：更早的 .bak 仅保留本次一份；历史 .restore 临时目录清除
    await pruneRestoreArtifacts(root, bakDir ? path.basename(bakDir) : '')
    return {
      root,
      models: Object.keys(sanitized.models).length,
      covers,
      skipped: stats.skippedCovers,
      settingsRestored,
    }
  } catch (err) {
    // 失败兜底：清理本次解出的临时目录，不在用户模型目录留垃圾
    await fs.rm(tmpDir, { recursive: true, force: true }).catch(() => {})
    throw err
  } finally {
    suppressLibrarySettingsSave(null)
    // P3-1：恢复收尾（成败皆然）广播结束帧，渲染层浮条据此隐藏
    broadcastRestoreProgress(
      { stage: 'restore', done: 0, total: 0, finished: true },
      true,
    )
  }
}

/**
 * 选择性恢复前的 store.json 快照（最多保留 10 份，失败不阻断恢复）
 * @param {string} root 目标模型根目录
 * @param {number} stamp 快照时间戳（Date.now()）
 * @returns {Promise<string>} 快照路径（失败/无源文件为空串）
 */
async function snapshotSelectiveStore(root, stamp) {
  const source = path.join(root, DATA_DIR, DATA_FILE)
  if (!(await pathExists(source))) return ''
  const dir = path.join(root, DATA_DIR, 'backups')
  try {
    await fs.mkdir(dir, { recursive: true })
    const dest = path.join(dir, `store-selective-${stamp}.json`)
    await fs.copyFile(source, dest)
    const names = (await fs.readdir(dir))
      .filter((name) => name.startsWith('store-selective-'))
      .sort()
    await pruneOldestFiles(dir, names, 10)
    return dest
  } catch (err) {
    logger.warn(`选择性恢复前快照失败（继续合并）: ${errorMessage(err)}`)
    return ''
  }
}

/**
 * 选择性/元数据备份的合并恢复（FN-08）：
 * 与全量恢复的目录交换不同，这里只把备份中的模型标注合并进当前库，
 * 保留现有封面与其他模型；同名相对路径以备份内容覆盖。
 * 仅支持当前激活库（setModelMeta 以当前根目录为基准）。
 * @param {string} root 当前激活模型根目录
 * @param {string} filePath 备份 zip
 * @param {import('./backup-format').BackupManifest} manifest 已校验的清单
 * @returns {Promise<{root: string, models: number, covers: number, skipped: number,
 *   settingsRestored: boolean, partial: boolean, mode: string, backupPath: string}>}
 */
async function restorePartialLibrary(root, filePath, manifest) {
  return runMaintenance('restore', root, async () => {
    // B3：与全量恢复同一底线——持锁期间不得以无上限 flush 永久卡死
    const [storeFlushed, settingsFlushed] = await Promise.all([
      flushStoreSaveBounded(),
      flushSettingsSaveBounded(),
    ])
    if (!storeFlushed || !settingsFlushed) {
      throw new Error(
        '磁盘无响应：等待在途数据落盘超时，已取消恢复（继续可能让迟到的旧写入覆盖合并结果）。请检查模型库磁盘连接后重试',
      )
    }
    const dataDir = path.join(root, DATA_DIR)
    const coversDir = path.join(dataDir, COVERS_DIR)
    await fs.mkdir(coversDir, { recursive: true })

    // 封面同名不覆盖（既有文件优先）；新文件直接写入当前库封面目录。
    // 若后续校验/合并失败，删除本次新写入的封面，避免在库内留下半成品。
    let covers = 0
    /** @type {string[]} */
    const writtenCovers = []
    // P3-1：合并恢复初始帧（flush 后、解压前浮条先出现）
    broadcastRestoreProgress(
      {
        stage: 'restore',
        done: 0,
        total: manifest.library?.covers || 0,
      },
      true,
    )
    try {
      const unzipped = await streamBackupZip(filePath, {
        expectedCovers: manifest.library?.covers || 0,
        onProgress: (progress) => broadcastRestoreProgress(progress),
        coverWriter: async (name, data) => {
          const dest = path.join(coversDir, name)
          // CodeQL #15：access 预检 + writeFile 存在 check-then-write 竞态，
          // 改用 wx 独占创建标志——已存在即 EEXIST 原子失败，语义与原
          // 「不覆盖既有封面」一致且无竞态窗口
          try {
            await fs.writeFile(dest, data, { flag: 'wx' })
          } catch (err) {
            if (errorCode(err) === 'EEXIST') return
            throw err
          }
          writtenCovers.push(dest)
          covers += 1
        },
      })
      const storeBytes = unzipped[`${LIB_PREFIX}${DATA_FILE}`]
      if (!storeBytes) throw new Error('备份缺少库元数据')
      // B1：与全量恢复（restoreLibraryLocked）同一降载语义——大库备份内的
      // store.json（上限 256MB）解析移出主线程，合并恢复期间主进程不再冻结
      // 数百毫秒至秒级（OPT-5）；小文本由 parseJsonOffThread 按阈值留在主线程
      const parsed = await parseJsonOffThread(
        new TextDecoder().decode(storeBytes),
      )
      // PERF-NORMALIZE：分区恢复的清洗同样分片让出事件循环
      const sanitized = await normalizeStoreDataAsync(parsed)
      const stamp = Date.now()
      const backupPath = await snapshotSelectiveStore(root, stamp)

      let added = 0
      let updated = 0
      let skipped = 0
      const metadataOnly = manifest.mode === 'metadata'
      for (const [relKey, meta] of Object.entries(sanitized.models)) {
        const abs = path.join(root, relKey)
        const existed = Boolean(getModelMeta(abs))
        // metadata-only 备份不含封面：清空封面引用，避免恢复后指向不存在的文件
        const incoming = metadataOnly
          ? { ...meta, covers: [], cover: '' }
          : meta
        const saved = setModelMeta(abs, incoming)
        if (!saved) {
          skipped += 1
          continue
        }
        if (existed) updated += 1
        else added += 1
      }
      // B3：合并后落盘有等待上限——超时不阻断返回（合并结果在内存中已生效，
      // 写盘链恢复后由防抖/重试机制补写），但必须如实告知用户「尚未落盘」
      const mergedFlushed = await flushStoreSaveBounded()
      if (!mergedFlushed) {
        notifyStoreSaveError(
          new Error(
            '恢复合并的标注暂未落盘（磁盘无响应），修改保留在内存，磁盘恢复后将自动补写',
          ),
        )
      }
      logger.info(
        `选择性备份已合并: ${filePath} → ${root}（新增 ${added} / 更新 ${updated} / 跳过 ${skipped}）`,
      )
      return {
        root,
        models: added + updated,
        covers,
        skipped,
        settingsRestored: false,
        partial: true,
        mode: manifest.mode || 'selected',
        added,
        updated,
        backupPath,
      }
    } catch (err) {
      for (const file of writtenCovers) {
        await fs.rm(file, { force: true }).catch(() => {})
      }
      throw err
    } finally {
      // P3-1：合并恢复收尾（成败皆然）广播结束帧，渲染层浮条据此隐藏
      broadcastRestoreProgress(
        { stage: 'restore', done: 0, total: 0, finished: true },
        true,
      )
    }
  })
}

/**
 * 从备份恢复：依次经原生对话框完成「选备份文件 →（含库数据时）选目标文件夹
 * → 覆盖确认」，全流程在主进程完成，渲染进程一次调用即可。
 * @param {import('electron').BrowserWindow} win 父窗口
 * @returns {Promise<import('./backup-format').BackupRestoreResult>}
 */
export async function importBackup(win) {
  const pick = await dialog.showOpenDialog(win, {
    title: '选择备份文件',
    properties: ['openFile'],
    filters: [{ name: 'ModelVault 备份', extensions: ['zip'] }],
  })
  if (pick.canceled || !pick.filePaths[0]) return { canceled: true }
  const filePath = pick.filePaths[0]

  let manifestBytes
  try {
    // 大小预检（O5）：先于读取——超大压缩包长时间占用磁盘/CPU；
    // 解压侧另有逐条与总量上限（B-04）
    const fileStat = await fs.stat(filePath)
    if (fileStat.size > MAX_BACKUP_BYTES) {
      return {
        error: `备份文件超过 ${Math.floor(MAX_BACKUP_BYTES / 1024 / 1024 / 1024)}GB，为避免内存占用过高已停止恢复；请手动复制 .modelvault 文件夹`,
      }
    }
    // 第一遍：流式只读 manifest（B-04）。无效备份不进入完整解压。
    manifestBytes = await readBackupManifest(filePath)
  } catch (err) {
    return { error: `备份文件读取失败: ${errorMessage(err)}` }
  }
  const parsedManifest = parseBackupManifest(manifestBytes)
  if (!parsedManifest.ok) return { error: parsedManifest.error }
  // ok=true 时 parseBackupManifest 恒携带 manifest（backup-format 内部不变式）
  const manifest = /** @type {import('./backup-format').BackupManifest} */ (
    parsedManifest.manifest
  )

  // FN-08：选择性/元数据备份走合并恢复（不替换目录、不恢复设置）。
  // 仅支持当前激活库——合并基于当前根的相对路径关联。
  if (manifest.partial === true) {
    const root = getCurrentRoot()
    if (!root) {
      return {
        error: '选择性备份只能合并到当前激活的模型库，请先打开目标模型库',
        settingsRestored: false,
        partial: true,
      }
    }
    const count =
      manifest.library && Number.isFinite(manifest.library.models)
        ? manifest.library.models
        : 0
    const choice = await dialog.showMessageBox(win, {
      type: 'warning',
      title: '合并恢复确认',
      message: `将把备份中的 ${count} 个模型标注合并到当前模型库`,
      detail:
        `目标：${root}\n` +
        '同名模型的标注会被备份内容覆盖；现有封面与其他模型保持不变。' +
        '恢复前会自动快照 store.json（.modelvault/backups/）。',
      buttons: ['取消', '合并恢复'],
      defaultId: 0,
      cancelId: 0,
    })
    if (choice.response !== 1) {
      return { error: '已取消合并恢复', settingsRestored: false, partial: true }
    }
    try {
      const libraryRestored = await restorePartialLibrary(
        root,
        filePath,
        manifest,
      )
      return {
        settingsRestored: false,
        libraryRestored,
        skipped: libraryRestored.skipped,
      }
    } catch (err) {
      if (errorCode(err) === 'EBUSY') {
        return {
          error: errorMessage(err),
          settingsRestored: false,
          partial: true,
        }
      }
      logger.warn(`选择性备份合并失败: ${errorMessage(err)}`)
      return {
        error: `选择性备份合并失败: ${errorMessage(err)}`,
        settingsRestored: false,
        partial: true,
      }
    }
  }

  // 第二遍在确定恢复路径后再执行：
  // - 含库数据：先选目标目录，再在维护锁内流式解压，封面逐张落盘；
  // - 仅设置：跳过封面解压，只读取设置/元数据。
  // 库设置随模型库走：含库数据时写入目标库的 .modelvault/settings.json；
  // 引导字段（激活库/库列表）一律剥离，避免恢复到任意文件夹时劫持本机库列表。
  if (manifest.library) {
    const target = await dialog.showOpenDialog(win, {
      title: '选择要恢复到的模型文件夹',
      properties: ['openDirectory'],
    })
    if (target.canceled || !target.filePaths[0]) {
      return {
        error: '已取消选择目标文件夹（设置与库数据均未恢复）',
        settingsRestored: false,
        partial: true,
      }
    }
    const root = target.filePaths[0]
    if (await pathExists(path.join(root, DATA_DIR))) {
      const choice = await dialog.showMessageBox(win, {
        type: 'warning',
        title: '覆盖确认',
        message: '目标文件夹已存在关联数据（.modelvault）',
        detail:
          '恢复将覆盖其中的标注与封面。现有数据会先备份为 .modelvault.bak-<时间戳>（仅保留最新一份，更早的自动清理），确认无误后可手动删除。',
        buttons: ['取消', '覆盖恢复'],
        defaultId: 0,
        cancelId: 0,
      })
      if (choice.response !== 1) {
        return {
          error: '已取消覆盖恢复（设置与库数据均未恢复）',
          settingsRestored: false,
          partial: true,
        }
      }
    }
    try {
      const libraryRestored = await restoreLibrary(
        root,
        filePath,
        0,
        manifest.settings === true,
        manifest.library?.covers || 0,
      )
      logger.info(
        `备份已恢复: ${filePath} → ${root}（${libraryRestored.models} 模型 / ${libraryRestored.covers} 封面）`,
      )
      return {
        settingsRestored: libraryRestored.settingsRestored,
        libraryRestored,
        skipped: libraryRestored.skipped,
      }
    } catch (err) {
      logger.warn(`备份恢复失败: ${errorMessage(err)}`)
      return {
        error: `库数据恢复失败: ${errorMessage(err)}`,
        settingsRestored: false,
        partial: true,
      }
    }
  }

  // 仅设置的备份（无库数据，含旧格式 settings-only）：写入当前激活库随库生效；
  // 尚无激活库时无处落盘，保持未恢复状态。
  // skipCovers：此路径不恢复库数据，封面条目连解压都不做，避免无效内存/CPU。
  let unpacked
  try {
    unpacked = await unzipBackupEntries(filePath, { skipCovers: true })
  } catch (err) {
    return { error: `备份文件解压失败: ${errorMessage(err)}` }
  }
  /** @type {ReturnType<typeof normalizeLibrarySettings>|null} */
  let settingsPayload = null
  if (manifest.settings && unpacked.files['settings.json']) {
    try {
      const parsed = JSON.parse(
        new TextDecoder().decode(unpacked.files['settings.json']),
      )
      settingsPayload = normalizeLibrarySettings(parsed)
    } catch (err) {
      return { error: `备份中的设置数据损坏: ${errorMessage(err)}` }
    }
  }
  if (settingsPayload) {
    const root = getCurrentRoot()
    if (root) {
      try {
        // 与库恢复一致：设置写入也需与扫描/切库互斥（V-02）
        await runMaintenance('restore', root, async () => {
          // #49：入口先有界静止设置写盘链（与全量/合并恢复同一底线）——恢复前
          // 防抖窗口内的旧快照若在 saveLibrarySettings 入链后才冲刷，会排入
          // 链尾更后位置，以旧值覆盖恢复结果；超时按 B3 取消恢复
          const settingsFlushed = await flushSettingsSaveBounded()
          if (!settingsFlushed) {
            throw new Error(
              '磁盘无响应：等待在途数据落盘超时，已取消恢复（继续可能让迟到的旧写入覆盖恢复结果）。请检查模型库磁盘连接后重试',
            )
          }
          return saveLibrarySettings(root, settingsPayload)
        })
      } catch (err) {
        if (errorCode(err) === 'EBUSY') {
          return { error: errorMessage(err), settingsRestored: false }
        }
        logger.warn(`备份中的库设置恢复失败: ${errorMessage(err)}`)
        return {
          error: `库设置恢复失败: ${errorMessage(err)}`,
          settingsRestored: false,
        }
      }
      logger.info(`备份中的库设置已写入当前模型库: ${root}`)
      return { settingsRestored: true }
    }
    logger.warn('备份含库设置但当前无激活模型库，设置未恢复')
  }
  return { settingsRestored: false }
}
