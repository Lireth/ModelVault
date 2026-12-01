import { app, BrowserWindow, dialog } from 'electron'
import fs from 'node:fs/promises'
import path from 'node:path'
import logger from '../logger'
import {
  COVERS_DIR,
  DATA_DIR,
  DATA_FILE,
  flushSettingsSaveBounded,
  flushStoreSaveBounded,
  getCurrentRoot,
  getLibrarySettings,
  toRelKey,
} from './store'
import {
  BACKUP_FORMAT,
  BACKUP_VERSION,
  PARTIAL_BACKUP_VERSION,
} from './backup-format'
import { MAX_COVERS_BYTES, writeBackupZipToFile } from './backup-zip'
import { renameReplacing } from './atomic-write'
import { runMaintenance } from './maintenance-lock'
import { parseJsonOffThread, serializeJsonOffThread } from './json-serializer'
import { errorCode, errorMessage } from '../../shared/error-text'

/**
 * 备份导出流程（O2 拆分）：
 * 将库设置（settings.json，不含激活库/库列表）与当前模型库的关联存储
 * （store.json 与 covers/）打包为 zip；thumbs/ 为可再生产物，不纳入备份。
 * 支持三种范围（FN-08）：full 完整库 / selected 仅选中模型（含其封面）/
 * metadata 全库标注但不含封面（体积小，用于快速迁移/审阅）。
 */

/** 封面读写的有限并发数：比串行快，同时避免数百个文件句柄一次性打开 */
const COVER_IO_CONCURRENCY = 8

/** 导出临时包进程内单调序号（A1）：并发导出各自独立 tmp，互不截断/互不清理踩踏 */
let exportTmpSeq = 0

/* ---------------- 进度广播（P3-1：条目级，分钟级打包不再无反馈） ---------------- */

/** 进度推送节流间隔（ms）：数百封面的逐条完成不刷爆 IPC（与传输进度同一口径） */
const BACKUP_PROGRESS_INTERVAL_MS = 200
let lastBackupProgressAt = 0

/**
 * 向全部存活窗口广播备份进度（与 transferProgress 同一广播模式）。
 * force=true 绕过节流（初始帧与结束帧必达）。
 * @param {{stage: string, done: number, total: number, finished?: boolean}} progress 进度快照
 * @param {boolean} [force] 是否绕过节流
 */
function broadcastBackupProgress(progress, force = false) {
  const now = Date.now()
  if (!force && now - lastBackupProgressAt < BACKUP_PROGRESS_INTERVAL_MS) return
  lastBackupProgressAt = now
  for (const win of BrowserWindow.getAllWindows()) {
    if (!win.isDestroyed()) {
      win.webContents.send('models:backupProgress', progress)
    }
  }
}

/**
 * 有限并发映射（A-01）：固定数量的 worker 抢占式领取任务，
 * 结果按输入下标归位（顺序稳定）。
 * @template T, R
 * @param {T[]} items 输入列表
 * @param {number} limit 最大并发数
 * @param {(item: T, index: number) => Promise<R>} task 单任务执行器
 * @returns {Promise<R[]>} 与输入同序的结果
 */
async function mapLimit(items, limit, task) {
  const results = new Array(items.length)
  let cursor = 0
  const worker = async () => {
    while (cursor < items.length) {
      const i = cursor++
      results[i] = await task(/** @type {T} */ (items[i]), i)
    }
  }
  await Promise.all(
    Array.from({ length: Math.min(limit, items.length) }, () => worker()),
  )
  return results
}

/**
 * 组装备份 zip 的各部件（无对话框核心，OPT-07 自动备份复用）：
 * 静止写盘链 → 读库设置与关联存储 → 按范围裁剪，返回 zip 部件与统计。
 * @param {{mode?: 'full'|'selected'|'metadata', ids?: string[]}} [options]
 *   full（默认）：完整库备份；selected：仅选中模型；metadata：全库标注
 *   但不含封面（体积小，用于快速迁移/审阅与自动备份）
 * @returns {Promise<any>} 成功 {parts, models, covers, mode, partial}；
 *   失败 {error}（无可备份标注等）
 */
export async function buildBackupParts(options = {}) {
  // B-02：先静止两路写盘链再读磁盘——标注为 500ms 防抖落盘，
  // 刚修改的备注/标签若不 flush 不会进入备份（用户以为已备份）。
  // B3：flush 有等待上限——挂起磁盘（死亡网络盘/半挂载 USB）上无限等待会
  // 把导出（以及持锁的自动备份）永久卡死；超时即取消导出并如实告知，
  // 绝不产出可能缺少最近标注却声称成功的备份
  const [storeFlushed, settingsFlushed] = await Promise.all([
    flushStoreSaveBounded(),
    flushSettingsSaveBounded(),
  ])
  if (!storeFlushed || !settingsFlushed) {
    return {
      error:
        '磁盘无响应：等待数据落盘超时，已取消导出（此时导出的备份可能缺少最近的标注或设置修改）。请检查模型库磁盘连接后重试',
    }
  }
  // 库设置随模型库走：备份当前库的设置（不含引导字段）——恢复到任意
  // 模型文件夹时配置随包生效，且不会劫持本机的激活库/库列表
  const librarySettings = getLibrarySettings()
  const root = getCurrentRoot()
  const mode =
    options.mode === 'selected' || options.mode === 'metadata'
      ? options.mode
      : 'full'
  const partial = mode !== 'full'
  const settingsText = JSON.stringify(librarySettings, null, 2)
  /** @type {import('./backup-format').BackupManifest} */
  const manifest = {
    app: BACKUP_FORMAT,
    // 部分备份使用更高版本号：旧应用不认识 partial，需显式拒绝而非按全量恢复
    version: partial ? PARTIAL_BACKUP_VERSION : BACKUP_VERSION,
    createdAt: new Date().toISOString(),
    appVersion: app.getVersion(),
    settings: true,
    mode,
    partial,
  }

  let models = 0
  let covers = 0
  let storeText = ''
  const coverFiles = []
  if (root) {
    const storeFile = path.join(root, DATA_DIR, DATA_FILE)
    const coversDir = path.join(root, DATA_DIR, COVERS_DIR)
    /** store.json 解析结果（不可信 JSON，逐字段运行时校验） */
    /** @type {Record<string, any>|null} */
    let parsedStore = null
    try {
      storeText = await fs.readFile(storeFile, 'utf-8')
      parsedStore = await parseJsonOffThread(storeText)
      models = Object.keys(parsedStore?.models || {}).length
    } catch (err) {
      if (errorCode(err) !== 'ENOENT') {
        return { error: `读取关联存储失败: ${errorMessage(err)}` }
      }
      // 该库尚未生成过关联数据：仅备份应用设置
    }

    // FN-08：选择性/元数据模式没有标注可导出时明确失败，避免产出空备份
    if (mode !== 'full' && !storeText) {
      return { error: '当前模型库没有可备份的模型标注' }
    }

    // FN-08：选择性/元数据模式在内存中裁剪 store.json（不修改磁盘数据）
    /** @type {string[]|null} */
    let keepModels = null
    if (storeText && mode !== 'full') {
      const modelMap =
        parsedStore?.models && typeof parsedStore.models === 'object'
          ? parsedStore.models
          : {}
      if (mode === 'selected') {
        const wanted = new Set(
          (Array.isArray(options.ids) ? options.ids : [])
            .map((id) => toRelKey(id))
            .filter(Boolean),
        )
        keepModels = Object.keys(modelMap).filter((key) => wanted.has(key))
        if (keepModels.length === 0) {
          return { error: '当前筛选结果没有可备份的模型标注' }
        }
      } else {
        keepModels = Object.keys(modelMap)
      }
      /** @type {Record<string, any>} */
      const filtered = {}
      for (const key of keepModels) filtered[key] = modelMap[key]
      // metadata 模式同样不携带封面。
      // O6：裁剪结果的序列化移出主线程——万级库的 store.json 裁剪后仍可达
      // 数十 MB，主线程 stringify 会阻塞事件循环；worker 不可用时自动回退主线程
      storeText = (
        await serializeJsonOffThread({
          ...(parsedStore || {}),
          models: filtered,
        })
      ).text
      models = keepModels.length
    }

    if (storeText) {
      // 封面写入前先统计总字节，超限拒绝。
      // O5：统计并发化（复用下方读取的同一并发度）——数百封面下逐个串行
      // await stat 的统计阶段比 8 路并发的读取阶段还慢，成为备份瓶颈
      // 封面目录读取失败必须显式失败（#155）：静默置空会产出「成功」但封面数
      // 为 0 的残缺备份——store.json 仍引用全部封面，用户以为封面已备份。
      // ENOENT 属合法形态（库从未产生过封面），与 store.json 读取同一口径
      /** @type {string[]} */
      let coverNames = []
      if (mode !== 'metadata') {
        try {
          coverNames = await fs.readdir(coversDir)
        } catch (err) {
          if (errorCode(err) !== 'ENOENT') {
            return { error: `读取封面目录失败: ${errorMessage(err)}` }
          }
        }
      }
      if (mode === 'selected' && parsedStore?.models) {
        // 只保留选中模型引用的封面文件（文件名即 covers 内的 basename）
        const referenced = new Set()
        for (const key of keepModels || []) {
          const meta = parsedStore.models[key] || {}
          for (const rel of [...(meta.covers || []), meta.cover]) {
            if (typeof rel === 'string' && rel)
              referenced.add(path.basename(rel))
          }
        }
        coverNames = coverNames.filter((name) => referenced.has(name))
      }
      const stats = await mapLimit(coverNames, COVER_IO_CONCURRENCY, (name) =>
        fs.stat(path.join(coversDir, name)).catch(() => null),
      )
      let totalBytes = 0
      for (const [i, name] of coverNames.entries()) {
        const stat = stats[i]
        if (!stat?.isFile()) continue
        totalBytes += stat.size
        coverFiles.push({ name, path: path.join(coversDir, name) })
      }
      if (totalBytes > MAX_COVERS_BYTES) {
        return {
          error: `封面数据总量超过 ${Math.floor(MAX_COVERS_BYTES / 1024 / 1024)}MB，为避免内存占用过高已停止备份；请手动复制 .modelvault 文件夹`,
        }
      }
      covers = coverFiles.length
      manifest.library = { root, models, covers }
    }
  }
  return {
    parts: {
      settingsText,
      storeText,
      manifestText: JSON.stringify(manifest, null, 2),
      covers: coverFiles,
    },
    models,
    covers,
    mode,
    partial,
  }
}

/**
 * 导出备份：弹保存对话框，将设置与当前库关联存储打包为 zip。
 * @param {import('electron').BrowserWindow} win 父窗口
 * @param {{mode?: 'full'|'selected'|'metadata', ids?: string[]}} [options]
 *   full（默认）：完整库备份；selected：仅当前筛选的模型标注与封面；
 *   metadata：全库标注但不含封面（体积小，用于快速迁移/审阅）
 * @returns {Promise<any>} 成功 {path,sizeBytes,library,models,covers,mode,partial}；
 *   取消 {canceled:true}；失败 {error}（handler 逐字段消费）
 */
export async function exportBackup(win, options = {}) {
  // 维护锁协议（#72）：组装（flush + 读 store.json）与恢复整目录交换、扫描
  // relink、自动备份互斥——否则交换窗口内 store.json 短暂 ENOENT 会命中
  // 「尚未生成关联数据」分支，静默产出缺 manifest.library 的备份且返回成功；
  // 拿不到锁按协议快速失败（EBUSY 转换口径与恢复链路一致）
  let built
  try {
    built = await runMaintenance('backup', getCurrentRoot(), () =>
      buildBackupParts(options),
    )
  } catch (err) {
    if (errorCode(err) === 'EBUSY') return { error: errorMessage(err) }
    throw err
  }
  if (built.error) return { error: built.error }
  const { parts, models, covers, mode, partial } = built

  const date = new Date().toISOString().slice(0, 10)
  const result = await dialog.showSaveDialog(win, {
    title: '导出备份',
    defaultPath: `modelvault-backup-${date}.zip`,
    filters: [{ name: '备份文件', extensions: ['zip'] }],
  })
  if (result.canceled || !result.filePath) return { canceled: true }
  const target = result.filePath
  // A4 原子落点（与 auto-backup 同一断电安全标准）：先写 <final>.tmp 并
  // fsync 刷盘数据块，再经 renameReplacing 带退避更名——导出中途崩溃/断电
  // 不在用户选定位置留半截 zip；对话框选择覆盖已有文件时，失败路径也
  // 完整保留用户既有文件（此前直写 + 失败 rm 会连旧文件一起毁掉）。
  // A1（#72）：手动导出没有 auto-backup 的 running 互斥，并发导出同一目标
  // 共享 <target>.tmp 会互相截断与清理踩踏——临时名带进程内序号彼此独立
  const tmp = `${target}.${process.pid}.${++exportTmpSeq}.tmp`
  // P3-1：写包期间广播条目级进度——首帧/末帧 force 必达，中间 200ms 节流；
  // 无论成败收尾都广播 finished，渲染层浮条据此隐藏
  broadcastBackupProgress(
    {
      stage: 'export',
      done: 0,
      total: 2 + (parts.storeText ? 1 : 0) + parts.covers.length,
    },
    true,
  )
  try {
    // OPT-10：封面逐个读入压缩流，不再把所有封面缓冲进内存。
    // 压缩期间主进程仅保留当前读块，内存峰值与封面总量解耦。
    await writeBackupZipToFile(tmp, parts, {
      onProgress: (progress) => broadcastBackupProgress(progress),
    })
    /** @type {import('node:fs/promises').FileHandle|null} */
    let fh = null
    try {
      fh = await fs.open(tmp, 'r+')
      await fh.sync()
    } finally {
      if (fh) await fh.close().catch(() => {})
    }
    await renameReplacing(tmp, target)
    const outStat = await fs.stat(target)
    logger.info(`备份已导出: ${target}（${models} 模型 / ${covers} 封面）`)
    broadcastBackupProgress(
      { stage: 'export', done: 1, total: 1, finished: true },
      true,
    )
    return {
      path: target,
      sizeBytes: outStat.size,
      library: Boolean(parts.storeText),
      models,
      covers,
      mode,
      partial,
    }
  } catch (err) {
    // 失败时只清理本次半成品 tmp；目标位置（可能是用户既有文件）不动
    await fs.rm(tmp, { force: true }).catch(() => {})
    logger.warn(`备份导出失败: ${errorMessage(err)}`)
    broadcastBackupProgress(
      { stage: 'export', done: 0, total: 0, finished: true },
      true,
    )
    return { error: `备份写入失败: ${errorMessage(err)}` }
  }
}
