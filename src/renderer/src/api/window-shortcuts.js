/**
 * Tauri 窗口级快捷键（等价旧 Electron `src/main/menu.js` 的 before-input-event）：
 * - F11：切换全屏（始终可用）；
 * - 开发环境：Ctrl+Shift+I 切换 DevTools、Ctrl+R 重载、Ctrl+Shift+R 强制重载；
 * - 发布构建不响应开发快捷键，且 Rust 侧同样拒绝（双重门禁）。
 *
 * 原生菜单栏与旧实现一致保持移除（Tauri 不设置应用菜单，主窗口隐藏菜单）。
 * 原 Electron 项目未使用 OS 级 `globalShortcut`，此处仅迁移窗口级快捷键。
 */

import { invokeInternal } from './invoke'

/**
 * 解析按键事件应触发的窗口动作（纯函数，便于单测）。
 * @param {{ key?: string, ctrl?: boolean, shift?: boolean }} input 归一化按键
 * @param {boolean} isDev 是否开发构建
 * @returns {'toggleDevtools'|'reload'|'forceReload'|'toggleFullscreen'|null}
 */
export function resolveWindowShortcut(input, isDev) {
  const key = String(input?.key || '').toLowerCase()
  const ctrl = Boolean(input?.ctrl)
  const shift = Boolean(input?.shift)
  if (isDev && ctrl && shift && key === 'i') return 'toggleDevtools'
  if (isDev && ctrl && !shift && key === 'r') return 'reload'
  if (isDev && ctrl && shift && key === 'r') return 'forceReload'
  if (key === 'f11') return 'toggleFullscreen'
  return null
}

/**
 * 键盘事件 → 窗口动作（读取 KeyboardEvent 修饰键）。
 * @param {KeyboardEvent} event 键盘事件
 * @param {boolean} isDev 是否开发构建
 */
export function shortcutActionFromEvent(event, isDev) {
  return resolveWindowShortcut(
    {
      key: event?.key,
      ctrl: Boolean(event?.ctrlKey || event?.metaKey),
      shift: Boolean(event?.shiftKey),
    },
    isDev,
  )
}

/**
 * @param {string} action 窗口动作名
 */
function defaultShortcutDispatch(action) {
  invokeInternal('window_handle_shortcut', {
    payload: { action },
  }).then((res) => {
    if (res?.error) {
      console.warn(`[tauri-api] 窗口快捷键执行失败: ${res.error}`)
    }
  })
}

/**
 * 安装窗口级快捷键监听（捕获阶段，先于页面/输入框处理）。
 * @param {{ isDev?: boolean, onAction?: (action: string) => void }} [options]
 * @returns {() => void} 卸载函数
 */
export function installWindowShortcuts(options = {}) {
  if (typeof window === 'undefined') return () => {}
  const isDev =
    options.isDev !== undefined ? Boolean(options.isDev) : isDevBuildDefault()
  const onAction = options.onAction
  const dispatch =
    typeof onAction === 'function' ? onAction : defaultShortcutDispatch
  const handler = (/** @type {KeyboardEvent} */ event) => {
    const action = shortcutActionFromEvent(event, isDev)
    if (!action) return
    event.preventDefault()
    dispatch(action)
  }
  window.addEventListener('keydown', handler, true)
  return () => window.removeEventListener('keydown', handler, true)
}

/** 与 api/platform.js 同口径的开发构建判断（独立避免循环依赖）。 */
function isDevBuildDefault() {
  const meta = /** @type {{ env?: { DEV?: boolean } }} */ (
    /** @type {unknown} */ (import.meta)
  )
  return Boolean(meta.env && meta.env.DEV)
}
