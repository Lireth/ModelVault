import { beforeEach, describe, expect, it, vi } from 'vitest'
import fs from 'node:fs'
import path from 'node:path'

const tauri = vi.hoisted(() => ({
  invoke: vi.fn(),
  listen: vi.fn(),
}))

vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }))
vi.mock('@tauri-apps/api/event', () => ({ listen: tauri.listen }))

import {
  LEGACY_CHANNELS,
  INVOKE_COMMANDS,
  CHANNEL_STATUS,
  EVENT_CHANNELS,
  FS_EVENT_CHANNELS,
} from '../src/renderer/src/api/channels.js'
import { invokeChannel } from '../src/renderer/src/api/invoke.js'
import {
  subscribe,
  getActiveEventChannels,
  disposeAllEventSubscriptions,
} from '../src/renderer/src/api/events.js'
import { IPC_CONTRACT } from '../src/shared/generated/ipc-contract.js'

const flush = () => new Promise((resolve) => setTimeout(resolve, 0))

function setupListen() {
  /** @type {Map<string, (event: { payload: unknown }) => void>} */
  const handlers = new Map()
  const unlistenCalls = []
  tauri.listen.mockImplementation((channel, handler) => {
    handlers.set(channel, handler)
    return Promise.resolve(() => unlistenCalls.push(channel))
  })
  return { handlers, unlistenCalls }
}

describe('Tauri IPC 契约与适配层', () => {
  beforeEach(() => {
    tauri.invoke.mockReset()
    tauri.listen.mockReset()
    disposeAllEventSubscriptions()
  })

  it('契约 JSON 与生成 JS、58 通道/12 事件/11 fs 命令完全一致', () => {
    const jsonPath = path.resolve(
      __dirname,
      '../src/shared/generated/ipc-contract.json',
    )
    const json = JSON.parse(fs.readFileSync(jsonPath, 'utf8'))
    expect(json).toEqual(IPC_CONTRACT)
    expect(json.channels).toHaveLength(58)
    expect(LEGACY_CHANNELS).toHaveLength(58)
    expect(Object.keys(INVOKE_COMMANDS)).toHaveLength(58)
    expect(EVENT_CHANNELS).toHaveLength(12)
    expect(FS_EVENT_CHANNELS).toHaveLength(2)
    expect(json.events).toHaveLength(14)
    expect(json.fsCommands).toHaveLength(11)
    expect(Object.keys(CHANNEL_STATUS)).toHaveLength(58)
    // 每条旧通道都有对应 command 且状态合法
    for (const item of json.channels) {
      expect(INVOKE_COMMANDS[item.channel]).toBe(item.command)
      expect(['implemented', 'partial', 'pending']).toContain(
        CHANNEL_STATUS[item.channel],
      )
      if (item.status === 'pending') {
        expect(typeof item.reason).toBe('string')
        expect(item.reason.length).toBeGreaterThan(0)
      }
    }
    const pending = json.channels.filter((c) => c.status === 'pending')
    expect(pending).toHaveLength(0)
    expect(
      json.channels.filter((c) => c.status === 'implemented'),
    ).toHaveLength(58)
    expect(json.channels.filter((c) => c.status === 'partial')).toHaveLength(0)
  })

  it('统一 invoke 封装：所有旧通道调用已注册 command，错误收敛不抛出', async () => {
    tauri.invoke.mockResolvedValue({ ok: true })
    const result = await invokeChannel('app:getInfo')
    expect(tauri.invoke).toHaveBeenCalledWith('app_get_info', { payload: null })
    expect(result).toEqual({ ok: true })

    tauri.invoke.mockClear()
    await invokeChannel('models:scan', { folder: 'D:\\models' })
    expect(tauri.invoke).toHaveBeenCalledWith('models_scan', {
      payload: { folder: 'D:\\models' },
    })

    // 未登记通道 fail-closed，不触发底层 invoke
    tauri.invoke.mockClear()
    const unknown = await invokeChannel('unknown:channel', {})
    expect(tauri.invoke).not.toHaveBeenCalled()
    expect(unknown.code).toBe('E_VALIDATION')

    // Tauri invoke 异常统一收敛为 E_INTERNAL 结构
    tauri.invoke.mockRejectedValue(new Error('command failed'))
    const failed = await invokeChannel('models:scan', { folder: 'D:\\models' })
    expect(failed).toEqual({ error: 'command failed', code: 'E_INTERNAL' })

    // 业务错误保留原 code（例如 pending 通道 E_NOT_IMPLEMENTED）
    tauri.invoke.mockResolvedValue({
      error: '接口 models:scan 已完成通信层映射，业务后端尚未迁移',
      code: 'E_NOT_IMPLEMENTED',
    })
    const pending = await invokeChannel('models:scan', { folder: 'D:\\models' })
    expect(pending.code).toBe('E_NOT_IMPLEMENTED')

    // 缺省 code 的 canceled / folderMissing 响应补齐
    tauri.invoke.mockResolvedValue({ canceled: true })
    expect((await invokeChannel('models:scan', {})).code).toBe('E_CANCELED')
    tauri.invoke.mockResolvedValue({ folderMissing: true })
    expect(
      (await invokeChannel('models:openLibrary', { folder: 'x' })).code,
    ).toBe('E_OFFLINE')
  })

  it('事件中心：同通道只建立一次 listen，多个监听器共享分发', async () => {
    const { handlers, unlistenCalls } = setupListen()
    const cb1 = vi.fn()
    const cb2 = vi.fn()
    const off1 = subscribe('models:scanProgress', cb1)
    const off2 = subscribe('models:scanProgress', cb2)

    expect(tauri.listen).toHaveBeenCalledTimes(1)
    expect(tauri.listen.mock.calls[0][0]).toBe('models:scanProgress')
    expect(getActiveEventChannels()).toEqual(['models:scanProgress'])
    await flush()

    handlers.get('models:scanProgress')({
      payload: { dirs: 1, found: 2, current: 'x' },
    })
    expect(cb1).toHaveBeenCalledWith({ dirs: 1, found: 2, current: 'x' })
    expect(cb2).toHaveBeenCalledWith({ dirs: 1, found: 2, current: 'x' })

    off1()
    expect(unlistenCalls).toEqual([])
    off2()
    expect(unlistenCalls).toEqual(['models:scanProgress'])
    expect(getActiveEventChannels()).toEqual([])
  })

  it('事件中心：重复订阅同一监听器去重、取消函数幂等', async () => {
    const { handlers, unlistenCalls } = setupListen()
    const listener = vi.fn()
    const off1 = subscribe('models:storeError', listener)
    const off2 = subscribe('models:storeError', listener)
    expect(tauri.listen).toHaveBeenCalledTimes(1)
    await flush()

    handlers.get('models:storeError')({ payload: { message: 'x' } })
    expect(listener).toHaveBeenCalledTimes(1)

    off1()
    off1() // 重复调用幂等
    expect(unlistenCalls).toEqual([])
    expect(getActiveEventChannels()).toEqual(['models:storeError'])

    handlers.get('models:storeError')({ payload: { message: 'y' } })
    expect(listener).toHaveBeenCalledTimes(2)

    off2()
    expect(unlistenCalls).toEqual(['models:storeError'])
    expect(getActiveEventChannels()).toEqual([])
  })

  it('事件中心：listen 就绪前取消订阅会立即释放底层监听', async () => {
    let resolveListen
    const unlisten = vi.fn()
    tauri.listen.mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveListen = () => resolve(unlisten)
        }),
    )
    const off = subscribe('models:thumbsReady', vi.fn())
    off()
    expect(getActiveEventChannels()).toEqual([])
    resolveListen()
    await flush()
    expect(unlisten).toHaveBeenCalledTimes(1)
  })

  it('事件中心：取消后重新订阅会重新建立底层 listen', async () => {
    setupListen()
    const off1 = subscribe('app:updateProgress', vi.fn())
    expect(tauri.listen).toHaveBeenCalledTimes(1)
    off1()
    const off2 = subscribe('app:updateProgress', vi.fn())
    expect(tauri.listen).toHaveBeenCalledTimes(2)
    off2()
  })

  it('事件中心：单监听器异常不影响其他监听器，且拒绝未登记事件通道', async () => {
    const { handlers } = setupListen()
    const bad = vi.fn(() => {
      throw new Error('boom')
    })
    const good = vi.fn()
    const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => {})
    const off1 = subscribe('models:fsChanged', bad)
    const off2 = subscribe('models:fsChanged', good)
    await flush()
    handlers.get('models:fsChanged')({ payload: { root: 'r', dirs: ['a'] } })
    expect(good).toHaveBeenCalledWith({ root: 'r', dirs: ['a'] })
    errorSpy.mockRestore()
    off1()
    off2()
    expect(() => subscribe('unknown:event', vi.fn())).toThrow(
      /不允许的事件通道/,
    )
  })
})
