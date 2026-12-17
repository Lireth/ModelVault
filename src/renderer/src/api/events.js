/**
 * Tauri 事件订阅适配：保持旧 preload `subscribe(channel, listener)` 的
 * 调用方式与同步返回的取消函数。
 *
 * Tauri `listen` 返回 Promise<UnlistenFn>；这里在同步返回的取消函数中
 * 处理“订阅尚未就绪即被取消”的竞态。
 */

import { listen } from '@tauri-apps/api/event'

import { EVENT_CHANNEL_SET } from './channels'

/**
 * 同步返回取消函数的事件订阅。
 * @param {string} channel 事件通道
 * @param {(payload: any) => void} listener 事件回调
 * @returns {() => void} 取消监听函数
 */
export function subscribe(channel, listener) {
  if (!EVENT_CHANNEL_SET.has(channel)) {
    throw new Error(`不允许的事件通道: ${channel}`)
  }
  let disposed = false
  /** @type {(() => void) | null} */
  let unlisten = null
  /** @param {import('@tauri-apps/api/event').Event<unknown>} event */
  const handler = (event) => {
    listener(event.payload)
  }
  listen(channel, handler)
    .then((fn) => {
      if (disposed) fn()
      else unlisten = fn
    })
    .catch((err) => {
      // 订阅失败不抛给组件（旧 preload 在事件循环内注册，失败仅告警）
      console.warn(
        `[tauri-api] 订阅事件失败: ${channel}`,
        /** @type {any} */ (err)?.message || err,
      )
    })
  return () => {
    disposed = true
    if (unlisten) {
      unlisten()
      unlisten = null
    }
  }
}
