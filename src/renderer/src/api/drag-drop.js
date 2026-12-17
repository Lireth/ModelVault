/**
 * Tauri 拖放事件桥接（替代 Electron preload 的 `webUtils.getPathForFile`）。
 *
 * 背景：Tauri 2 在 Rust 侧接管 OS 文件拖放并向前端派发 `tauri://drag-*`
 * 事件（`getCurrentWindow().onDragDropEvent`），事件载荷直接给出真实路径与
 * 物理像素坐标，但不再提供 HTML5 `DataTransfer.files` 与修饰键。
 *
 * 本模块负责：
 * - 多订阅者共享一个底层监听（App 整窗导入与 CoverPanel 封面导入共存）；
 * - 物理坐标 → CSS 像素坐标（除以 devicePixelRatio，供 elementFromPoint 使用）；
 * - drop 时读取修饰键状态（Rust `system_modifier_state`，保留 Shift=移动语义）；
 * - 业务接收区（`[data-drop-images]`）判定，避免封面拖图被当作模型导入。
 */

import { getCurrentWindow } from '@tauri-apps/api/window'

import { invokeInternal } from './invoke'

/** @typedef {{ type: 'enter'|'over'|'drop'|'leave', paths: string[], position: { x: number, y: number }, shiftKey: boolean, target: Element|null, businessTarget: boolean }} NormalizedDragEvent */

/** @type {Set<(event: NormalizedDragEvent) => void>} */
const listeners = new Set()
/** @type {null | (() => void | Promise<void>)} */
let unlisten = null
/** @type {Promise<void> | null} */
let starting = null

/**
 * 物理坐标换算为 CSS 像素坐标（纯函数）。
 * @param {{ x?: number, y?: number } | undefined} position 物理像素坐标
 * @param {number} devicePixelRatio 设备像素比
 */
export function toCssPosition(position, devicePixelRatio) {
  const ratio =
    Number.isFinite(devicePixelRatio) && devicePixelRatio > 0
      ? devicePixelRatio
      : 1
  const x = Number.isFinite(position?.x) ? Number(position?.x) : 0
  const y = Number.isFinite(position?.y) ? Number(position?.y) : 0
  return { x: x / ratio, y: y / ratio }
}

/**
 * 判断坐标下的元素是否位于业务图片接收区（如封面面板）。
 * @param {{ x: number, y: number }} position CSS 像素坐标
 * @returns {Element | null}
 */
export function elementAtPoint(position) {
  if (
    typeof document === 'undefined' ||
    typeof document.elementFromPoint !== 'function'
  ) {
    return null
  }
  try {
    return document.elementFromPoint(position.x, position.y)
  } catch {
    return null
  }
}

/**
 * 把元素归一化为业务图片接收区根元素（无命中返回 null）。
 * @param {Element | null} target DOM 元素
 * @returns {Element | null}
 */
export function resolveBusinessDropTarget(target) {
  if (!target || typeof target.closest !== 'function') return null
  return target.closest('[data-drop-images]')
}

async function readModifierState() {
  try {
    const res = await invokeInternal('system_modifier_state')
    return { shiftKey: Boolean(res?.shift) }
  } catch {
    return { shiftKey: false }
  }
}

/**
 * 归一化 Tauri DragDropEvent（导出便于单测）。
 * @param {{ type?: string, paths?: string[], position?: { x?: number, y?: number } } | undefined} raw
 * @param {{ shiftKey?: boolean, devicePixelRatio?: number }} [options]
 * @returns {{ type: 'enter'|'over'|'drop'|'leave', paths: string[], position: { x: number, y: number }, shiftKey: boolean }}
 */
export function normalizeDragDropPayload(raw, options = {}) {
  const type =
    raw?.type === 'enter' ||
    raw?.type === 'over' ||
    raw?.type === 'drop' ||
    raw?.type === 'leave'
      ? raw.type
      : 'leave'
  const paths = Array.isArray(raw?.paths)
    ? raw.paths.filter((item) => typeof item === 'string' && item)
    : []
  const position = toCssPosition(raw?.position, options.devicePixelRatio ?? 1)
  return {
    type,
    paths,
    position,
    shiftKey: Boolean(options.shiftKey),
  }
}

/**
 * @param {{ type?: string, paths?: string[], position?: { x?: number, y?: number } } | undefined} payload
 */
async function dispatchRaw(payload) {
  let shiftKey = false
  if (payload?.type === 'drop') {
    shiftKey = (await readModifierState()).shiftKey
  }
  const normalized = normalizeDragDropPayload(payload, {
    shiftKey,
    devicePixelRatio:
      typeof window !== 'undefined' ? window.devicePixelRatio || 1 : 1,
  })
  const target = elementAtPoint(normalized.position)
  const event = {
    ...normalized,
    target,
    businessTarget: Boolean(resolveBusinessDropTarget(target)),
  }
  for (const listener of Array.from(listeners)) {
    try {
      listener(event)
    } catch (err) {
      console.error('[tauri-api] 拖放监听器异常:', err)
    }
  }
}

async function ensureStarted() {
  if (unlisten || starting) return starting
  starting = (async () => {
    try {
      const current = getCurrentWindow()
      const off = await current.onDragDropEvent((event) => {
        void dispatchRaw(event?.payload)
      })
      if (listeners.size === 0) {
        off()
      } else {
        unlisten = off
      }
    } catch (err) {
      console.warn('[tauri-api] 订阅拖放事件失败:', err)
    } finally {
      starting = null
    }
  })()
  return starting
}

/**
 * 订阅 Tauri 拖放事件。
 * @param {(event: NormalizedDragEvent) => void} handler 事件回调
 * @returns {() => void} 同步取消函数
 */
export function subscribeTauriDragDrop(handler) {
  listeners.add(handler)
  void ensureStarted()
  return () => {
    listeners.delete(handler)
    if (listeners.size === 0 && unlisten) {
      try {
        const off = unlisten
        unlisten = null
        void Promise.resolve(off())
      } catch (err) {
        console.warn('[tauri-api] 取消拖放订阅失败:', err)
      }
    }
  }
}

/** 仅测试使用：复位内部状态。 */
export function resetDragDropBridgeForTests() {
  listeners.clear()
  unlisten = null
  starting = null
}
