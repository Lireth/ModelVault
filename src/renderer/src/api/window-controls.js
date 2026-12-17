/**
 * Tauri 无边框窗口的标题栏窗口控制（最小化 / 最大化还原 / 关闭）。
 * 仅在 Tauri 运行时被调用；Electron 继续使用原生标题栏控件。
 */

import { getCurrentWindow } from '@tauri-apps/api/window'

/** 最小化主窗口。 */
export async function minimizeMainWindow() {
  try {
    await getCurrentWindow().minimize()
  } catch (err) {
    console.warn('[tauri-api] 最小化窗口失败', err)
  }
}

/** 切换主窗口最大化/还原。 */
export async function toggleMaximizeMainWindow() {
  try {
    await getCurrentWindow().toggleMaximize()
  } catch (err) {
    console.warn('[tauri-api] 切换最大化失败', err)
  }
}

/** 关闭主窗口（触发 Rust 侧关闭编排）。 */
export async function closeMainWindow() {
  try {
    await getCurrentWindow().close()
  } catch (err) {
    console.warn('[tauri-api] 关闭窗口失败', err)
  }
}
