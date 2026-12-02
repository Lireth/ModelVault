import { beforeEach, describe, expect, it, vi } from 'vitest'

/**
 * 网络代理应用（O6）单元测试：
 * 代理属机器级设置，单点注入默认 session 覆盖全部联网服务（识别/示例图/
 * 更新下载）。本文件锁定三条契约：
 * - 模式映射与 Electron setProxy 口径一致（system/direct/fixed_servers）；
 * - manual 但地址为空时回退 system（避免「无规则固定代理」导致全量失败）；
 * - 配置签名去重（相同配置不重复 setProxy，不打断在途连接），失败只告警。
 */

const { setProxy } = vi.hoisted(() => ({ setProxy: vi.fn() }))

vi.mock('electron', () => ({
  session: { defaultSession: { setProxy } },
}))

import {
  applyNetworkProxy,
  resetNetworkProxyForTests,
} from '../src/main/services/network-proxy'

beforeEach(() => {
  setProxy.mockReset()
  setProxy.mockResolvedValue(undefined)
  resetNetworkProxyForTests()
})

describe('applyNetworkProxy', () => {
  it('默认跟随系统代理', async () => {
    const mode = await applyNetworkProxy({})
    expect(mode).toBe('system')
    expect(setProxy).toHaveBeenCalledWith({ mode: 'system' })
  })

  it('直连模式显式绕过系统代理', async () => {
    await applyNetworkProxy({ proxyMode: 'direct' })
    expect(setProxy).toHaveBeenCalledWith({ mode: 'direct' })
  })

  it('手动模式使用固定代理服务器，本地地址直连', async () => {
    const mode = await applyNetworkProxy({
      proxyMode: 'manual',
      proxyUrl: ' http://127.0.0.1:7890 ',
    })
    expect(mode).toBe('manual')
    expect(setProxy).toHaveBeenCalledWith({
      mode: 'fixed_servers',
      proxyRules: 'http://127.0.0.1:7890',
      proxyBypassRules: '<local>',
    })
  })

  it('手动模式但地址为空时回退跟随系统（不把无规则固定代理交给 Chromium）', async () => {
    const mode = await applyNetworkProxy({ proxyMode: 'manual', proxyUrl: '' })
    expect(mode).toBe('system')
    expect(setProxy).toHaveBeenCalledWith({ mode: 'system' })
  })

  it('相同配置重复调用不重复 setProxy（配置签名去重）', async () => {
    await applyNetworkProxy({ proxyMode: 'manual', proxyUrl: 'http://a:1' })
    await applyNetworkProxy({ proxyMode: 'manual', proxyUrl: 'http://a:1' })
    expect(setProxy).toHaveBeenCalledTimes(1)

    // 配置变化才重新应用
    await applyNetworkProxy({ proxyMode: 'manual', proxyUrl: 'http://b:2' })
    expect(setProxy).toHaveBeenCalledTimes(2)
  })

  it('setProxy 失败只告警不抛出，且下次仍会重试应用', async () => {
    setProxy.mockRejectedValueOnce(new Error('proxy unavailable'))
    await expect(
      applyNetworkProxy({ proxyMode: 'manual', proxyUrl: 'http://a:1' }),
    ).resolves.toBe('manual')
    // 失败未记入签名：再次保存相同配置仍会尝试
    await applyNetworkProxy({ proxyMode: 'manual', proxyUrl: 'http://a:1' })
    expect(setProxy).toHaveBeenCalledTimes(2)
  })
})
