import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { fakeUserData } from './setup'

/**
 * 缩略图隐藏窗口的 setWindowOpenHandler 纵深防御（#203）：
 * 主窗口的「拒绝新窗口」策略必须同样覆盖缩略图窗口——页面为 about:blank
 * 且不执行页面脚本，正常流不可能触发 window.open；若 preload/图片解码链
 * 被利用，窗口创建时注册的处理器兜底拒绝任意协议 URL 的新窗口创建。
 *
 * 渲染任务在本测试中必然超时失败（preload 桩不回传结果）：拒绝断言须在
 * 创建任务后立即挂载，避免超时先于 await 触发 unhandledRejection。
 */

/** 捕获创建的 BrowserWindow 实例（校验 webContents 上注册的处理器） */
const createdInstances = []

vi.mock('electron', () => ({
  app: {
    getPath: vi.fn(() => fakeUserData),
    getAppPath: vi.fn(() => '/modelvault-fake-app'),
    isPackaged: true,
  },
  BrowserWindow: class {
    constructor() {
      this.isDestroyed = () => false
      this.destroy = vi.fn()
      this.loadURL = vi.fn(async () => {})
      this.webContents = {
        on: vi.fn(),
        send: vi.fn(),
        setWindowOpenHandler: vi.fn(),
      }
      createdInstances.push(this)
    }
  },
}))

import {
  destroyThumbRenderer,
  renderThumbJpeg,
  setThumbRenderTimeoutForTests,
} from '../src/main/services/thumb-renderer'

/** 派发一个必然超时失败的渲染任务（拒绝断言即时挂载） */
function timeoutTask(buffer) {
  const task = renderThumbJpeg(buffer, {
    thumbWidth: 320,
    minSourceWidth: 640,
    quality: 0.8,
  })
  const rejection = expect(task).rejects.toThrow('缩略图渲染超时')
  return { rejection, task }
}

beforeEach(() => {
  createdInstances.length = 0
  setThumbRenderTimeoutForTests(20)
})

afterEach(() => {
  setThumbRenderTimeoutForTests()
  destroyThumbRenderer()
})

describe('缩略图隐藏窗口 setWindowOpenHandler（#203）', () => {
  it('窗口创建时注册拒绝处理器，任意协议 URL 均返回 deny', async () => {
    const { rejection } = timeoutTask(Buffer.from('x'))
    // 等待窗口就绪（loadURL 桩立即完成）
    await new Promise((r) => setTimeout(r, 30))
    expect(createdInstances.length).toBeGreaterThan(0)
    const wc = createdInstances[0].webContents
    expect(wc.setWindowOpenHandler).toHaveBeenCalledTimes(1)

    const handler = wc.setWindowOpenHandler.mock.calls[0][0]
    expect(handler({ url: 'https://evil.example.com' })).toEqual({
      action: 'deny',
    })
    expect(handler({ url: 'file:///C:/Windows/System32/calc.exe' })).toEqual({
      action: 'deny',
    })
    expect(handler({ url: 'smb://host/share' })).toEqual({ action: 'deny' })

    // 首试超时（无其他在途任务，无重排）：任务按超时拒绝收尾
    await rejection
  })

  it('窗口重建（超时销毁后）再次注册拒绝处理器', async () => {
    const first = timeoutTask(Buffer.from('x'))
    await new Promise((r) => setTimeout(r, 30))
    await first.rejection
    // 超时路径销毁窗口；下一任务惰性重建全新实例并同样注册处理器
    const second = timeoutTask(Buffer.from('y'))
    await new Promise((r) => setTimeout(r, 30))
    expect(createdInstances.length).toBe(2)
    const wc2 = createdInstances[1].webContents
    expect(wc2.setWindowOpenHandler).toHaveBeenCalledTimes(1)
    expect(
      wc2.setWindowOpenHandler.mock.calls[0][0]({ url: 'https://x.example' }),
    ).toEqual({ action: 'deny' })
    await second.rejection
  })
})
