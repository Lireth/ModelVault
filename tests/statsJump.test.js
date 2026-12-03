// @vitest-environment jsdom
import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import StatsBaseBreakdown from '../src/renderer/src/components/stats/StatsBaseBreakdown.vue'
import StatsCoverage from '../src/renderer/src/components/stats/StatsCoverage.vue'
import StatsDuplicates from '../src/renderer/src/components/stats/StatsDuplicates.vue'
import StatsExtBreakdown from '../src/renderer/src/components/stats/StatsExtBreakdown.vue'
import StatsTypeBreakdown from '../src/renderer/src/components/stats/StatsTypeBreakdown.vue'
import { state } from '../src/renderer/src/store/appStore'
import { setupComponentTest } from './helpers/componentTest'

/**
 * 统计页出口（F16）：统计行点击 → 套用筛选并关闭统计页，让「可释放 X GB /
 * Y 个缺封面」从数字变成可处理的清单。
 * 组件均为纯展示（props 下发），本文件验证点击后的 store 落点与只读行例外。
 */

setupComponentTest()

describe('统计行跳转筛选（F16）', () => {
  it('分类占比行：套用主分类并清空子分类，关闭统计页', async () => {
    state.statsOpen = true
    state.subFilter = 'role'
    const wrapper = mount(StatsTypeBreakdown, {
      props: {
        rows: [
          {
            key: 'lora',
            label: 'LoRA',
            color: 'var(--type-lora)',
            count: 3,
            bytes: 100,
            pct: 60,
          },
        ],
        totalBytes: 100,
      },
    })
    await wrapper.find('.stats-row-btn').trigger('click')
    expect(state.typeFilter).toBe('lora')
    // 残留子分类会把结果筛空：切换主分类时一并清空
    expect(state.subFilter).toBe('')
    expect(state.statsOpen).toBe(false)
    wrapper.unmount()
  })

  it('格式分布行：套用 ext: 搜索语法', async () => {
    state.statsOpen = true
    const wrapper = mount(StatsExtBreakdown, {
      props: {
        rows: [
          {
            ext: 'safetensors',
            count: 2,
            bytes: 10,
            color: 'var(--accent)',
            pct: 100,
          },
        ],
        totalBytes: 10,
      },
    })
    await wrapper.find('.stats-row-btn').trigger('click')
    expect(state.search).toBe('ext:safetensors')
    expect(state.statsOpen).toBe(false)
    wrapper.unmount()
  })

  it('基底分布行：套用基底家族筛选', async () => {
    state.statsOpen = true
    const wrapper = mount(StatsBaseBreakdown, {
      props: {
        data: {
          total: 1,
          rows: [{ key: 'sdxl', label: 'SDXL', count: 1, bytes: 10, pct: 100 }],
        },
      },
    })
    await wrapper.find('.stats-row-btn').trigger('click')
    expect(state.baseFilter).toBe('sdxl')
    expect(state.statsOpen).toBe(false)
    wrapper.unmount()
  })

  it('标注覆盖率：备注/参数/封面行套用「缺失」语法，备注名行只读', async () => {
    state.statsOpen = true
    const wrapper = mount(StatsCoverage, {
      props: {
        rows: [
          { key: 'note', label: '有备注', value: 1 },
          { key: 'alias', label: '有备注名', value: 1 },
          { key: 'params', label: '有推荐参数', value: 1 },
          { key: 'cover', label: '有封面', value: 1 },
        ],
        total: 4,
      },
    })
    const rows = wrapper.findAll('.stats-row-btn')
    expect(rows).toHaveLength(4)
    // 备注名无对应筛选语法：禁用，且程序化点击也不得改变筛选或关闭统计页
    expect(rows[1].attributes('disabled')).toBeDefined()
    await rows[1].trigger('click')
    expect(state.search).toBe('')
    expect(state.statsOpen).toBe(true)
    await rows[0].trigger('click')
    expect(state.search).toBe('note:no')
    expect(state.statsOpen).toBe(false)
    wrapper.unmount()
  })

  it('重复占用：查看重复项开启重复筛选并关闭统计页', async () => {
    state.statsOpen = true
    const wrapper = mount(StatsDuplicates, {
      props: {
        dup: { groups: 2, redundant: 3, wastedPct: 20 },
        wastedBytes: 1024,
      },
    })
    await wrapper.find('.dup-jump').trigger('click')
    expect(state.showDuplicatesOnly).toBe(true)
    expect(state.statsOpen).toBe(false)
    wrapper.unmount()
  })
})
