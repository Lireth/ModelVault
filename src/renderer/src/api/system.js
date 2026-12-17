/**
 * 渲染层系统能力桥接（仅 Tauri 运行时启用；Electron 保持原 navigator/Electron 行为）。
 *
 * - 剪贴板文本写入：Tauri 走 Rust `system_clipboard_write_text`（官方
 *   clipboard-manager 插件，前端不持有插件权限）；Electron 走 Web Clipboard API。
 */

import { invokeInternal } from './invoke'
import { isTauriRuntime } from './platform'

/**
 * 写入系统剪贴板文本。
 * @param {string} text 待写入文本
 * @returns {Promise<void>}
 */
export async function writeClipboardText(text) {
  const content = String(text ?? '')
  if (isTauriRuntime()) {
    const res = await invokeInternal('system_clipboard_write_text', {
      payload: { text: content },
    })
    if (res?.error) throw new Error(res.error)
    return
  }
  if (
    typeof navigator !== 'undefined' &&
    navigator.clipboard &&
    typeof navigator.clipboard.writeText === 'function'
  ) {
    await navigator.clipboard.writeText(content)
    return
  }
  throw new Error('当前环境不支持剪贴板写入')
}
