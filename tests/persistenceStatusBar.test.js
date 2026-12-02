// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount } from '@vue/test-utils'
import PersistenceStatusBar from '../src/renderer/src/components/PersistenceStatusBar.vue'

/**
 * 持久化状态浮条组件测试（O16 持久化状态中心）：
 * - 空闲状态不渲染且零定时器（常驻轮询会与假定时器测试互扰，恢复检测
 *   的轮询仅在异常态运行）；
 * - 落盘失败事件（onStoreError）触发即时刷新，按需显示与文案分级；
 * - 关闭后同状态不再出现，状态签名变化后重新出现；
 * - 异常态的轮询观察到恢复后自动隐藏并停止定时器。
 */

/** 构造主进程持久化状态快照（形状与 getStorePersistenceStatus 一致） */
function makeStatus(overrides = {}) {
  return {
    dirtyKeys: 0,
    journalEntries: 0,
    loadUnavailable: false,
    saveRetryFailures: 0,
    retryPaused: false,
    diskFull: false,
    journalQuarantined: 0,
    lastErrorAt: 0,
    lastErrorMessage: '',
    ...overrides,
  }
}

/** @type {(status: any) => void} */
let setStatus
let fireStoreError

/** 假定时器环境下的挂载：初始刷新随 0ms 推进落定 */
async function mountBar() {
  let current = makeStatus()
  setStatus = (next) => {
    current = next
  }
  window.api = {
    models: {
      persistenceStatus: vi.fn(() => Promise.resolve(current)),
      onStoreError: vi.fn((cb) => {
        fireStoreError = () => cb({ message: 'x' })
        return () => {}
      }),
    },
  }
  const wrapper = mount(PersistenceStatusBar)
  await vi.advanceTimersByTimeAsync(0)
  return wrapper
}

beforeEach(() => {
  fireStoreError = null
  vi.useFakeTimers()
})

afterEach(() => {
  vi.useRealTimers()
  document.body.innerHTML = ''
})

describe('PersistenceStatusBar', () => {
  it('空闲状态不渲染且零定时器', async () => {
    const wrapper = await mountBar()
    expect(wrapper.find('.persist-bar').exists()).toBe(false)
    expect(vi.getTimerCount()).toBe(0)
    wrapper.unmount()
  })

  it('落盘失败事件发现待落盘状态：warn 分级展示，关闭后同状态不再出现', async () => {
    const wrapper = await mountBar()
    // 异常态经事件发现（与真实落盘失败路径一致），轮询随之启动
    setStatus(makeStatus({ dirtyKeys: 3, journalEntries: 12 }))
    fireStoreError()
    await vi.advanceTimersByTimeAsync(0)

    const bar = wrapper.find('.persist-bar')
    expect(bar.exists()).toBe(true)
    expect(bar.classes()).toContain('persist-warn')
    expect(bar.text()).toContain('3 处修改尚未写入模型库快照')
    expect(bar.text()).toContain('另有 12 条已入增量日志')
    expect(vi.getTimerCount()).toBe(1)

    // 关闭：同签名状态不再出现
    await bar.find('.pb-btn').trigger('click')
    expect(wrapper.find('.persist-bar').exists()).toBe(false)

    // 状态变化（脏键收敛）→ 签名变化 → 轮询刷新后重新出现
    setStatus(makeStatus({ dirtyKeys: 1, journalEntries: 12 }))
    await vi.advanceTimersByTimeAsync(2000)
    expect(wrapper.find('.persist-bar').exists()).toBe(true)
    wrapper.unmount()
  })

  it('写入保护与重试暂停以 danger 分级展示', async () => {
    const wrapper = await mountBar()
    setStatus(makeStatus({ loadUnavailable: true }))
    fireStoreError()
    await vi.advanceTimersByTimeAsync(0)
    expect(wrapper.find('.persist-bar').classes()).toContain('persist-danger')
    expect(wrapper.find('.pb-summary').text()).toContain('写入保护')

    setStatus(
      makeStatus({ saveRetryFailures: 7, retryPaused: true, dirtyKeys: 2 }),
    )
    await vi.advanceTimersByTimeAsync(2000)
    expect(wrapper.find('.pb-summary').text()).toContain('自动重试已暂停')
    wrapper.unmount()
  })

  it('轮询观察到恢复后隐藏并停止定时器', async () => {
    const wrapper = await mountBar()
    setStatus(makeStatus({ dirtyKeys: 5 }))
    fireStoreError()
    await vi.advanceTimersByTimeAsync(0)
    expect(wrapper.find('.persist-bar').exists()).toBe(true)
    expect(vi.getTimerCount()).toBe(1)

    setStatus(makeStatus())
    await vi.advanceTimersByTimeAsync(2000)
    expect(wrapper.find('.persist-bar').exists()).toBe(false)
    expect(vi.getTimerCount()).toBe(0)
    wrapper.unmount()
  })

  it('磁盘空间不足（O2）以 danger 分级展示可执行提示', async () => {
    const wrapper = await mountBar()
    setStatus(makeStatus({ diskFull: true, dirtyKeys: 2 }))
    fireStoreError()
    await vi.advanceTimersByTimeAsync(0)

    const bar = wrapper.find('.persist-bar')
    expect(bar.classes()).toContain('persist-danger')
    expect(bar.text()).toContain('磁盘空间不足')
    expect(bar.text()).toContain('释放磁盘空间')
    wrapper.unmount()
  })

  it('增量日志损坏（O1）提供一键修复，修复成功后状态收敛并隐藏', async () => {
    const wrapper = await mountBar()
    const repairMetaStore = vi.fn(async () => {
      setStatus(makeStatus())
      return { repaired: true, clearedBatches: 1 }
    })
    window.api.models.repairMetaStore = repairMetaStore

    setStatus(makeStatus({ journalQuarantined: 1 }))
    fireStoreError()
    await vi.advanceTimersByTimeAsync(0)

    const bar = wrapper.find('.persist-bar')
    expect(bar.classes()).toContain('persist-danger')
    expect(bar.text()).toContain('1 个增量日志批次损坏')

    const repairBtn = bar.findAll('.pb-btn').find((b) => b.text() === '修复')
    expect(repairBtn).toBeTruthy()
    await repairBtn.trigger('click')
    await vi.advanceTimersByTimeAsync(0)
    await vi.advanceTimersByTimeAsync(0)

    expect(repairMetaStore).toHaveBeenCalledTimes(1)
    expect(wrapper.find('.persist-bar').exists()).toBe(false)
    wrapper.unmount()
  })
})
