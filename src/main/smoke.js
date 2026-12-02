import { app, BrowserWindow, nativeImage, protocol } from 'electron'
import fs from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import logger from './logger'
import { unrefTimeout } from './utils'
import { renderThumbJpeg } from './services/thumb-renderer'
import {
  DATA_DIR,
  DATA_FILE,
  flushStoreSave,
  getCurrentRoot,
  getModelMeta,
  getStorePersistenceStatus,
  loadData,
  repairMetaStore,
  saveStoreNow,
  setDataRoot,
  setModelMeta,
} from './services/store'
import { checkLibraryHealth } from './services/library-health'
import { buildBackupParts } from './services/backup-export'
import { readBackupManifest, writeBackupZipToFile } from './services/backup-zip'
import { BACKUP_FORMAT } from './services/backup-format'
import { errorMessage } from '../shared/error-text'

/**
 * 启动冒烟检查（V-05，仅 MODELVAULT_SMOKE=1 时由 index.js 调用）：
 * 验证「产物能启动」这条最容易在打包后才暴露的链路——
 * 主窗口创建、生产页面加载、preload 桥接、IPC 往返、自定义图片协议注册；
 * 以及服务级 E2E（O3）：元数据落盘往返、增量日志损坏恢复、库体检、备份导出。
 *
 * 结果写入 MODELVAULT_SMOKE_RESULT 指向的 JSON 文件（scripts/smoke.mjs 读取），
 * 成功后 app.exit(0)，任一检查失败 app.exit(1)。该模块不参与正常启动流程。
 */

/** 单项检查超时（页面加载/executeJavaScript 共用） */
const CHECK_TIMEOUT_MS = 20000
/** 缩略图真实渲染检查超时（沙箱化隐藏窗口 + preload 链路） */
const THUMB_CHECK_TIMEOUT_MS = 15000
/** 整体兜底超时：任何卡死都必须让 CI 拿到明确失败而非挂起 */
const TOTAL_TIMEOUT_MS = 40000

/**
 * 等待一个 Promise，超时 reject
 * @param {Promise<any>} promise 目标 Promise
 * @param {number} ms 超时毫秒
 * @param {string} label 超时错误文案前缀
 * @returns {Promise<any>}
 */
function withTimeout(promise, ms, label) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`${label}超时`)), ms)
    Promise.resolve(promise).then(
      (value) => {
        clearTimeout(timer)
        resolve(value)
      },
      (err) => {
        clearTimeout(timer)
        reject(err)
      },
    )
  })
}

/**
 * 等待渲染页面加载完成（已加载时立即返回）。
 * @param {import('electron').BrowserWindow} win 主窗口
 * @returns {Promise<void>}
 */
function waitForRendererLoad(win) {
  const wc = win.webContents
  if (!wc.isLoadingMainFrame() && wc.getURL()) return Promise.resolve()
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      cleanup()
      reject(new Error('渲染页面加载超时'))
    }, CHECK_TIMEOUT_MS)
    const onLoad = () => {
      cleanup()
      resolve()
    }
    /**
     * did-fail-load 事件回调
     * @param {import('electron').Event} _event 事件对象
     * @param {number} code 错误码
     * @param {string} desc 错误描述
     */
    const onFail = (_event, code, desc) => {
      cleanup()
      reject(new Error(`渲染页面加载失败 [${code}] ${desc}`))
    }
    const cleanup = () => {
      clearTimeout(timer)
      wc.removeListener('did-finish-load', onLoad)
      wc.removeListener('did-fail-load', onFail)
    }
    wc.once('did-finish-load', onLoad)
    wc.once('did-fail-load', onFail)
  })
}

/**
 * 路径是否存在（服务级检查用，失败即视为不存在）
 * @param {string} target 目标路径
 * @returns {Promise<boolean>}
 */
async function pathExists(target) {
  try {
    await fs.access(target)
    return true
  } catch {
    return false
  }
}

/**
 * 服务级 E2E 检查（O3）：启动冒烟此前只验证「产物能启动 + IPC 能往返」，
 * 而元数据落盘、增量日志崩溃恢复、库体检、备份导出这类数据破坏性最高的
 * 路径没有端到端覆盖（单测无法覆盖真实磁盘/原子写/隔离删除）。本组检查
 * 在系统临时目录上真实走一遍上述链路：全部离线、确定性、不依赖网络与
 * 用户模型库，可直接作为 CI 门禁。
 *
 * 前置：当前未激活模型库（冒烟使用独立 userData，正常必为空）。若开发时
 * 带着模型库跑冒烟则整体跳过——切换数据根会改写内存中的元数据状态。
 * @param {Array<{name: string, ok: boolean, detail?: string}>} checks 结果收集数组
 */
async function runServiceChecks(checks) {
  if (getCurrentRoot()) {
    checks.push({
      name: 'service-checks',
      ok: true,
      detail: '已激活模型库，跳过服务级检查（避免干扰当前库状态）',
    })
    return
  }
  const tempRoot = await fs.mkdtemp(
    path.join(os.tmpdir(), 'modelvault-smoke-lib-'),
  )
  /** metaRoot 复用给备份导出检查（同一份标注数据） */
  const metaRoot = path.join(tempRoot, 'lib-meta')
  const metaModel = path.join(metaRoot, 'smoke.safetensors')

  /**
   * 单项检查执行器：异常不中断其他检查，转化为失败项并保留文案
   * @param {string} name 检查名
   * @param {() => Promise<string>} task 返回详情文案的任务
   */
  const runCheck = async (name, task) => {
    try {
      const detail = await task()
      checks.push({ name, ok: true, detail })
    } catch (err) {
      checks.push({ name, ok: false, detail: errorMessage(err) || String(err) })
    }
  }

  try {
    // 1) 元数据落盘往返：真实磁盘写入 → 重新加载 → 标注仍在
    await runCheck('service-meta-roundtrip', async () => {
      await fs.mkdir(metaRoot, { recursive: true })
      await fs.writeFile(metaModel, Buffer.alloc(1024))
      setDataRoot(metaRoot)
      await loadData()
      setModelMeta(metaModel, { alias: '冒烟标注' })
      await saveStoreNow()
      await flushStoreSave()
      const storeFile = path.join(metaRoot, DATA_DIR, DATA_FILE)
      const onDisk = JSON.parse(await fs.readFile(storeFile, 'utf-8'))
      await loadData()
      const fromMemory = getModelMeta(metaModel)
      const saved = onDisk?.models?.['smoke.safetensors']
      if (!saved || saved.alias !== '冒烟标注') {
        throw new Error('磁盘快照未写入标注')
      }
      if (!fromMemory || fromMemory.alias !== '冒烟标注') {
        throw new Error('重新加载后标注丢失')
      }
      return `store.json=${(await fs.stat(storeFile)).size}B`
    })

    // 2) 增量日志恢复：健康批次照常回放、损坏批次隔离、一键修复重建快照
    await runCheck('service-journal-recovery', async () => {
      const dataDir = path.join(tempRoot, 'lib-journal', DATA_DIR)
      const journalDir = path.join(dataDir, 'journal')
      await fs.mkdir(journalDir, { recursive: true })
      await fs.writeFile(
        path.join(dataDir, DATA_FILE),
        JSON.stringify({
          version: 1,
          journalSeq: 0,
          models: { 'snapshot.safetensors': { alias: '快照' } },
        }),
        'utf-8',
      )
      const goodName = 'delta-000000000001.json'
      const badName = 'delta-000000000002.json'
      await fs.writeFile(
        path.join(journalDir, goodName),
        JSON.stringify({
          seq: 1,
          entries: [
            { op: 'set', key: 'good.safetensors', meta: { alias: '增量' } },
          ],
        }),
        'utf-8',
      )
      await fs.writeFile(path.join(journalDir, badName), '{broken', 'utf-8')
      setDataRoot(path.join(tempRoot, 'lib-journal'))
      const data = await loadData()
      if (!data.models['snapshot.safetensors'])
        throw new Error('快照条目未加载')
      if (!data.models['good.safetensors'])
        throw new Error('健康增量批次未回放')
      const status = getStorePersistenceStatus()
      if (status.journalQuarantined !== 1) {
        throw new Error(`隔离记录异常: ${status.journalQuarantined}`)
      }
      if (await pathExists(path.join(journalDir, badName))) {
        throw new Error('损坏批次未被隔离')
      }
      const repaired = await repairMetaStore()
      if ('error' in repaired) throw new Error(repaired.error)
      if (repaired.repaired !== true) throw new Error('修复未完成')
      if (await pathExists(journalDir))
        throw new Error('修复后增量日志目录仍存在')
      if (getStorePersistenceStatus().journalQuarantined !== 0) {
        throw new Error('修复后隔离记录未清零')
      }
      return `隔离批次=${status.journalQuarantined} 已重建快照`
    })

    // 3) 库体检：0 字节模型 / 失效封面引用 / 孤儿封面 三类均可检出
    await runCheck('service-library-health', async () => {
      const root = path.join(tempRoot, 'lib-health')
      const dataDir = path.join(root, DATA_DIR)
      const coversDir = path.join(dataDir, 'covers')
      await fs.mkdir(coversDir, { recursive: true })
      await fs.writeFile(path.join(root, 'broken.safetensors'), Buffer.alloc(0))
      await fs.writeFile(
        path.join(coversDir, 'orphan.png'),
        Buffer.from([0x89, 0x50, 0x4e, 0x47]),
      )
      await fs.writeFile(
        path.join(dataDir, DATA_FILE),
        JSON.stringify({
          version: 1,
          journalSeq: 0,
          models: {
            'broken.safetensors': {
              alias: '损坏',
              cover: `${DATA_DIR}/covers/missing.png`,
            },
          },
        }),
        'utf-8',
      )
      setDataRoot(root)
      await loadData()
      const res = await checkLibraryHealth()
      if ('error' in res) throw new Error(res.error)
      const summary = /** @type {any} */ (res.report).summary
      if (summary.brokenModels < 1) throw new Error('未检出 0 字节模型')
      if (summary.brokenCovers < 1) throw new Error('未检出失效封面引用')
      if (summary.orphanCovers < 1) throw new Error('未检出孤儿封面')
      return `brokenModels=${summary.brokenModels} brokenCovers=${summary.brokenCovers} orphan=${summary.orphanCovers}`
    })

    // 4) 备份导出：真实产 zip 并回读清单（验证打包链路与格式标识）
    await runCheck('service-backup-export', async () => {
      setDataRoot(metaRoot)
      await loadData()
      const built = await buildBackupParts({ mode: 'metadata' })
      if (built.error) throw new Error(built.error)
      if (built.models < 1) throw new Error('备份未包含模型标注')
      const zipPath = path.join(tempRoot, 'backup.zip')
      await writeBackupZipToFile(zipPath, built.parts)
      const manifestBytes = await readBackupManifest(zipPath)
      if (!manifestBytes) throw new Error('备份缺少 manifest.json')
      const manifest = JSON.parse(new TextDecoder().decode(manifestBytes))
      if (manifest.app !== BACKUP_FORMAT) {
        throw new Error(`备份格式标识异常: ${manifest.app}`)
      }
      return `models=${built.models} mode=${manifest.mode || 'full'}`
    })
  } finally {
    // 还原根目录并清理临时库：冒烟不写用户数据、不残留磁盘垃圾
    setDataRoot(null)
    await fs.rm(tempRoot, { recursive: true, force: true }).catch(() => {})
  }
}

/**
 * 执行启动冒烟检查并退出进程。
 * @param {import('electron').BrowserWindow} win 主窗口
 */
export async function runStartupSmoke(win) {
  /** @type {Array<{name: string, ok: boolean, detail?: string}>} */
  const checks = []
  let finished = false

  /**
   * 结算冒烟结果并退出进程。
   * @param {Error|null} [error] 冒烟期间的异常（无异常为 null）
   * @returns {Promise<void>}
   */
  const finish = async (error = null) => {
    if (finished) return
    finished = true
    const ok = !error && checks.every((c) => c.ok)
    const payload = {
      ok,
      appVersion: app.getVersion(),
      electron: process.versions.electron,
      usedPackagedRenderer: app.isPackaged,
      checks,
      error: error ? String(error.stack || error.message || error) : '',
    }
    const resultPath = process.env.MODELVAULT_SMOKE_RESULT
    if (resultPath) {
      try {
        await fs.writeFile(
          resultPath,
          JSON.stringify(payload, null, 2),
          'utf-8',
        )
      } catch (writeErr) {
        logger.error(`冒烟结果写入失败: ${errorMessage(writeErr)}`)
      }
    }
    if (ok) {
      logger.info(`启动冒烟通过: ${checks.map((c) => c.name).join(', ')}`)
      process.stdout.write('MODELVAULT_SMOKE_OK\n')
    } else {
      logger.error(
        `启动冒烟失败: ${
          error?.message ||
          checks
            .filter((c) => !c.ok)
            .map((c) => c.name)
            .join(', ')
        }`,
      )
      process.stdout.write('MODELVAULT_SMOKE_FAIL\n')
    }
    // 冒烟使用独立 userData，直接退出即可（无需等待业务落盘）
    app.exit(ok ? 0 : 1)
  }

  const failsafe = unrefTimeout(() => {
    void finish(new Error('启动冒烟总超时'))
  }, TOTAL_TIMEOUT_MS)

  try {
    await waitForRendererLoad(win)

    checks.push({
      name: 'main-window',
      ok: !win.isDestroyed() && win.getTitle().length > 0,
      detail: `title=${win.isDestroyed() ? '<destroyed>' : win.getTitle()}`,
    })

    const url = win.isDestroyed() ? '' : win.webContents.getURL()
    checks.push({
      name: 'renderer-loaded',
      ok: /[/\\]renderer[/\\]index\.html(?:[?#].*)?$/.test(url),
      detail: url,
    })

    const protocolOk =
      protocol.isProtocolHandled('mvimg') &&
      protocol.isProtocolHandled('civimg')
    checks.push({ name: 'image-protocol', ok: protocolOk })

    // 完整走一遍 contextBridge → preload 白名单 → IPC schema → handler
    const info = await withTimeout(
      win.webContents.executeJavaScript(
        `(async () => {
          if (!window.api || typeof window.api.app?.getInfo !== 'function') return null
          return window.api.app.getInfo()
        })()`,
        true,
      ),
      CHECK_TIMEOUT_MS,
      'IPC 往返检查',
    )
    checks.push({
      name: 'preload-ipc',
      ok: Boolean(info && typeof info.version === 'string' && info.electron),
      detail: info
        ? `version=${info.version} electron=${info.electron}`
        : 'window.api 不可用',
    })

    // OPT-01：真实渲染一次缩略图，验证沙箱化隐藏窗口 + 专用 preload 的
    // 加载路径与画布链路在开发/打包目录下均可用（纯内存图，不依赖模型库）
    const sourceSize = 800
    const bitmap = Buffer.alloc(sourceSize * sourceSize * 4, 0xff)
    const png = nativeImage
      .createFromBitmap(bitmap, { width: sourceSize, height: sourceSize })
      .toPNG()
    const thumb = await withTimeout(
      renderThumbJpeg(png, {
        thumbWidth: 640,
        minSourceWidth: 720,
        quality: 0.8,
      }),
      THUMB_CHECK_TIMEOUT_MS,
      '缩略图渲染检查',
    )
    checks.push({
      name: 'thumb-renderer',
      ok: Boolean(thumb && thumb.jpeg && thumb.jpeg.length > 0),
      detail: thumb?.jpeg ? `jpeg=${thumb.jpeg.length}B` : '未生成 JPEG',
    })

    const windows = BrowserWindow.getAllWindows().filter(
      (w) => !w.isDestroyed(),
    )
    checks.push({
      name: 'window-count',
      ok: windows.length >= 1,
      detail: `windows=${windows.length}`,
    })

    // O3：服务级 E2E（元数据往返/日志恢复/库体检/备份导出）——在临时目录上
    // 跑真实磁盘链路，补齐「产物能启动」之外的数据安全验证
    await runServiceChecks(checks)

    clearTimeout(failsafe)
    await finish()
  } catch (err) {
    clearTimeout(failsafe)
    await finish(/** @type {Error|null} */ (err))
  }
}
