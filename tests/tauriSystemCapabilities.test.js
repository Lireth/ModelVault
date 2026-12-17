// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import fs from 'node:fs'
import path from 'node:path'

const tauri = vi.hoisted(() => ({
  invoke: vi.fn(),
  onDragDropEvent: vi.fn(),
}))

vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }))
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({
    onDragDropEvent: tauri.onDragDropEvent,
  }),
}))

import {
  resolveWindowShortcut,
  shortcutActionFromEvent,
  installWindowShortcuts,
} from '../src/renderer/src/api/window-shortcuts.js'
import {
  toCssPosition,
  normalizeDragDropPayload,
  resolveBusinessDropTarget,
  subscribeTauriDragDrop,
  resetDragDropBridgeForTests,
} from '../src/renderer/src/api/drag-drop.js'
import { writeClipboardText } from '../src/renderer/src/api/system.js'

const flush = () => new Promise((resolve) => setTimeout(resolve, 0))

describe('Tauri 系统级能力桥接与最小权限', () => {
  beforeEach(() => {
    tauri.invoke.mockReset()
    tauri.onDragDropEvent.mockReset()
    resetDragDropBridgeForTests()
    delete (/** @type {any} */ (window).__TAURI_INTERNALS__)
  })

  afterEach(() => {
    delete (/** @type {any} */ (window).__TAURI_INTERNALS__)
  })

  it('窗口快捷键映射与旧 menu.js 保持一致（开发键仅开发构建生效）', () => {
    expect(
      resolveWindowShortcut({ key: 'i', ctrl: true, shift: true }, true),
    ).toBe('toggleDevtools')
    expect(
      resolveWindowShortcut({ key: 'i', ctrl: true, shift: true }, false),
    ).toBeNull()
    expect(
      resolveWindowShortcut({ key: 'r', ctrl: true, shift: false }, true),
    ).toBe('reload')
    expect(
      resolveWindowShortcut({ key: 'r', ctrl: true, shift: true }, true),
    ).toBe('forceReload')
    expect(resolveWindowShortcut({ key: 'r', ctrl: true }, false)).toBeNull()
    expect(resolveWindowShortcut({ key: 'F11', ctrl: false }, false)).toBe(
      'toggleFullscreen',
    )
    expect(
      resolveWindowShortcut({ key: 'F11', ctrl: true, shift: true }, false),
    ).toBe('toggleFullscreen')
    expect(resolveWindowShortcut({ key: 'f', ctrl: true }, true)).toBeNull()
    expect(
      shortcutActionFromEvent(
        { key: 'F11', ctrlKey: false, shiftKey: false },
        false,
      ),
    ).toBe('toggleFullscreen')
  })

  it('安装窗口快捷键后拦截事件并分发动作，卸载后不再响应', () => {
    const actions = []
    const off = installWindowShortcuts({
      isDev: true,
      onAction: (action) => actions.push(action),
    })
    const f11 = new KeyboardEvent('keydown', { key: 'F11', cancelable: true })
    window.dispatchEvent(f11)
    expect(f11.defaultPrevented).toBe(true)
    expect(actions).toEqual(['toggleFullscreen'])

    const plain = new KeyboardEvent('keydown', { key: 'a', cancelable: true })
    window.dispatchEvent(plain)
    expect(plain.defaultPrevented).toBe(false)

    off()
    const after = new KeyboardEvent('keydown', { key: 'F11', cancelable: true })
    window.dispatchEvent(after)
    expect(after.defaultPrevented).toBe(false)
    expect(actions).toEqual(['toggleFullscreen'])
  })

  it('拖放坐标换算与业务接收区识别', () => {
    expect(toCssPosition({ x: 200, y: 100 }, 2)).toEqual({ x: 100, y: 50 })
    expect(toCssPosition({ x: 10, y: 20 }, 0)).toEqual({ x: 10, y: 20 })
    expect(toCssPosition(undefined, 1)).toEqual({ x: 0, y: 0 })

    const normalized = normalizeDragDropPayload(
      {
        type: 'drop',
        paths: ['D:\\models\\a.safetensors', ''],
        position: { x: 40, y: 20 },
      },
      { shiftKey: true, devicePixelRatio: 2 },
    )
    expect(normalized).toEqual({
      type: 'drop',
      paths: ['D:\\models\\a.safetensors'],
      position: { x: 20, y: 10 },
      shiftKey: true,
    })
    expect(normalizeDragDropPayload({ type: 'unknown' }).type).toBe('leave')

    const zone = document.createElement('div')
    zone.setAttribute('data-drop-images', '')
    const child = document.createElement('span')
    zone.appendChild(child)
    document.body.appendChild(zone)
    expect(resolveBusinessDropTarget(child)).toBe(zone)
    expect(resolveBusinessDropTarget(document.body)).toBeNull()
    zone.remove()
  })

  it('拖放桥接：多订阅共享监听、drop 时读取 Shift 状态并分发业务目标标记', async () => {
    let rawHandler = null
    tauri.onDragDropEvent.mockImplementation(async (handler) => {
      rawHandler = handler
      return vi.fn()
    })
    tauri.invoke.mockResolvedValue({ shift: true, ctrl: false, alt: false })

    const zone = document.createElement('div')
    zone.setAttribute('data-drop-images', '')
    document.body.appendChild(zone)
    const originalElementFromPoint = document.elementFromPoint
    Object.defineProperty(document, 'elementFromPoint', {
      configurable: true,
      value: () => zone,
    })

    try {
      const received = []
      const off1 = subscribeTauriDragDrop((event) => received.push(event))
      const off2 = subscribeTauriDragDrop(() => {})
      await flush()
      expect(tauri.onDragDropEvent).toHaveBeenCalledTimes(1)

      rawHandler({
        payload: {
          type: 'drop',
          paths: ['D:\\images\\cover.png'],
          position: { x: 10, y: 20 },
        },
      })
      await flush()
      await flush()
      expect(tauri.invoke).toHaveBeenCalledWith('system_modifier_state', {})
      expect(received).toHaveLength(1)
      expect(received[0]).toMatchObject({
        type: 'drop',
        paths: ['D:\\images\\cover.png'],
        shiftKey: true,
        businessTarget: true,
      })

      off1()
      off2()
    } finally {
      document.body.innerHTML = ''
      if (originalElementFromPoint) {
        Object.defineProperty(document, 'elementFromPoint', {
          configurable: true,
          value: originalElementFromPoint,
        })
      } else {
        delete (/** @type {any} */ (document).elementFromPoint)
      }
    }
  })

  it('剪贴板写入：Tauri 走 Rust 命令，Electron 走 Web Clipboard API', async () => {
    // Electron 路径
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText },
    })
    await writeClipboardText('hello')
    expect(writeText).toHaveBeenCalledWith('hello')

    // Tauri 路径
    Object.defineProperty(window, '__TAURI_INTERNALS__', {
      configurable: true,
      value: {},
    })
    tauri.invoke.mockResolvedValue({ ok: true })
    await writeClipboardText('world')
    expect(tauri.invoke).toHaveBeenCalledWith('system_clipboard_write_text', {
      payload: { text: 'world' },
    })

    tauri.invoke.mockResolvedValue({ error: '写入剪贴板失败', code: 'E_IO' })
    await expect(writeClipboardText('bad')).rejects.toThrow('写入剪贴板失败')
  })

  it('Capabilities 保持最小权限：无 core:default 与插件权限', () => {
    const capabilityPath = path.resolve(
      __dirname,
      '../src-tauri/capabilities/main.json',
    )
    const capability = JSON.parse(fs.readFileSync(capabilityPath, 'utf8'))
    expect(capability.windows).toEqual(['main'])
    const permissions = capability.permissions
    expect(permissions).not.toContain('core:default')
    for (const permission of permissions) {
      expect(permission).not.toMatch(
        /^(dialog|clipboard-manager|fs|shell|opener):/,
      )
    }
    // 仅保留实际使用的最小窗口/事件权限
    expect(new Set(permissions)).toEqual(
      new Set([
        'core:event:allow-listen',
        'core:event:allow-unlisten',
        'core:window:allow-minimize',
        'core:window:allow-toggle-maximize',
        'core:window:allow-close',
        'core:window:allow-start-dragging',
        'core:window:allow-internal-toggle-maximize',
      ]),
    )
  })
})
