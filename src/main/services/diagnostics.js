import fs from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import { app, dialog } from 'electron'
import { zip, strToU8 } from 'fflate'
import logger, { getLogDir } from '../logger'
import { runWithConcurrency } from '../utils'
import { renameReplacing } from './atomic-write'
import { getMaintenanceState } from './maintenance-lock'
import {
  getCoversDir,
  getCurrentRoot,
  getDataDir,
  getDataFilePath,
  getIndexFilePath,
} from './store-paths'
import { getMetaMapByAbsPath } from './store-meta'
import { getSettings } from './store-settings'
import { normalizeLibraryRoots } from './library-overview'
import { errorMessage } from '../../shared/error-text'

/**
 * 诊断包导出（FN-05，O15 隐私脱敏）：
 *
 * 支持反馈场景需要同时具备「版本环境 + 设置 + 库状态 + 缓存体积 + 日志」，
 * 此前用户只能手动打开日志目录与复制版本号，信息经常不完整。本模块以
 * 只读方式聚合这些信息，打包为单个 zip（不修改任何用户数据）：
 * - 不改动关联存储、不触发扫描、不获取维护锁——诊断可在任意时刻发起；
 * - 日志只取最近若干天、每个文件截取尾部，控制诊断包体积；
 * - 目录体积统计设有文件数与深度上限，避免异常缓存目录拖慢导出；
 * - zip 先写临时文件再原子改名，失败不留半成品；
 * - O15：导出前经原生对话框三选（脱敏 / 完整 / 取消）——脱敏导出将
 *   模型库绝对路径、用户目录与用户名替换为占位符（报告与日志正文一并
 *   处理），排障所需的版本/计数/结构信息完整保留；完整导出保持原文。
 */

/** 诊断包格式与版本（后续字段变更时递增，便于支持侧识别） */
const DIAGNOSTICS_FORMAT = 'modelvault-diagnostics'
const DIAGNOSTICS_VERSION = 2

/** 日志最多包含最近几天的文件 */
const MAX_LOG_FILES = 3
/** 单个日志文件读取上限（尾部截取，保留最新内容） */
const MAX_LOG_TAIL_BYTES = 1024 * 1024
/** 缓存目录体积统计的文件数上限（防止异常目录拖慢导出） */
const MAX_CACHE_FILES = 20000
/** 缓存目录遍历深度上限 */
const MAX_CACHE_DEPTH = 6
/** 文件 stat 并发上限 */
const CACHE_STAT_CONCURRENCY = 16

/**
 * 截取文件尾部（日志追加写入，最新内容在末尾）
 * @param {string} file 文件路径
 * @param {number} maxBytes 尾部截取上限（字节）
 */
async function readTail(file, maxBytes) {
  const fh = await fs.open(file, 'r')
  try {
    const stat = await fh.stat()
    const size = stat.size
    const length = Math.min(size, maxBytes)
    const buffer = Buffer.alloc(length)
    await fh.read(buffer, 0, length, size - length)
    return {
      text: buffer.toString('utf-8'),
      bytes: size,
      truncated: size > maxBytes,
    }
  } finally {
    await fh.close()
  }
}

/** 读取最近若干天日志文件（按文件名日期倒序） */
async function collectLogs() {
  let names
  try {
    names = (await fs.readdir(getLogDir())).filter((name) =>
      /^modelvault-\d{4}-\d{2}-\d{2}\.log$/.test(name),
    )
  } catch {
    return []
  }
  names.sort().reverse()
  const picked = names.slice(0, MAX_LOG_FILES)
  const logs = []
  for (const name of picked) {
    try {
      const tail = await readTail(
        path.join(getLogDir(), name),
        MAX_LOG_TAIL_BYTES,
      )
      logs.push({ name, ...tail })
    } catch {
      /* 单个日志不可读不影响其余诊断信息 */
    }
  }
  return logs
}

/**
 * 递归列出目录内文件（深度/数量有界；ENOENT 返回空）
 * @param {string} dir 目录路径
 * @param {number} maxFiles 文件数上限
 * @param {number} maxDepth 遍历深度上限
 */
async function listFiles(dir, maxFiles, maxDepth) {
  const files = []
  const queue = [{ dir, depth: 0 }]
  while (queue.length > 0 && files.length < maxFiles) {
    const current = queue.shift()
    if (!current) break
    let entries
    try {
      entries = await fs.readdir(current.dir, { withFileTypes: true })
    } catch {
      continue
    }
    for (const entry of entries) {
      if (files.length >= maxFiles) break
      const fullPath = path.join(current.dir, entry.name)
      if (entry.isDirectory()) {
        if (current.depth < maxDepth)
          queue.push({ dir: fullPath, depth: current.depth + 1 })
      } else if (entry.isFile()) {
        files.push(fullPath)
      }
    }
  }
  return { files, truncated: files.length >= maxFiles }
}

/**
 * 目录体积统计（文件数/字节数；目录不存在时 exists=false）
 * @param {string} dir 目录路径
 */
async function measureDir(dir) {
  const exists = await fs
    .stat(dir)
    .then((s) => s.isDirectory())
    .catch(() => false)
  if (!exists) return { exists: false, files: 0, bytes: 0, truncated: false }
  const listed = await listFiles(dir, MAX_CACHE_FILES, MAX_CACHE_DEPTH)
  let bytes = 0
  await runWithConcurrency(
    listed.files,
    async (file) => {
      const stat = await fs.stat(file).catch(() => null)
      if (stat?.isFile()) bytes += stat.size
    },
    CACHE_STAT_CONCURRENCY,
  )
  return {
    exists: true,
    files: listed.files.length,
    bytes,
    truncated: listed.truncated,
  }
}

/**
 * 单个文件信息（不存在或无权限时 exists=false）
 * @param {string} file 文件路径
 */
async function fileInfo(file) {
  try {
    const stat = await fs.stat(file)
    return { exists: true, sizeBytes: stat.size, updatedAt: stat.mtimeMs }
  } catch {
    return { exists: false }
  }
}

/**
 * 元数据概要（纯函数，便于单测）：只统计数量，不携带任何模型路径。
 * @param {Record<string, any>} metaMap 绝对路径 → 元数据
 * @returns {{models: number, withCovers: number, withTags: number,
 *   withParams: number, withNote: number, withHash: number}}
 */
function summarizeMetadata(metaMap) {
  const summary = {
    models: 0,
    withCovers: 0,
    withTags: 0,
    withParams: 0,
    withNote: 0,
    withHash: 0,
  }
  for (const meta of Object.values(metaMap || {})) {
    if (!meta || typeof meta !== 'object') continue
    summary.models += 1
    if (Array.isArray(meta.covers) && meta.covers.length > 0)
      summary.withCovers += 1
    if (Array.isArray(meta.tags) && meta.tags.length > 0) summary.withTags += 1
    if (meta.params && typeof meta.params === 'object') summary.withParams += 1
    if (typeof meta.note === 'string' && meta.note.trim()) summary.withNote += 1
    if (typeof meta.hash === 'string' && meta.hash) summary.withHash += 1
  }
  return summary
}

/**
 * 库的基础信息（只读 stat，不读取索引内容）
 * @param {string} root 库根目录
 */
async function collectLibraryInfo(root) {
  const index = await fileInfo(getIndexFilePath(root))
  const store = await fileInfo(getDataFilePath(root))
  return {
    root,
    exists: await fs
      .stat(root)
      .then((s) => s.isDirectory())
      .catch(() => false),
    index,
    store,
  }
}

/**
 * 构建诊断报告对象（不含日志正文）。
 * @returns {Promise<object>}
 */
async function collectDiagnosticsReport() {
  const settings = getSettings()
  const activeRoot = getCurrentRoot()
  const roots = normalizeLibraryRoots([
    ...(Array.isArray(settings.modelsFolders) ? settings.modelsFolders : []),
    ...(activeRoot ? [activeRoot] : []),
  ])
  const libraries = await Promise.all(
    roots.map((root) => collectLibraryInfo(root)),
  )
  const metaMap = getMetaMapByAbsPath()

  // 缓存目录仅统计当前激活库（诊断目标通常就是当前库）
  const caches = {}
  if (activeRoot) {
    const dataDir = getDataDir(activeRoot)
    caches.covers = await measureDir(getCoversDir())
    caches.thumbs = await measureDir(path.join(dataDir, 'thumbs'))
    caches.civcache = await measureDir(path.join(dataDir, 'civcache'))
    caches.journal = await measureDir(path.join(dataDir, 'journal'))
    caches.storeFile = await fileInfo(getDataFilePath(activeRoot))
    caches.indexFile = await fileInfo(getIndexFilePath(activeRoot))
  }

  return {
    format: DIAGNOSTICS_FORMAT,
    version: DIAGNOSTICS_VERSION,
    createdAt: new Date().toISOString(),
    app: {
      name: app.getName(),
      version: app.getVersion(),
      electron: process.versions.electron || '',
      chrome: process.versions.chrome || '',
      node: process.versions.node || '',
      platform: process.platform,
      arch: process.arch,
      osRelease: os.release(),
      locale: app.getLocale?.() || 'unknown',
    },
    activeLibrary: activeRoot || '',
    libraries,
    settings,
    metadata: summarizeMetadata(metaMap),
    caches,
    maintenance: getMaintenanceState(),
    privacy: {
      note:
        '诊断包含版本环境、设置摘要、模型数量/体积与最近日志。' +
        '导出时可选「脱敏导出」：模型库路径、用户目录与用户名会被替换为占位符。' +
        '不包含模型文件内容与封面图片。',
    },
  }
}

/* ---------------- O15 脱敏（纯函数，便于单测） ---------------- */

/** 库路径的脱敏占位符 */
const REDACT_LIBRARY = '<library>'
/** 用户主目录的脱敏占位符 */
const REDACT_HOME = '<home>'
/** 用户名的脱敏占位符（正则兜底 C:\Users\<name> 形态） */
const REDACT_USER = '<user>'

/**
 * 正则元字符转义（路径含 \ 等特殊字符）
 * @param {string} text 原文
 */
function escapeRegExp(text) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
}

/**
 * 从诊断报告中收集需要脱敏的路径基准（模型库根/激活库/设置中的库清单）
 * @param {Record<string, any>} report collectDiagnosticsReport 的结果
 * @returns {string[]} 非空绝对路径列表
 */
export function collectSensitivePaths(report) {
  const paths = []
  if (typeof report?.activeLibrary === 'string' && report.activeLibrary) {
    paths.push(report.activeLibrary)
  }
  if (Array.isArray(report?.libraries)) {
    for (const lib of report.libraries) {
      if (lib && typeof lib.root === 'string' && lib.root) paths.push(lib.root)
    }
  }
  const settings = report?.settings
  if (settings) {
    if (typeof settings.modelsFolder === 'string' && settings.modelsFolder) {
      paths.push(settings.modelsFolder)
    }
    if (Array.isArray(settings.modelsFolders)) {
      for (const folder of settings.modelsFolders) {
        if (typeof folder === 'string' && folder) paths.push(folder)
      }
    }
  }
  return [...new Set(paths)]
}

/**
 * 构建脱敏替换表（O15）：
 * 依次为：各模型库根目录（最长最具体优先）→ 用户主目录 → 用户名兜底
 * （/Users/<name> 形态，覆盖日志中残存的其它用户路径）。
 * @param {Record<string, any>} report 诊断报告
 * @param {string} homeDir 用户主目录
 * @returns {Array<{re: RegExp, to: string}>}
 */
export function buildPathReplacements(report, homeDir) {
  const rules = []
  for (const p of collectSensitivePaths(report)) {
    rules.push({ re: new RegExp(escapeRegExp(p), 'gi'), to: REDACT_LIBRARY })
  }
  if (homeDir) {
    rules.push({ re: new RegExp(escapeRegExp(homeDir), 'gi'), to: REDACT_HOME })
  }
  // 用户名兜底：日志中可能残存主目录之外的同名用户路径（大小写不敏感）
  rules.push({
    re: /[/\\]Users[/\\][^\\/"':|<>?*\s]+/gi,
    to: REDACT_USER,
  })
  return rules
}

/**
 * 对任意文本应用脱敏替换（O15，日志正文用）
 * @param {string} text 原文
 * @param {Array<{re: RegExp, to: string}>} rules buildPathReplacements 结果
 * @returns {string} 脱敏后的文本
 */
export function redactText(text, rules) {
  let out = String(text ?? '')
  for (const rule of rules) out = out.replace(rule.re, rule.to)
  return out
}

/**
 * 对诊断报告应用脱敏（O15）：路径字段替换为占位符；库名（basename）、
 * 各类计数、版本环境与缓存体积等排障所需结构完整保留。
 * @param {Record<string, any>} report 诊断报告
 * @param {Array<{re: RegExp, to: string}>} [rules] 日志正文的替换表（复用）
 * @returns {Record<string, any>} 深拷贝后的脱敏报告
 */
export function redactDiagnosticsReport(report, rules = []) {
  const clone = JSON.parse(JSON.stringify(report))
  if (clone.activeLibrary) clone.activeLibrary = REDACT_LIBRARY
  if (Array.isArray(clone.libraries)) {
    for (const lib of clone.libraries) {
      if (lib && typeof lib.root === 'string' && lib.root) {
        lib.root = REDACT_LIBRARY
      }
    }
  }
  if (clone.settings && typeof clone.settings === 'object') {
    if (clone.settings.modelsFolder) {
      clone.settings.modelsFolder = REDACT_LIBRARY
    }
    if (Array.isArray(clone.settings.modelsFolders)) {
      clone.settings.modelsFolders = clone.settings.modelsFolders.map(
        () => REDACT_LIBRARY,
      )
    }
  }
  if (
    clone.maintenance &&
    typeof clone.maintenance.root === 'string' &&
    clone.maintenance.root
  ) {
    clone.maintenance.root = REDACT_LIBRARY
  }
  // 纵深兜底：报告中的长文本字段（诊断注释等）走同一替换表
  if (rules.length > 0 && typeof clone.privacy?.note === 'string') {
    clone.privacy.note = redactText(clone.privacy.note, rules)
  }
  return clone
}

/**
 * 以 Promise 包装 fflate 异步 zip（避免同步压缩阻塞主进程）
 * @param {import('fflate').AsyncZippable} files 条目名 → 内容
 * @returns {Promise<Uint8Array>}
 */
function zipFiles(files) {
  return new Promise((resolve, reject) => {
    zip(files, { level: 6 }, (err, data) => (err ? reject(err) : resolve(data)))
  })
}

/** 诊断包内报告文件名 */
const DIAGNOSTICS_JSON_ENTRY = 'diagnostics.json'

/**
 * 导出诊断包：弹出保存对话框，聚合报告与最近日志打包为 zip。
 * O15：导出前经原生对话框选择「脱敏导出 / 完整导出 / 取消」——脱敏将
 * 模型库路径、用户目录与用户名替换为占位符（报告与日志正文一并处理）。
 * @param {import('electron').BrowserWindow | null} win 父窗口
 * @returns {Promise<{ok: true, path: string, sizeBytes: number, logs: number,
 *   redacted?: boolean}
 *   | {canceled: true} | {error: string}>}
 */
export async function exportDiagnostics(win) {
  let report
  let logs
  try {
    report = await collectDiagnosticsReport()
    logs = await collectLogs()
  } catch (err) {
    logger.warn(`诊断信息收集失败: ${errorMessage(err)}`)
    return { error: `诊断信息收集失败: ${errorMessage(err)}` }
  }

  // O15 隐私选择（win 为 null 时按无父窗口弹出，与保存对话框同口径）：
  // 默认聚焦「脱敏导出」，取消不触发保存对话框
  const choice = await dialog.showMessageBox(
    /** @type {import('electron').BrowserWindow} */ (win),
    {
      type: 'question',
      title: '导出诊断包',
      message: '选择诊断包的隐私级别',
      detail:
        '诊断包包含版本环境、设置摘要、库状态与最近日志。\n' +
        '「脱敏导出」会隐藏模型库路径、用户目录与用户名（报告与日志一并处理），排障通常只需脱敏版本。',
      buttons: ['脱敏导出', '完整导出', '取消'],
      defaultId: 0,
      cancelId: 2,
      noLink: true,
    },
  )
  if (choice.response === 2) return { canceled: true }
  const redacted = choice.response === 0
  const rules = redacted ? buildPathReplacements(report, os.homedir()) : []
  const finalReport = redacted ? redactDiagnosticsReport(report, rules) : report
  const finalLogs = redacted
    ? logs.map((log) => ({ ...log, text: redactText(log.text, rules) }))
    : logs

  const date = new Date().toISOString().slice(0, 10)
  // win 可为 null（fromWebContents 无对应窗口）：Electron 运行期将 null 视为
  // 无父窗口弹出对话框，类型声明仅接受 BaseWindow，此处按运行期契约断言
  const result = await dialog.showSaveDialog(
    /** @type {import('electron').BrowserWindow} */ (win),
    {
      title: '导出诊断包',
      defaultPath: `modelvault-diagnostics-${date}.zip`,
      filters: [{ name: '诊断包', extensions: ['zip'] }],
    },
  )
  if (result.canceled || !result.filePath) return { canceled: true }

  /** @type {Record<string, Uint8Array>} */
  const files = {
    [DIAGNOSTICS_JSON_ENTRY]: strToU8(JSON.stringify(finalReport, null, 2)),
  }
  for (const log of finalLogs) {
    files[`logs/${log.name}`] = strToU8(log.text)
  }

  const target = result.filePath
  const tmp = `${target}.tmp-${process.pid}-${Date.now()}`
  try {
    const bytes = await zipFiles(files)
    await fs.writeFile(tmp, Buffer.from(bytes))
    // 原子替换（#169，与 backup-export/auto-backup 的 zip 落点同一标准）：
    // renameReplacing 直接覆盖目标并对 Windows 占用竞争退避重试——不再先
    // rm 目标，rename 持续失败（EPERM 目标被占用）时既有诊断包原样保留，
    // 仅清理本次 tmp，绝不出现「旧包已删、新包未落位」
    await renameReplacing(tmp, target)
    const stat = await fs.stat(target)
    logger.info(
      `诊断包已导出（${redacted ? '脱敏' : '完整'}）: ${target}（${logs.length} 个日志 / ${stat.size} 字节）`,
    )
    return {
      ok: true,
      path: target,
      sizeBytes: stat.size,
      logs: logs.length,
      ...(redacted ? { redacted: true } : {}),
    }
  } catch (err) {
    await fs.rm(tmp, { force: true }).catch(() => {})
    logger.warn(`诊断包导出失败: ${errorMessage(err)}`)
    return { error: `诊断包导出失败: ${errorMessage(err)}` }
  }
}
