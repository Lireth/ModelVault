/**
 * 运行环境判断（前端）。
 *
 * - `isTauriRuntime()`：Tauri 2 注入 `window.__TAURI_INTERNALS__`；
 * - `isDevBuild()`：Vite `import.meta.env.DEV`（与 Tauri dev/build 对应），
 *   供兼容层 / UI 区分开发与生产构建。
 */

/** @returns {boolean} */
export function isTauriRuntime() {
  if (typeof window === 'undefined') return false
  const w = /** @type {any} */ (window)
  return typeof w.__TAURI_INTERNALS__ !== 'undefined'
}

/** @returns {boolean} */
export function isDevBuild() {
  const meta = /** @type {{ env?: { DEV?: boolean } }} */ (
    /** @type {unknown} */ (import.meta)
  )
  return Boolean(meta.env && meta.env.DEV)
}
