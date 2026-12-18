// @vitest-environment jsdom
import { afterEach, describe, expect, it } from 'vitest'
import fs from 'node:fs'
import path from 'node:path'

import {
  CIV_IMAGE_URL_SCHEME,
  IMAGE_URL_SCHEME,
  toCivImageUrl,
  toImageUrl,
} from '../src/shared/image-url.js'

/**
 * 图片 URL 运行时适配测试：
 * - Electron/Node 维持 mvimg:// / civimg:// 自定义协议；
 * - Tauri 2（Windows/WebView2 将自定义协议映射为 http://<scheme>.localhost）
 *   输出 http 形态，与 Rust 协议解析器一一对应；
 * - 渲染层 CSP 允许两种形态（Electron 协议 + Tauri localhost 源）。
 */

afterEach(() => {
  delete (/** @type {any} */ (window).__TAURI_INTERNALS__)
})

describe('图片协议 URL 运行时适配', () => {
  it('Electron 环境保持原协议 URL 与编码规则', () => {
    expect(IMAGE_URL_SCHEME).toBe('mvimg')
    expect(CIV_IMAGE_URL_SCHEME).toBe('civimg')
    const local = toImageUrl('D:\\Models\\封面 1.png')
    expect(local).toBe(
      `mvimg://local/${encodeURIComponent('D:\\Models\\封面 1.png')}`,
    )
    const remote = toCivImageUrl('https://image.civitai.com/a/b.png?x=1')
    expect(remote).toBe(
      `civimg://remote/${encodeURIComponent('https://image.civitai.com/a/b.png?x=1')}`,
    )
    expect(toImageUrl('')).toBe('')
    expect(toCivImageUrl('')).toBe('')
  })

  it('Tauri 环境输出 WebView2 自定义协议映射 URL', () => {
    Object.defineProperty(window, '__TAURI_INTERNALS__', {
      configurable: true,
      value: {},
    })
    const local = toImageUrl('D:\\Models\\封面 1.png')
    expect(local).toBe(
      `http://mvimg.localhost/local/${encodeURIComponent('D:\\Models\\封面 1.png')}`,
    )
    const remote = toCivImageUrl('https://image.civitai.com/a/b.png?x=1')
    expect(remote).toBe(
      `http://civimg.localhost/remote/${encodeURIComponent('https://image.civitai.com/a/b.png?x=1')}`,
    )
    expect(toImageUrl('')).toBe('')
  })

  it('CSP 同时放行 Electron 协议与 Tauri localhost 图片/视频源', () => {
    const html = fs.readFileSync(
      path.resolve(__dirname, '../src/renderer/index.html'),
      'utf8',
    )
    expect(html).toContain('img-src')
    expect(html).toContain('mvimg:')
    expect(html).toContain('civimg:')
    expect(html).toContain('http://mvimg.localhost')
    expect(html).toContain('http://civimg.localhost')
    expect(html).toContain('media-src')
    expect(html).toContain('http://civimg.localhost')
  })
})
