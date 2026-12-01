import logger from '../logger'
import { errorMessage } from '../../shared/error-text'

/**
 * 持久化失败通知（C2 自 store.js 拆出）：
 * 元数据 store.json 与应用设置 settings.json 落盘失败共用同一通知通道，
 * 写日志并回调监听器（IPC 层注册，向渲染进程广播，防止用户标注静默丢失）。
 */

/** 元数据落盘失败监听器（IPC 层注册） */
/** @type {((err: unknown) => void) | null} */
let storeSaveErrorListener = null

/**
 * 最近一次持久化失败快照（O16 持久化状态中心）：getStorePersistenceStatus
 * 随状态一并回传，渲染层浮条在轮询间隙也能看到最近错误的文案与时间，
 * 而不必依赖 toast 的瞬时可见性。
 * @type {{at: number, message: string}}
 */
let lastStoreSaveError = { at: 0, message: '' }

/**
 * 读取最近一次持久化失败快照（无失败时 at=0 且 message 为空串）。
 * @returns {{at: number, message: string}}
 */
export function getLastStoreSaveError() {
  return lastStoreSaveError
}

/**
 * 注册持久化失败监听器（传 null 可清除）。
 * @param {((err: unknown) => void) | null} fn
 */
export function setStoreSaveErrorListener(fn) {
  storeSaveErrorListener = typeof fn === 'function' ? fn : null
}

/**
 * 统一处理持久化失败：写日志并通知监听器。
 * 监听器自身异常不影响保存流程（仅降级为日志）。
 * @param {unknown} err
 */
export function notifyStoreSaveError(err) {
  const message = errorMessage(err)
  logger.error(`持久化写入失败: ${message}`)
  lastStoreSaveError = { at: Date.now(), message }
  if (storeSaveErrorListener) {
    try {
      storeSaveErrorListener(err)
    } catch (listenErr) {
      logger.warn(`落盘失败监听器异常: ${errorMessage(listenErr)}`)
    }
  }
}
