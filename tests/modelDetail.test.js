// @vitest-environment jsdom
import { describe, it, expect, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import ModelDetail from '../src/renderer/src/components/ModelDetail.vue'
// O13：宿主的五个面板为 defineAsyncComponent——测试文件静态导入使模块
// 注册表预热，挂载时的动态导入命中缓存后在微任务内即解析，flushPromises
// 即可等待挂载（冷加载需多个宏任务轮次，时间敏感断言会竞态）
import '../src/renderer/src/components/detail/AutoInfoPanel.vue'
import '../src/renderer/src/components/detail/CivitaiPanel.vue'
import '../src/renderer/src/components/detail/CompatibilityPanel.vue'
import '../src/renderer/src/components/detail/CoverPanel.vue'
import '../src/renderer/src/components/detail/MetaForm.vue'
import {
  acceptConfirm,
  openAdjacentDetail,
  openDetail,
  rejectConfirm,
  replaceModels,
  state,
} from '../src/renderer/src/store/appStore'
import { setupComponentTest, settle } from './helpers/componentTest'

/**
 * ModelDetail 组件测试（OPT-21）：
 * 表单脏数据保护（C8）涉及用户标注防丢失——覆盖填充基线、脏检测同步、
 * 参数校验（范围/区间）、保存落账、同模型引用替换时保留编辑、
 * ESC 关闭前确认，以及收藏/NSFW/评分/复制触发词的 store 接线。
 */

setupComponentTest()

/** 构造最小模型对象（字段与扫描装饰结果对齐） */
function makeDetailModel(id, overrides = {}) {
  return {
    id,
    name: id,
    type: 'checkpoint',
    size: 2000000,
    mtimeMs: 1000,
    ext: '.safetensors',
    folder: 'D:\\models',
    relDir: 'Checkpoints',
    alias: '',
    note: '',
    subCategory: '',
    triggerWords: '',
    tags: [],
    favorite: false,
    nsfw: false,
    rating: 0,
    cover: '',
    coverUrl: '',
    covers: [],
    noteSource: '',
    autoInfo: null,
    params: null,
    ...overrides,
  }
}

/** 选中模型并返回（selectedModel 由此派生，挂载即触发表单填充） */
function selectModel(overrides = {}) {
  const m = makeDetailModel('m1', overrides)
  // 经 replaceModels 包 shallowReactive（与生产约定一致）：
  // 元素级整体替换（如标签保存）才具备响应性
  replaceModels([m])
  state.selectedId = m.id
  return m
}

/**
 * 挂载详情页：整体 UI 位于 <Teleport to="body">，VTU 的 wrapper.find 触达
 * 传送后节点——以 Teleport 桩令其内联渲染（查询仍走组件树）。
 * O13：五个面板为 defineAsyncComponent，挂载后等待动态模块解析与
 * 子组件挂载完成再返回（两级 flush：模块加载 + 渲染提交）。
 */
async function mountDetail() {
  const wrapper = mount(ModelDetail, { global: { stubs: { Teleport: true } } })
  await flushPromises()
  await flushPromises()
  return wrapper
}

/** 保存按钮（表单操作区主按钮） */
function saveBtn(wrapper) {
  return wrapper.find('.form-actions .btn-primary')
}

describe('ModelDetail 表单填充与脏检测（C8）', () => {
  it('挂载后按模型填充表单，初始非脏', async () => {
    selectModel({
      alias: '我的大模型',
      note: '备注内容',
      params: {
        steps: 28,
        cfgMin: 4,
        cfgMax: 8,
        sampler: 'euler',
        scheduler: 'karras',
        precision: 'FP16',
        resMin: 512,
        resMax: 1024,
      },
    })
    const wrapper = await mountDetail()
    await flushPromises()
    // 数值字段按 params 填充（输入框 min/max 与 PARAM_LIMITS 同源，可定位）
    expect(wrapper.find('input[min="1"][max="200"]').element.value).toBe('28')
    const cfgInputs = wrapper.findAll('.range-inputs input')
    expect(cfgInputs[0].element.value).toBe('4')
    expect(cfgInputs[1].element.value).toBe('8')
    expect(wrapper.find('input[maxlength="100"]').element.value).toBe(
      '我的大模型',
    )
    expect(wrapper.find('.note-input').element.value).toBe('备注内容')
    // 脏基线建立：detailDirty 为 false
    expect(state.detailDirty).toBe(false)
    wrapper.unmount()
  })

  it('分类标签只读展示：大模型自动标注为基底模型，不可点击更改', async () => {
    selectModel({ type: 'checkpoint', subCategory: 'base' })
    const wrapper = await mountDetail()
    await flushPromises()
    const locked = wrapper.findAll('.subcat-chip.locked')
    expect(locked).toHaveLength(1)
    expect(locked[0].text()).toBe('基底模型')
    // 点击不产生任何表单修改（只读展示，无点击处理器）
    await locked[0].trigger('click')
    expect(state.detailDirty).toBe(false)
    wrapper.unmount()
  })

  it('分类标签只读展示：未分配时显示自动匹配提示', async () => {
    selectModel({ type: 'lora', subCategory: '' })
    const wrapper = await mountDetail()
    await flushPromises()
    expect(wrapper.findAll('.subcat-chip')).toHaveLength(0)
    expect(wrapper.text()).toContain('未分配')
    wrapper.unmount()
  })

  it('修改任一字段即置脏（state.detailDirty 同步，供切换前确认）', async () => {
    selectModel()
    const wrapper = await mountDetail()
    await flushPromises()
    await wrapper.find('input[maxlength="100"]').setValue('新备注名')
    expect(state.detailDirty).toBe(true)
    wrapper.unmount()
  })

  it('同一模型引用替换（收藏/缩略图补齐）且表单有编辑时保留编辑不重填', async () => {
    const m = selectModel({ alias: '原值' })
    const wrapper = await mountDetail()
    await flushPromises()
    const aliasInput = wrapper.find('input[maxlength="100"]')
    await aliasInput.setValue('我的修改')
    expect(state.detailDirty).toBe(true)
    // 服务端推送同 id 新引用（如 toggleFavorite 后 applyMetaFlags）
    state.models = [{ ...m, alias: '服务端新值', favorite: true }]
    await flushPromises()
    // 编辑被保留，未被静默覆盖
    expect(aliasInput.element.value).toBe('我的修改')
    wrapper.unmount()
  })
})

describe('ModelDetail 参数校验与保存', () => {
  it('采样步数超范围：toast 错误且不调用保存 IPC', async () => {
    selectModel()
    const wrapper = await mountDetail()
    await flushPromises()
    await wrapper.find('input[min="1"][max="200"]').setValue('999')
    await saveBtn(wrapper).trigger('click')
    expect(
      state.toasts.some(
        (t) => t.text.includes('采样步数') && t.text.includes('超出合理范围'),
      ),
    ).toBe(true)
    expect(window.api.models.saveModelData).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('CFG 最小值大于最大值：toast 错误且不调用保存 IPC', async () => {
    selectModel()
    const wrapper = await mountDetail()
    await flushPromises()
    const cfgInputs = wrapper.findAll('.range-inputs input')
    await cfgInputs[0].setValue('8')
    await cfgInputs[1].setValue('4')
    await saveBtn(wrapper).trigger('click')
    expect(
      state.toasts.some((t) => t.text === 'CFG 最小值不能大于最大值'),
    ).toBe(true)
    expect(window.api.models.saveModelData).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('分辨率最小值大于最大值：toast 错误且不调用保存 IPC', async () => {
    selectModel()
    const wrapper = await mountDetail()
    await flushPromises()
    const resInputs = wrapper.findAll('.form-grid input[min="16"]')
    await resInputs[0].setValue('2048')
    await resInputs[1].setValue('512')
    await saveBtn(wrapper).trigger('click')
    expect(
      state.toasts.some((t) => t.text === '最小分辨率不能大于最大分辨率'),
    ).toBe(true)
    expect(window.api.models.saveModelData).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('保存成功：载荷完整、本地列表更新、脏标记清除', async () => {
    selectModel({ type: 'lora', triggerWords: '1girl, solo' })
    window.api.models.saveModelData.mockResolvedValue({
      meta: {
        alias: '新备注名',
        note: '',
        params: {
          steps: null,
          cfgMin: null,
          cfgMax: null,
          sampler: '',
          scheduler: '',
          precision: '',
          resMin: null,
          resMax: null,
        },
        subCategory: '',
        triggerWords: '1girl, solo',
      },
    })
    const wrapper = await mountDetail()
    await flushPromises()
    await wrapper.find('input[maxlength="100"]').setValue('新备注名')
    await saveBtn(wrapper).trigger('click')
    await settle()
    // 载荷：LoRA 携带触发词，分类标签不再由详情页提交（自动分配）；非数值参数为空值
    expect(window.api.models.saveModelData).toHaveBeenCalledWith({
      id: 'm1',
      alias: '新备注名',
      params: {
        steps: null,
        cfgMin: null,
        cfgMax: null,
        sampler: '',
        scheduler: '',
        precision: '',
        resMin: null,
        resMax: null,
      },
      note: '',
      triggerWords: '1girl, solo',
    })
    // store 已用响应 meta 更新本地列表，脏基线刷新
    expect(state.models[0].alias).toBe('新备注名')
    expect(state.detailDirty).toBe(false)
    expect(state.toasts.some((t) => t.text === '参数已保存')).toBe(true)
    wrapper.unmount()
  })

  it('保存 IPC reject：toast 错误且保持脏状态可重试', async () => {
    selectModel()
    window.api.models.saveModelData.mockRejectedValue(new Error('磁盘错误'))
    const wrapper = await mountDetail()
    await flushPromises()
    await wrapper.find('input[maxlength="100"]').setValue('x')
    await saveBtn(wrapper).trigger('click')
    await settle()
    expect(state.toasts.some((t) => t.text.includes('保存失败'))).toBe(true)
    expect(state.detailDirty).toBe(true)
    wrapper.unmount()
  })
})

describe('ModelDetail 关闭保护与快捷操作', () => {
  it('ESC 关闭详情（非脏时直接关闭）', async () => {
    selectModel()
    const wrapper = await mountDetail()
    await flushPromises()
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
    await flushPromises()
    expect(state.selectedId).toBeNull()
    wrapper.unmount()
  })

  it('ESC 且有未保存修改：先确认，取消则保持打开', async () => {
    selectModel()
    const wrapper = await mountDetail()
    await flushPromises()
    await wrapper.find('input[maxlength="100"]').setValue('未保存')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
    await flushPromises()
    expect(state.confirm.visible).toBe(true)
    rejectConfirm()
    await flushPromises()
    expect(state.selectedId).toBe('m1')
    wrapper.unmount()
  })

  it('ESC 确认后关闭详情', async () => {
    selectModel()
    const wrapper = await mountDetail()
    await flushPromises()
    await wrapper.find('input[maxlength="100"]').setValue('未保存')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
    await flushPromises()
    acceptConfirm()
    await flushPromises()
    expect(state.selectedId).toBeNull()
    wrapper.unmount()
  })

  it('ESC 确认关闭后 detailDirty 同步清除，下次打开不再误弹确认（FIX-9）', async () => {
    selectModel()
    const wrapper = await mountDetail()
    await flushPromises()
    await wrapper.find('input[maxlength="100"]').setValue('未保存')
    expect(state.detailDirty).toBe(true)
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
    await flushPromises()
    acceptConfirm()
    await flushPromises()
    expect(state.selectedId).toBeNull()
    // 关闭即清脏（MetaForm 已卸载、formDirty watcher 无人写回），
    // 而非残留到下一次打开时触发
    expect(state.detailDirty).toBe(false)
    // 幽灵确认框症状断言：下一次打开其他模型静默完成，不弹「放弃修改」确认
    replaceModels([makeDetailModel('m1'), makeDetailModel('m2')])
    await openDetail('m2')
    await flushPromises()
    expect(state.confirm.visible).toBe(false)
    expect(state.selectedId).toBe('m2')
    wrapper.unmount()
  })

  it('收藏/NSFW/评分按钮经 setMetaFlags 落账', async () => {
    selectModel()
    // 主进程返回更新后的完整 meta（applyMetaFlags 按整包应用）
    window.api.models.setMetaFlags.mockImplementation((payload) => {
      const m = state.models[0]
      return Promise.resolve({ meta: { ...m, ...payload } })
    })
    const wrapper = await mountDetail()
    await flushPromises()
    await wrapper.find('.fav-toggle').trigger('click')
    await settle()
    expect(window.api.models.setMetaFlags).toHaveBeenCalledWith({
      id: 'm1',
      favorite: true,
    })
    await wrapper.find('.nsfw-toggle').trigger('click')
    await settle()
    expect(window.api.models.setMetaFlags).toHaveBeenCalledWith({
      id: 'm1',
      nsfw: true,
    })
    // 点击第 3 颗星 → 评分 3
    await wrapper.findAll('.star')[2].trigger('click')
    await settle()
    expect(window.api.models.setMetaFlags).toHaveBeenCalledWith({
      id: 'm1',
      rating: 3,
    })
    wrapper.unmount()
  })

  it('LoRA 触发词一键复制到剪贴板', async () => {
    selectModel({ type: 'lora', triggerWords: '1girl, solo' })
    const writeText = vi.fn(() => Promise.resolve())
    Object.defineProperty(navigator, 'clipboard', {
      value: { writeText },
      configurable: true,
    })
    const wrapper = await mountDetail()
    await flushPromises()
    await wrapper.find('.trigger-row .btn').trigger('click')
    await settle()
    expect(writeText).toHaveBeenCalledWith('1girl, solo')
    wrapper.unmount()
  })
})

describe('焦点管理与健康警示（O10/F6）', () => {
  it('打开详情焦点移入面板，关闭后归还触发元素（键盘用户不丢焦点）', async () => {
    // 组件常驻挂载（与真实应用一致）：先挂载（无选中），焦点 watch 在
    // 此后的 null→model 转变中触发——其他用例「先选中后挂载」路径下
    // 挂载时 selectedModel 已有值，watch 不会触发
    const wrapper = await mountDetail()
    // jsdom 限制：未连入 document 的元素 focus() 不生效，须真实挂载
    document.body.appendChild(wrapper.element)
    await flushPromises()

    // 模拟触发元素：打开详情前获得焦点的卡片
    const trigger = document.createElement('button')
    document.body.appendChild(trigger)
    trigger.focus()
    expect(document.activeElement).toBe(trigger)

    selectModel()
    await flushPromises()
    await settle()
    // 打开后：焦点移入面板容器
    const panel = wrapper.find('.detail-panel')
    expect(document.activeElement).toBe(panel.element)

    state.selectedId = null
    await flushPromises()
    await settle()
    // 关闭后：焦点归还触发元素
    expect(document.activeElement).toBe(trigger)
    trigger.remove()
    wrapper.element.remove()
    wrapper.unmount()
  })

  it('suspect 模型显示损坏警示条，健康模型不显示（F6）', async () => {
    selectModel({ suspect: true })
    const wrapper = await mountDetail()
    await flushPromises()
    expect(wrapper.find('.suspect-warn').exists()).toBe(true)
    wrapper.unmount()

    state.selectedId = null
    selectModel({ suspect: false })
    const wrapper2 = await mountDetail()
    await flushPromises()
    expect(wrapper2.find('.suspect-warn').exists()).toBe(false)
    wrapper2.unmount()
  })
})

describe('ModelDetail 自由标签编辑器（F-5）', () => {
  it('回车添加标签：以全量列表提交 IPC，成功后角标与列表同步', async () => {
    selectModel({ tags: ['基础'] })
    window.api.models.setModelTags = vi
      .fn()
      .mockResolvedValue({ meta: { tags: ['基础', '赛博朋克'] } })
    const wrapper = await mountDetail()
    await flushPromises()

    const input = wrapper.find('.tag-input')
    await input.setValue('赛博朋克')
    await input.trigger('keydown.enter')
    await flushPromises()

    expect(window.api.models.setModelTags).toHaveBeenCalledWith('m1', [
      '基础',
      '赛博朋克',
    ])
    // 成功后以最新元数据渲染标签胶囊
    const chips = wrapper.findAll('.tag-chip')
    expect(chips.length).toBe(2)
    wrapper.unmount()
  })

  it('点击 × 删除标签：以剩余列表提交', async () => {
    selectModel({ tags: ['基础', '赛博朋克'] })
    window.api.models.setModelTags = vi
      .fn()
      .mockResolvedValue({ meta: { tags: ['赛博朋克'] } })
    const wrapper = await mountDetail()
    await flushPromises()

    await wrapper.findAll('.tag-remove')[0].trigger('click')
    await flushPromises()

    expect(window.api.models.setModelTags).toHaveBeenCalledWith('m1', [
      '赛博朋克',
    ])
    wrapper.unmount()
  })
})

describe('ModelDetail 显示名（备注名）快速编辑', () => {
  it('打开编辑条预填备注名，回车提交 saveModelData 且详情保持打开', async () => {
    selectModel({ name: 'file-name', alias: '旧备注名' })
    window.api.models.saveModelData = vi
      .fn()
      .mockResolvedValue({ meta: { alias: '新备注名' } })
    const wrapper = await mountDetail()
    await flushPromises()

    const btn = wrapper.findAll('button').find((b) => b.text() === '备注名')
    expect(btn).toBeTruthy()
    await btn.trigger('click')
    await flushPromises()

    const input = wrapper.find('.rename-input')
    expect(input.exists()).toBe(true)
    expect(input.element.value).toBe('旧备注名')
    await input.setValue('新备注名')
    await input.trigger('keydown', { key: 'Enter' })
    await flushPromises()

    // 仅写元数据 alias，不发起任何文件改名/重扫 IPC
    expect(window.api.models.saveModelData).toHaveBeenCalledWith({
      id: 'm1',
      alias: '新备注名',
    })
    expect(window.api.models.renameModel).toBeUndefined()
    // 模型 id 不变：详情保持打开
    expect(state.selectedId).toBe('m1')
    expect(
      state.toasts.some((t) => t.text.includes('显示名已更新为「新备注名」')),
    ).toBe(true)
    wrapper.unmount()
  })

  it('留空提交清除备注名并提示恢复显示文件名', async () => {
    selectModel({ alias: '旧备注名' })
    window.api.models.saveModelData = vi
      .fn()
      .mockResolvedValue({ meta: { alias: '' } })
    const wrapper = await mountDetail()
    await flushPromises()

    const btn = wrapper.findAll('button').find((b) => b.text() === '备注名')
    await btn.trigger('click')
    await flushPromises()

    const input = wrapper.find('.rename-input')
    await input.setValue('   ')
    await input.trigger('keydown', { key: 'Enter' })
    await flushPromises()

    expect(window.api.models.saveModelData).toHaveBeenCalledWith({
      id: 'm1',
      alias: '',
    })
    expect(state.toasts.some((t) => t.text.includes('已清除显示名'))).toBe(true)
    wrapper.unmount()
  })

  it('禁用模型同样可编辑备注名（不涉及文件操作）', async () => {
    selectModel({ disabled: true })
    const wrapper = await mountDetail()
    await flushPromises()
    const btn = wrapper.findAll('button').find((b) => b.text() === '备注名')
    expect(btn.element.disabled).toBe(false)
    wrapper.unmount()
  })
})

describe('详情使用轨迹（F3）', () => {
  it('首次/切换打开记录一次并回填最近打开与次数', async () => {
    const now = Date.now()
    replaceModels([makeDetailModel('m1'), makeDetailModel('m2')])
    state.selectedId = null
    window.api.models.recordModelOpen.mockResolvedValueOnce({
      meta: { lastOpenedAt: now, openCount: 1 },
    })

    await openDetail('m1')
    await flushPromises()
    expect(window.api.models.recordModelOpen).toHaveBeenCalledWith('m1')
    expect(state.models[0]).toMatchObject({
      lastOpenedAt: now,
      openCount: 1,
    })
  })

  it('重复打开当前模型不重复计数', async () => {
    replaceModels([makeDetailModel('m1')])
    state.selectedId = 'm1'

    await openDetail('m1')
    await flushPromises()
    expect(window.api.models.recordModelOpen).not.toHaveBeenCalled()
  })

  it('详情展示使用摘要：从未打开 / 最近打开与次数', async () => {
    selectModel()
    const wrapper = await mountDetail()
    await flushPromises()
    expect(wrapper.find('.usage-info').text()).toBe('尚未打开')
    wrapper.unmount()

    const now = Date.now()
    replaceModels([makeDetailModel('m1', { lastOpenedAt: now, openCount: 3 })])
    state.selectedId = 'm1'
    const wrapper2 = await mountDetail()
    await flushPromises()
    expect(wrapper2.find('.usage-info').text()).toContain('最近打开')
    expect(wrapper2.find('.usage-info').text()).toContain('共 3 次')
    wrapper2.unmount()
  })
})

describe('详情页序列导航（FEA-01）', () => {
  /** 预置 3 个模型并打开首个详情 */
  function setupThree() {
    const models = [
      makeDetailModel('m1'),
      makeDetailModel('m2'),
      makeDetailModel('m3'),
    ]
    replaceModels(models)
    state.selectedId = 'm1'
    return models
  }

  it('openAdjacentDetail(1/-1) 在筛选结果内顺序跳转', async () => {
    setupThree()
    await openAdjacentDetail(1)
    expect(state.selectedId).toBe('m2')
    await openAdjacentDetail(1)
    expect(state.selectedId).toBe('m3')
    // 末端点：no-op（按钮同语义禁用）
    await openAdjacentDetail(1)
    expect(state.selectedId).toBe('m3')
    await openAdjacentDetail(-1)
    expect(state.selectedId).toBe('m2')
    await openAdjacentDetail(-1)
    expect(state.selectedId).toBe('m1')
    // 首端点：no-op
    await openAdjacentDetail(-1)
    expect(state.selectedId).toBe('m1')
  })

  it('当前模型不在筛选结果内时导航 no-op', async () => {
    setupThree()
    state.selectedId = 'not-in-list'
    await openAdjacentDetail(1)
    expect(state.selectedId).toBe('not-in-list')
  })

  it('跳转复用脏表单确认：确认后才切换（C8 复用，不复制确认逻辑）', async () => {
    setupThree()
    state.detailDirty = true
    const p = openAdjacentDetail(1)
    await Promise.resolve()
    expect(state.confirm.visible).toBe(true)
    expect(state.selectedId).toBe('m1') // 确认前不切换
    acceptConfirm()
    await p
    expect(state.selectedId).toBe('m2')
  })

  it('详情头部渲染 ‹ 位置 › 导航组：端点按钮禁用，点击切换（FEA-01）', async () => {
    setupThree()
    const wrapper = await mountDetail()
    await flushPromises()
    const nav = wrapper.find('.detail-nav')
    expect(nav.exists()).toBe(true)
    expect(wrapper.find('.detail-nav-pos').text()).toBe('1 / 3')
    // 首个：无上一个（禁用），可下一个
    expect(nav.findAll('button')[0].element.disabled).toBe(true)
    expect(nav.findAll('button')[1].element.disabled).toBe(false)
    await nav.findAll('button')[1].trigger('click')
    await flushPromises()
    expect(state.selectedId).toBe('m2')
    expect(wrapper.find('.detail-nav-pos').text()).toBe('2 / 3')
    // 切换后重新取按钮引用：prev 已可用
    expect(
      wrapper.find('.detail-nav').findAll('button')[0].element.disabled,
    ).toBe(false)
    wrapper.unmount()
  })

  it('单模型（total=1）不渲染导航组', async () => {
    selectModel()
    const wrapper = await mountDetail()
    await flushPromises()
    expect(wrapper.find('.detail-nav').exists()).toBe(false)
    wrapper.unmount()
  })
})
