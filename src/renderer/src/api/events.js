/**
 * 统一事件订阅中心（Tauri Event → 旧 preload `subscribe` 语义）。
 *
 * 解决：
 * - 重复订阅：同一通道只建立一个底层 `listen`，多个监听器共享分发；
 * - 重复注销：取消函数幂等；同一监听器重复注册使用引用计数；
 * - 竞态：`listen` 尚未完成即取消订阅时，就绪后立即释放底层监听；
 * - 异常隔离：单个监听器抛错不影响同通道其他监听器。
 */

import { listen } from '@tauri-apps/api/event'

import { EVENT_CHANNEL_SET } from './channels'

/** @typedef {(payload: any) => void} EventListener */

/**
 * @typedef {Object} ChannelEntry
 * @property {Map<EventListener, number>} listeners 监听器 → 引用计数
 * @property {(() => void) | null} unlisten 底层监听释放函数
 * @property {boolean} listening 是否已发起/完成底层监听
 * @property {boolean} disposed 是否已释放并移出注册表
 */

/** @type {Map<string, ChannelEntry>} */
const entries = new Map()

/**
 * @param {string} channel
 * @param {ChannelEntry} entry
 */
function startListening(channel, entry) {
  entry.listening = true
  /** @param {import('@tauri-apps/api/event').Event<unknown>} event */
  const handler = (event) => {
    if (entry.disposed) return
    const payload = event.payload
    // 复制快照，允许监听器在回调中取消自己而不影响本轮分发
    for (const listener of Array.from(entry.listeners.keys())) {
      try {
        listener(payload)
      } catch (err) {
        console.error(`[tauri-api] 事件监听器异常（${channel}）:`, err)
      }
    }
  }
  listen(channel, handler)
    .then((fn) => {
      if (entry.disposed) {
        fn()
        return
      }
      entry.unlisten = fn
    })
    .catch((err) => {
      entry.listening = false
      console.warn(
        `[tauri-api] 订阅事件失败: ${channel}`,
        /** @type {any} */ (err)?.message || err,
      )
    })
}

/**
 * 同步返回取消函数的事件订阅。
 * @param {string} channel 事件通道
 * @param {EventListener} listener 事件回调
 * @returns {() => void} 幂等取消函数
 */
export function subscribe(channel, listener) {
  if (!EVENT_CHANNEL_SET.has(channel)) {
    throw new Error(`不允许的事件通道: ${channel}`)
  }
  let entry = entries.get(channel)
  if (!entry) {
    entry = {
      listeners: new Map(),
      unlisten: null,
      listening: false,
      disposed: false,
    }
    entries.set(channel, entry)
  }
  const count = entry.listeners.get(listener) || 0
  entry.listeners.set(listener, count + 1)
  if (!entry.listening) {
    startListening(channel, entry)
  }

  let active = true
  return () => {
    if (!active) return
    active = false
    const current = entries.get(channel)
    if (!current) return
    const remaining = (current.listeners.get(listener) || 0) - 1
    if (remaining > 0) {
      current.listeners.set(listener, remaining)
      return
    }
    current.listeners.delete(listener)
    if (current.listeners.size === 0) {
      current.disposed = true
      entries.delete(channel)
      if (current.unlisten) {
        current.unlisten()
        current.unlisten = null
      }
    }
  }
}

/** 当前存在活跃监听的通道列表（调试/测试用）。 */
export function getActiveEventChannels() {
  return Array.from(entries.keys())
}

/** 释放全部事件监听（应用卸载/测试清理用）。 */
export function disposeAllEventSubscriptions() {
  for (const entry of entries.values()) {
    entry.disposed = true
    entry.listeners.clear()
    if (entry.unlisten) {
      entry.unlisten()
      entry.unlisten = null
    }
  }
  entries.clear()
}
