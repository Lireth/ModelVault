/**
 * 本地/远程图片 URL 构造器（单一来源，主/渲染两侧共用）：
 *
 * Electron 使用自定义协议：
 *   mvimg://local/<encodeURIComponent(path)>
 *   civimg://remote/<encodeURIComponent(url)>
 *
 * Tauri 2 在 Windows/WebView2 上将自定义 URI Scheme 映射为
 * `http://<scheme>.localhost/<path>`（其余平台为 `<scheme>://localhost/<path>`），
 * 因此 Tauri 运行时必须输出对应 http 形态，否则 WebView2 不会路由到 Rust
 * 协议处理器。运行时判定只依赖 `window.__TAURI_INTERNALS__`（preload 不注入），
 * Electron main / Node / Vitest 均保持原协议 URL 不变。
 *
 * 零依赖纯函数模块：无 electron/node 导入，主进程与渲染进程均可直接导入。
 */

/** 本地图片自定义协议 scheme（与协议处理器注册保持一致） */
export const IMAGE_URL_SCHEME = 'mvimg'
/** 远程图片代理协议 scheme */
export const CIV_IMAGE_URL_SCHEME = 'civimg'

/** 是否运行在 Tauri 渲染器（WebView2 自定义协议映射为 http://<scheme>.localhost） */
function isTauriRenderer() {
  const scope = /** @type {any} */ (globalThis)
  return Boolean(scope?.window?.__TAURI_INTERNALS__)
}

/**
 * 由本地图片绝对路径构造渲染进程可用的本地图片 URL。
 * @param {string} filePath 图片绝对路径（空值返回空串）
 * @returns {string} Electron: `mvimg://local/<encoded>`；Tauri: `http://mvimg.localhost/local/<encoded>`
 */
export function toImageUrl(filePath) {
  if (!filePath) return ''
  const encoded = encodeURIComponent(filePath)
  return isTauriRenderer()
    ? `http://${IMAGE_URL_SCHEME}.localhost/local/${encoded}`
    : `${IMAGE_URL_SCHEME}://local/${encoded}`
}

/**
 * 由 Civitai 远程图片/视频 https URL 构造受控代理 URL。
 * @param {string} url 远程 https URL（空值返回空串）
 * @returns {string} Electron: `civimg://remote/<encoded>`；Tauri: `http://civimg.localhost/remote/<encoded>`
 */
export function toCivImageUrl(url) {
  if (!url) return ''
  const encoded = encodeURIComponent(url)
  return isTauriRenderer()
    ? `http://${CIV_IMAGE_URL_SCHEME}.localhost/remote/${encoded}`
    : `${CIV_IMAGE_URL_SCHEME}://remote/${encoded}`
}
