// @vitest-environment jsdom
import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import CrossLibraryOverview from '../src/renderer/src/components/CrossLibraryOverview.vue'
import { defaultSettings, state } from '../src/renderer/src/store/appStore'
import { setupComponentTest, settle } from './helpers/componentTest'

/**
 * 跨库重复组成员出口（F16）：
 * - 「定位」：切到成员所在库并打开模型详情；
 * - 「到该库处理」：切库后按该库同哈希份数分流——多份开启重复筛选（交既有
 *   批量删除链路），仅一份时筛选无内容可显示，改为打开详情并提示；
 * - 成员在当前库时不触发切库；总览滞后导致成员不存在时只提示不打开详情。
 * 本页始终不执行删除：确认层与移入回收站语义由既有删除链路承担。
 */

setupComponentTest()

const ROOT_A = 'D:\\lib-a'
const ROOT_B = 'D:\\lib-b'
const HASH = 'a'.repeat(64)

/** 构造重复组成员（absPath 即渲染层模型 id） */
function member(root, library, relPath) {
  return {
    root,
    rootKey: root.toLowerCase(),
    library,
    absPath: `${root}\\${relPath.replace(/\//g, '\\')}`,
    relPath,
    name: relPath.split('/').pop(),
    size: 100,
  }
}

/** 跨库总览载荷：单个重复组，成员分属两个库 */
function overviewPayload() {
  return {
    overview: {
      totals: {
        libraries: 2,
        availableLibraries: 2,
        models: 2,
        knownBytes: 200,
        hashedModels: 2,
        crossGroups: 1,
        redundantCopies: 1,
        wastedBytes: 100,
        unknownSizeGroups: 0,
      },
      libraries: [],
      crossLibraryGroups: [
        {
          hash: HASH,
          sizeBytes: 100,
          sizeKnown: true,
          copies: 2,
          libraries: 2,
          redundantCopies: 1,
          wastedBytes: 100,
          members: [
            member(ROOT_A, '库A', 'a.safetensors'),
            member(ROOT_B, '库B', 'b.safetensors'),
          ],
        },
      ],
    },
    warnings: [],
  }
}

/** 挂载总览并等待汇总数据落定 */
async function mountOverview() {
  window.api.models.crossLibraryOverview.mockResolvedValue(overviewPayload())
  const wrapper = mount(CrossLibraryOverview)
  await settle()
  return wrapper
}

/** 目标库秒开响应（cached 路径，避免落到扫描链路；autoScan 关闭免后台校验） */
function mockOpenLibrary(root, models) {
  window.api.models.openLibrary.mockResolvedValue({
    cached: true,
    models,
    root,
    settings: { ...defaultSettings(), autoScan: false },
  })
}

/** 取第 i 个成员的两个出口按钮（定位 / 到该库处理） */
function memberButtons(wrapper, i) {
  const all = wrapper.findAll('.ov-act')
  return { locate: all[i * 2], review: all[i * 2 + 1] }
}

describe('跨库重复组成员出口（F16）', () => {
  it('定位：切到成员所在库并打开该模型详情', async () => {
    state.folder = ROOT_A
    state.statsOpen = true
    const target = member(ROOT_B, '库B', 'b.safetensors')
    mockOpenLibrary(ROOT_B, [
      { id: target.absPath, name: 'b.safetensors', hash: HASH },
    ])
    const wrapper = await mountOverview()
    await memberButtons(wrapper, 1).locate.trigger('click')
    await settle()
    expect(window.api.models.openLibrary).toHaveBeenCalledWith(ROOT_B)
    expect(state.folder).toBe(ROOT_B)
    expect(state.selectedId).toBe(target.absPath)
    expect(state.statsOpen).toBe(false)
    wrapper.unmount()
  })

  it('定位：成员在当前库时不触发切库，直接打开详情', async () => {
    state.folder = ROOT_A
    state.statsOpen = true
    const target = member(ROOT_A, '库A', 'a.safetensors')
    state.models = [{ id: target.absPath, name: 'a.safetensors', hash: HASH }]
    const wrapper = await mountOverview()
    await memberButtons(wrapper, 0).locate.trigger('click')
    await settle()
    expect(window.api.models.openLibrary).not.toHaveBeenCalled()
    expect(state.selectedId).toBe(target.absPath)
    expect(state.statsOpen).toBe(false)
    wrapper.unmount()
  })

  it('到该库处理：目标库同哈希多份时开启重复筛选，不打开详情', async () => {
    state.folder = ROOT_A
    state.statsOpen = true
    const target = member(ROOT_B, '库B', 'b.safetensors')
    mockOpenLibrary(ROOT_B, [
      { id: target.absPath, name: 'b.safetensors', hash: HASH },
      {
        id: `${ROOT_B}\\b-copy.safetensors`,
        name: 'b-copy.safetensors',
        hash: HASH,
      },
    ])
    const wrapper = await mountOverview()
    await memberButtons(wrapper, 1).review.trigger('click')
    await settle()
    expect(state.folder).toBe(ROOT_B)
    expect(state.showDuplicatesOnly).toBe(true)
    expect(state.selectedId).toBeNull()
    expect(state.statsOpen).toBe(false)
    wrapper.unmount()
  })

  it('到该库处理：目标库仅此一份时改为打开详情并提示', async () => {
    state.folder = ROOT_A
    state.statsOpen = true
    const target = member(ROOT_B, '库B', 'b.safetensors')
    mockOpenLibrary(ROOT_B, [
      { id: target.absPath, name: 'b.safetensors', hash: HASH },
    ])
    const wrapper = await mountOverview()
    await memberButtons(wrapper, 1).review.trigger('click')
    await settle()
    expect(state.showDuplicatesOnly).toBe(false)
    expect(state.selectedId).toBe(target.absPath)
    expect(
      state.toasts.some(
        (t) => t.type === 'info' && t.text.includes('仅此一份'),
      ),
    ).toBe(true)
    wrapper.unmount()
  })

  it('总览滞后：目标库找不到成员时只提示，不打开详情', async () => {
    state.folder = ROOT_A
    state.statsOpen = true
    mockOpenLibrary(ROOT_B, [])
    const wrapper = await mountOverview()
    await memberButtons(wrapper, 1).locate.trigger('click')
    await settle()
    expect(state.folder).toBe(ROOT_B)
    expect(state.selectedId).toBeNull()
    expect(
      state.toasts.some((t) => t.type === 'warn' && t.text.includes('未找到')),
    ).toBe(true)
    wrapper.unmount()
  })
})
