import path from 'node:path'
import fsp from 'node:fs/promises'
import { spawn } from 'node:child_process'
import { app } from 'electron'
import logger from '../logger'
import { unrefTimeout } from '../utils'
import {
  getDownloadedChecksum,
  getDownloadedFile,
  getUpdateDir,
  hashFile,
} from './update-download'
import { verifyUpdateSignature } from './update-verify'
import { errorMessage } from '../../shared/error-text'

/**
 * 更新包安装（自 update-download.js 拆出）：
 * 启动前复核下载来源与文件现状，再验签并延迟拉起新 EXE、退出当前实例。
 * 新实例携带 --wait-for-pid 等待旧实例释放单实例锁（见 main/index.js）。
 */

/** 拉起新实例后退出当前实例的延迟（ms），给 spawn 完成进程创建留出时间 */
const QUIT_DELAY_MS = 500

/**
 * spawn 结果确认的宽限上限（ms，O2）：spawn 的 'spawn' 事件（进程已创建）
 * 与 'error' 事件（创建失败）都是异步到达——两者都未在宽限窗口内到达时
 * 按 pid 是否已分配兜底判定，保证安装流程必然收敛。
 */
const LAUNCH_CONFIRM_TIMEOUT_MS = 5000

/**
 * 拉起更新进程并等待结果确认（O2 启动握手）：
 * spawn 的 error 事件异步到达——旧实现注册监听后立即安排 app.quit()，
 * 「新 EXE 启动失败（文件被杀软隔离/路径失效）+ 旧应用已退出」会同时
 * 发生，用户失去正在运行的实例。现在只有确认进程已创建才安排退出。
 * @param {string} resolved 已校验的更新包绝对路径
 * @returns {Promise<{ok: true} | {ok: false, error: string}>}
 */
function spawnUpdateConfirmed(resolved) {
  return new Promise((resolve) => {
    /** @type {import('node:child_process').ChildProcess|null} */
    let child = null
    try {
      child = spawn(resolved, [`--wait-for-pid=${process.pid}`], {
        windowsHide: true,
        detached: true,
        stdio: 'ignore',
      })
    } catch (err) {
      resolve({ ok: false, error: errorMessage(err) })
      return
    }
    let settled = false
    /** @type {ReturnType<typeof setTimeout>|null} */
    let graceTimer = null
    const done = (
      /** @type {boolean} */ ok,
      /** @type {string} */ error = '',
    ) => {
      if (settled) return
      settled = true
      if (graceTimer) clearTimeout(graceTimer)
      resolve(ok ? { ok: true } : { ok: false, error })
    }
    // 监听先于 unref：异步 error 事件必须被消费（不得演变为未捕获异常）
    child.once('error', (err) => done(false, errorMessage(err)))
    // 'spawn' 事件 = 进程已成功创建（Node ≥15.5）：确认后才允许退出旧实例
    child.once('spawn', () => done(true))
    child.unref()
    // 宽限兜底：极少数平台未触发 'spawn' 事件时按 pid 存在判定
    graceTimer = unrefTimeout(() => {
      done(Boolean(child && child.pid))
    }, LAUNCH_CONFIRM_TIMEOUT_MS)
  })
}

/**
 * 运行更新程序：拉起新 EXE 并退出当前实例。
 * 新实例携带 `--wait-for-pid=<当前 pid>`，启动时先等待旧实例退出并释放
 * 单实例锁，再正常启动（见 main/index.js 与 utils.waitForProcessExit）。
 *
 * 安全（V-06）：
 * - 不经过 cmd/start，路径作为 spawn 的参数直接传递，无命令拼接注入面；
 * - 仅接受本服务下载并校验通过、且位于 update 目录、文件名符合版本白名单的路径；
 * - 启动前复核文件 SHA256 与下载时记录的校验和基准一致（防下载后替换）；
 * - E1：启动前再次校验 Authenticode（配置了发布者指纹时失败即拒绝执行）。
 * @returns {Promise<{ok: true} | {error: string}>}
 */
export async function installUpdatePackage() {
  const file = getDownloadedFile()
  if (!file) return { error: '尚未下载更新包，请先下载更新' }
  const dir = getUpdateDir()
  const resolved = path.resolve(file)
  const inUpdateDir = resolved
    .toLowerCase()
    .startsWith(`${dir.toLowerCase()}${path.sep}`)
  if (
    !inUpdateDir ||
    !/^ModelVault-\d{1,5}\.\d{1,5}\.\d{1,5}\.exe$/.test(path.basename(resolved))
  ) {
    logger.warn(`拒绝启动更新目录之外的更新包: ${resolved}`)
    return { error: '更新包路径异常，请重新下载更新' }
  }
  try {
    // P0-5：主线程同步 IO 清零（数百 MB 更新包的 stat 在网络盘/挂起盘上
    // 可能阻塞主进程，与文件内其余路径的 fsp 异步口径一致）
    if (!(await fsp.stat(resolved)).isFile()) {
      return { error: '更新包不存在，请重新下载更新' }
    }
  } catch {
    return { error: '更新包不存在，请重新下载更新' }
  }
  // 安装前复核 SHA256：与下载完成时记录的校验和基准比对，覆盖「下载后
  // 文件被替换」的窗口——未配置发布者指纹时（验签退化为放行），这是
  // 安装前唯一的文件完整性防线；替换文件将被拒绝并清理
  const expectedChecksum = getDownloadedChecksum()
  if (!expectedChecksum) {
    return { error: '更新包缺少完整性基准，请重新下载更新' }
  }
  let actualChecksum
  try {
    actualChecksum = await hashFile(resolved)
  } catch {
    return { error: '更新包无法读取，请重新下载更新' }
  }
  if (actualChecksum !== expectedChecksum) {
    logger.warn(
      `更新包与下载时校验和不一致（可能已被替换），拒绝安装并清理: ${resolved}`,
    )
    await fsp.rm(resolved, { force: true }).catch(() => {})
    return {
      error:
        '更新包与下载时的校验和不一致（可能已被替换），已拒绝安装并清理，请重新下载更新',
    }
  }
  // 安装前复核签名：覆盖「下载后文件被替换」的窗口
  const signature = await verifyUpdateSignature(resolved)
  if (!signature.ok) {
    logger.warn(`拒绝启动验签失败的更新包: ${signature.error}`)
    // verifyUpdateSignature 契约：ok=false 时 error 必有值
    return { error: /** @type {string} */ (signature.error) }
  }
  // O2 启动握手：等待 spawn 结果确认（'spawn' 事件 / 'error' 事件 / 宽限
  // 兜底）后再决定是否退出旧实例——启动失败时保留当前应用，用户可重试或
  // 手动运行更新包
  const launch = await spawnUpdateConfirmed(resolved)
  if (!launch.ok) {
    logger.warn(
      `更新程序启动失败（旧实例保持运行）: ${launch.error || '未知原因'}`,
    )
    return {
      error: `启动更新程序失败${launch.error ? `: ${launch.error}` : ''}`,
    }
  }
  logger.info(`已拉起更新程序（等待当前实例退出）: ${resolved}`)
  setTimeout(() => app.quit(), QUIT_DELAY_MS)
  return { ok: true }
}
