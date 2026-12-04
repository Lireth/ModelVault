import { describe, it, expect, beforeEach } from 'vitest'
import {
  makeApiMock,
  resetStoreTestState,
  makeModel,
} from './helpers/storeTest'
import { MAX_BATCH_META_IDS } from '../src/shared/app-enums'
import {
  acceptConfirm,
  batchApplyTriggers,
  batchCivitaiIdentify,
  batchCivitaiImages,
  batchDeleteModels,
  batchFavorite,
  batchToggleDisabled,
  batchAssignCivitaiTags,
  batchOrganizeByTags,
  effectiveFavorite,
  rejectConfirm,
  requestBatchCancel,
  state,
  toggleFavorite,
} from '../src/renderer/src/store/appStore'

/**
 * appStoreBatch.test.js（ENG-1 自 appStore.test.js 按域拆分，用例内容保持原样）
 */

let api

beforeEach(() => {
  api = makeApiMock()
  resetStoreTestState(api)
})

describe('快速连点竞态（A5）', () => {
  it('双击收藏：第二次读到第一次落定的状态，IPC 依次收到相反目标值（不丢翻）', async () => {
    state.models = [makeModel('m1', { favorite: false })]
    const sentPayloads = []
    let releaseFirst = () => {}
    api.models.setMetaFlags.mockImplementationOnce((payload) => {
      sentPayloads.push(payload)
      // 第一次调用挂起：模拟 IPC 在途窗口
      return new Promise((resolve) => {
        releaseFirst = () =>
          resolve({ meta: { favorite: true, nsfw: false, rating: 0 } })
      })
    })
    api.models.setMetaFlags.mockImplementationOnce((payload) => {
      sentPayloads.push(payload)
      return Promise.resolve({
        meta: { favorite: payload.favorite, nsfw: false, rating: 0 },
      })
    })

    const first = toggleFavorite('m1') // 不 await：构造连点场景
    const second = toggleFavorite('m1')
    releaseFirst()
    await Promise.all([first, second])

    // 串行化后：第一次读旧值 false -> true；第二次读新值 true -> false
    expect(sentPayloads).toEqual([
      { id: 'm1', favorite: true },
      { id: 'm1', favorite: false },
    ])
    // 净效果翻两次，回到 false（未串行化时两次都发 true，第二次点击看起来失效）；
    // P1-1：串行链的「读前值」经标注覆盖层（toggleFavorite 内 effectiveFavorite）
    expect(effectiveFavorite(state.models[0])).toBe(false)
  })

  it('前一次失败不阻塞后续操作：报错后再次点击仍正常生效', async () => {
    state.models = [makeModel('m1', { favorite: false })]
    api.models.setMetaFlags.mockRejectedValueOnce(new Error('IPC 断开'))
    api.models.setMetaFlags.mockResolvedValueOnce({
      meta: { favorite: true, nsfw: false, rating: 0 },
    })

    const ok1 = await toggleFavorite('m1')
    expect(ok1).toBe(false)
    expect(state.toasts.some((t) => t.text.includes('收藏操作失败'))).toBe(true)
    const ok2 = await toggleFavorite('m1')
    expect(ok2).toBe(true)
    expect(effectiveFavorite(state.models[0])).toBe(true)
  })

  it('队列按模型粒度：不同模型的操作互不等待（m1 在途时 m2 立即可完成）', async () => {
    state.models = [makeModel('m1'), makeModel('m2')]
    let m1Started = false
    let releaseFirst = () => {}
    api.models.setMetaFlags.mockImplementation((payload) => {
      if (payload.id === 'm1') {
        m1Started = true
        return new Promise((resolve) => {
          releaseFirst = () =>
            resolve({ meta: { favorite: true, nsfw: false, rating: 0 } })
        })
      }
      return Promise.resolve({
        meta: { favorite: true, nsfw: false, rating: 0 },
      })
    })

    const p1 = toggleFavorite('m1')
    const p2 = toggleFavorite('m2')
    await expect(p2).resolves.toBe(true) // m2 未因 m1 在途而阻塞
    expect(m1Started).toBe(true)
    expect(effectiveFavorite(state.models[1])).toBe(true)
    releaseFirst()
    await expect(p1).resolves.toBe(true)
    expect(effectiveFavorite(state.models[0])).toBe(true)
  })
})

describe('批量操作单次状态合并（O2）', () => {
  it('批量收藏：全部成功时单趟同步全部标记并提示成功', async () => {
    state.models = [makeModel('a'), makeModel('b'), makeModel('c')]
    state.multiSelect.ids = ['a', 'b', 'c']
    api.models.setMetaFlagsBulk.mockResolvedValue({
      updated: ['a', 'b', 'c'].map((id) => ({
        id,
        favorite: true,
        nsfw: false,
        rating: 0,
      })),
      failed: [],
    })
    await batchFavorite(true)
    // P1-1：批量标记同样写覆盖层——对象保持引用稳定，有效读取器反映新值
    expect(state.models.map((m) => effectiveFavorite(m))).toEqual([
      true,
      true,
      true,
    ])
    expect(
      state.toasts.some(
        (t) => t.type === 'success' && t.text.includes('已为 3 个模型收藏'),
      ),
    ).toBe(true)
  })

  it('批量收藏合并为单次批量 IPC（不再逐模型 invoke）', async () => {
    const ids = Array.from({ length: 40 }, (_, i) => `m${i}`)
    state.models = ids.map((id) => makeModel(id))
    state.multiSelect.ids = ids
    api.models.setMetaFlagsBulk.mockImplementation(({ ids: payloadIds }) =>
      Promise.resolve({
        updated: payloadIds.map((id) => ({
          id,
          favorite: true,
          nsfw: false,
          rating: 0,
        })),
        failed: [],
      }),
    )

    await batchFavorite(true)

    expect(api.models.setMetaFlagsBulk).toHaveBeenCalledTimes(1)
    expect(api.models.setMetaFlagsBulk).toHaveBeenCalledWith({
      ids,
      favorite: true,
    })
    expect(api.models.setMetaFlags).not.toHaveBeenCalled()
  })

  it('选中数超过单批上限时按块提交，逐项结果全部合并（C1）', async () => {
    const ids = Array.from(
      { length: MAX_BATCH_META_IDS + 1 },
      (_, i) => `m${i}`,
    )
    state.models = ids.map((id) => makeModel(id))
    state.multiSelect.ids = ids
    api.models.setMetaFlagsBulk.mockImplementation(({ ids: chunk }) =>
      Promise.resolve({
        updated: chunk.map((id) => ({
          id,
          favorite: true,
          nsfw: false,
          rating: 0,
        })),
        failed: [],
      }),
    )

    await batchFavorite(true)

    expect(api.models.setMetaFlagsBulk).toHaveBeenCalledTimes(2)
    expect(api.models.setMetaFlagsBulk.mock.calls[0][0].ids).toHaveLength(
      MAX_BATCH_META_IDS,
    )
    expect(api.models.setMetaFlagsBulk.mock.calls[1][0].ids).toHaveLength(1)
    expect(state.models.every((m) => effectiveFavorite(m))).toBe(true)
  })

  it('批量收藏：部分失败时成功者已同步、汇总提示统计', async () => {
    state.models = [makeModel('a'), makeModel('b'), makeModel('c')]
    state.multiSelect.ids = ['a', 'b', 'c']
    api.models.setMetaFlagsBulk.mockImplementation(({ ids }) =>
      Promise.resolve({
        updated: ids
          .filter((id) => id !== 'b')
          .map((id) => ({ id, favorite: true, nsfw: false, rating: 0 })),
        failed: [{ id: 'b', error: 'IPC 断开' }],
      }),
    )
    await batchFavorite(true)
    expect(effectiveFavorite(state.models.find((m) => m.id === 'a'))).toBe(true)
    expect(effectiveFavorite(state.models.find((m) => m.id === 'b'))).toBe(
      false,
    )
    expect(effectiveFavorite(state.models.find((m) => m.id === 'c'))).toBe(true)
    expect(
      state.toasts.some(
        (t) => t.type === 'warn' && t.text.includes('成功 2 个，失败 1 个'),
      ),
    ).toBe(true)
  })

  it('一键分配标签：确认后逐个按 Civitai 分类分配并单趟同步标签字段', async () => {
    state.models = [
      makeModel('a', { type: 'lora' }),
      makeModel('b', { type: 'lora' }),
    ]
    state.multiSelect.ids = ['a', 'b']
    api.models.civitaiCategory.mockImplementation((id) =>
      id === 'a'
        ? Promise.resolve({
            found: true,
            subCategory: 'role',
            meta: { subCategory: 'role' },
          })
        : Promise.resolve({ skipped: true }),
    )
    const p = batchAssignCivitaiTags()
    acceptConfirm()
    await p
    expect(api.models.civitaiCategory).toHaveBeenCalledTimes(2)
    expect(state.models.find((m) => m.id === 'a').subCategory).toBe('role')
    expect(
      state.toasts.some(
        (t) =>
          t.type === 'success' &&
          t.text.includes('成功 1 个') &&
          t.text.includes('无 Civitai 链接 1 个'),
      ),
    ).toBe(true)
  })

  it('一键分配标签：非 LoRA 模型不发起 IPC 且计入汇总', async () => {
    state.models = [
      makeModel('a', { type: 'lora' }),
      makeModel('b', { type: 'checkpoint' }),
    ]
    state.multiSelect.ids = ['a', 'b']
    api.models.civitaiCategory.mockResolvedValue({
      found: true,
      subCategory: 'role',
      meta: { subCategory: 'role' },
    })
    const p = batchAssignCivitaiTags()
    acceptConfirm()
    await p
    expect(api.models.civitaiCategory).toHaveBeenCalledTimes(1)
    // O8：批量识别附带取消令牌（第二参 opId）
    expect(api.models.civitaiCategory).toHaveBeenCalledWith(
      'a',
      expect.any(String),
    )
    expect(
      state.toasts.some(
        (t) =>
          t.type === 'success' &&
          t.text.includes('成功 1 个') &&
          t.text.includes('非 LoRA 1 个'),
      ),
    ).toBe(true)
  })

  it('一键分配标签：全选均非 LoRA 时提示且不发起 IPC', async () => {
    state.models = [makeModel('a', { type: 'checkpoint' })]
    state.multiSelect.ids = ['a']
    await batchAssignCivitaiTags()
    expect(api.models.civitaiCategory).not.toHaveBeenCalled()
    expect(state.toasts.some((t) => t.text.includes('均不是 LoRA'))).toBe(true)
  })

  it('一键分配标签：确认层拒绝时不发起任何 IPC', async () => {
    state.models = [makeModel('a', { type: 'lora' })]
    state.multiSelect.ids = ['a']
    const p = batchAssignCivitaiTags()
    rejectConfirm()
    await p
    expect(api.models.civitaiCategory).not.toHaveBeenCalled()
  })

  it('一键移动文件：已标注与未标注 LoRA 按新结构提交移动并整表重扫，非 LoRA 不参与', async () => {
    state.models = [
      makeModel('a', { type: 'lora', subCategory: 'role' }),
      makeModel('b', { type: 'lora', subCategory: '' }),
      makeModel('c', { type: 'checkpoint', subCategory: 'base' }),
    ]
    state.multiSelect.ids = ['a', 'b', 'c']
    state.scanning = true // 跳过移动后的整表重扫（该链路由 scanner/watcher 测试覆盖）
    api.models.organizeByTags.mockResolvedValue({
      moved: 2,
      failed: [],
      skipped: [],
    })
    const p = batchOrganizeByTags()
    acceptConfirm()
    await p
    // OPT-18：载荷携带取消令牌（opId 为渲染层生成的随机串）
    expect(api.models.organizeByTags).toHaveBeenCalledWith({
      moves: [
        { id: 'a', subCategory: 'role' },
        { id: 'b', subCategory: '' },
      ],
      opId: expect.any(String),
    })
    expect(
      state.toasts.some(
        (t) => t.type === 'success' && t.text.includes('已移动 2 个 LoRA 模型'),
      ),
    ).toBe(true)
  })

  it('一键移动文件：sidecar 未迁移时计数进入提示并以 warn 呈现', async () => {
    state.models = [makeModel('a', { type: 'lora', subCategory: 'role' })]
    state.multiSelect.ids = ['a']
    state.scanning = true
    api.models.organizeByTags.mockResolvedValue({
      moved: 1,
      failed: [],
      skipped: [],
      sidecarWarnings: ['a.txt 的目标已存在，已跳过'],
    })
    const p = batchOrganizeByTags()
    acceptConfirm()
    await p
    expect(
      state.toasts.some(
        (t) => t.type === 'warn' && t.text.includes('sidecar 未迁移 1 个'),
      ),
    ).toBe(true)
  })

  it('一键移动文件：选中模型均非 LoRA 时提示且不发起 IPC', async () => {
    state.models = [makeModel('a', { type: 'checkpoint', subCategory: '' })]
    state.multiSelect.ids = ['a']
    await batchOrganizeByTags()
    expect(api.models.organizeByTags).not.toHaveBeenCalled()
    expect(state.toasts.some((t) => t.text.includes('均不是 LoRA'))).toBe(true)
  })

  it('先释放再收敛的窗口内新批量任务不被旧任务 finally 踩踏（#177）', async () => {
    state.folder = 'D:\\models'
    state.models = [
      makeModel('a', {
        type: 'lora',
        subCategory: 'role',
        autoInfo: { triggerCandidates: ['t1'] },
      }),
    ]
    state.multiSelect.ids = ['a']

    // A（一键整理）：IPC 成功，收敛扫描挂起——此窗口内 busy 已按约定释放
    api.models.organizeByTags.mockResolvedValue({
      moved: 1,
      failed: [],
      skipped: [],
    })
    let releaseScan
    api.models.partialScan.mockReturnValue(
      new Promise((resolve) => {
        releaseScan = resolve
      }),
    )
    const pA = batchOrganizeByTags()
    acceptConfirm()
    await new Promise((r) => setTimeout(r, 20))
    expect(state.multiSelect.busy).toBe(false)

    // B（批量填入触发词）：busy 置回 true，挂在 saveModelData 上
    let releaseB
    api.models.saveModelData.mockReturnValue(
      new Promise((resolve) => {
        releaseB = resolve
      }),
    )
    const pB = batchApplyTriggers()
    await new Promise((r) => setTimeout(r, 20))
    expect(state.multiSelect.busy).toBe(true)
    // 用户对 B 请求取消（Esc）：A 的收尾不得吞掉该标志
    state.multiSelect.cancelRequested = true

    // A 的收敛扫描落定 → A 的 finally 被代际门控跳过
    releaseScan({ models: [], root: state.folder, errors: [] })
    await pA
    expect(state.multiSelect.busy).toBe(true)
    expect(state.multiSelect.cancelRequested).toBe(true)

    // B 自行落定后由 B 复位（旧收尾若是无条件复位，B 落定前 busy 已被提前解禁）
    releaseB({ meta: { triggerWords: 't1' } })
    await pB
    expect(state.multiSelect.busy).toBe(false)
    expect(state.multiSelect.cancelRequested).toBe(false)
  })

  it('批量删除：确认后单趟移除并清理 selectedId 与选区', async () => {
    state.models = [makeModel('a'), makeModel('b'), makeModel('c')]
    state.selectedId = 'b'
    state.multiSelect.active = true
    state.multiSelect.ids = ['a', 'b']
    api.models.deleteModel.mockResolvedValue({ ok: true })
    const p = batchDeleteModels()
    acceptConfirm()
    await p
    expect(state.models.map((m) => m.id)).toEqual(['c'])
    expect(state.selectedId).toBeNull()
    // 选区仅移除已删除 id，多选模式保持
    expect(state.multiSelect.active).toBe(true)
    expect(state.multiSelect.ids).toEqual([])
    expect(
      state.toasts.some(
        (t) =>
          t.type === 'success' && t.text.includes('已将 2 个模型移入回收站'),
      ),
    ).toBe(true)
  })

  it('批量删除：删除当前打开模型时同步清除 detailDirty（FIX-9）', async () => {
    state.models = [makeModel('a'), makeModel('b')]
    state.selectedId = 'a'
    state.detailDirty = true
    state.multiSelect.active = true
    state.multiSelect.ids = ['a']
    api.models.deleteModel.mockResolvedValue({ ok: true })
    const p = batchDeleteModels()
    acceptConfirm()
    await p
    // MetaForm 已随详情卸载、无人写回脏标记，残留会让下一次 openDetail 误弹确认
    expect(state.selectedId).toBeNull()
    expect(state.detailDirty).toBe(false)
  })

  it('批量删除按文件操作并发上限执行：同时在途 IPC 不超过上限', async () => {
    const ids = Array.from({ length: 40 }, (_, i) => `d${i}`)
    state.models = ids.map((id) => makeModel(id))
    state.multiSelect.ids = ids
    let inFlight = 0
    let maxInFlight = 0
    api.models.deleteModel.mockImplementation(async () => {
      inFlight += 1
      maxInFlight = Math.max(maxInFlight, inFlight)
      await new Promise((resolve) => setTimeout(resolve, 5))
      inFlight -= 1
      return { ok: true }
    })

    const pending = batchDeleteModels()
    acceptConfirm()
    await pending

    expect(api.models.deleteModel).toHaveBeenCalledTimes(40)
    expect(maxInFlight).toBeGreaterThan(0)
    expect(maxInFlight).toBeLessThanOrEqual(8)
  })

  it('批量删除：部分失败时失败者保留在列表', async () => {
    state.models = [makeModel('a'), makeModel('b')]
    state.multiSelect.ids = ['a', 'b']
    api.models.deleteModel.mockImplementation((id) =>
      id === 'a'
        ? Promise.resolve({ ok: true })
        : Promise.resolve({ error: '文件被占用' }),
    )
    const p = batchDeleteModels()
    acceptConfirm()
    await p
    expect(state.models.map((m) => m.id)).toEqual(['b'])
    expect(state.multiSelect.ids).toEqual(['b'])
    expect(
      state.toasts.some((t) => t.text.includes('成功 1 个，失败 1 个')),
    ).toBe(true)
  })

  it('批量删除：确认取消时不调用删除 IPC', async () => {
    state.models = [makeModel('a')]
    state.multiSelect.ids = ['a']
    const p = batchDeleteModels()
    rejectConfirm()
    await p
    expect(api.models.deleteModel).not.toHaveBeenCalled()
    expect(state.models).toHaveLength(1)
  })

  it('批量提交在途时连点被拦截：不重复发起 IPC（B6 in-flight 防护）', async () => {
    state.models = [makeModel('a'), makeModel('b')]
    state.multiSelect.ids = ['a', 'b']
    state.multiSelect.busy = false
    // 批量 IPC 挂起：构造在途窗口
    let releaseBulk = () => {}
    api.models.setMetaFlagsBulk.mockImplementation(
      ({ ids }) =>
        new Promise((resolve) => {
          releaseBulk = () =>
            resolve({
              updated: ids.map((id) => ({
                id,
                favorite: true,
                nsfw: false,
                rating: 0,
              })),
              failed: [],
            })
        }),
    )

    const first = batchFavorite(true) // 不 await：构造在途窗口（busy 同步置位）
    const second = batchFavorite(true) // 在途期间的连点：必须被 busy 拦截
    await second

    // 仅一次批量 IPC；连点不得把同一批再提交一遍
    expect(api.models.setMetaFlagsBulk).toHaveBeenCalledTimes(1)
    expect(state.multiSelect.busy).toBe(true) // 首批在途，按钮应保持禁用

    releaseBulk()
    await first
    expect(state.multiSelect.busy).toBe(false) // 完成后恢复可用
    expect(state.models.map((m) => effectiveFavorite(m))).toEqual([true, true])
  })

  it('批量删除在途（含确认层弹出）时连点不重复提交', async () => {
    state.models = [makeModel('a')]
    state.multiSelect.ids = ['a']
    state.multiSelect.busy = false
    let release = () => {}
    api.models.deleteModel.mockImplementation(
      () =>
        new Promise((resolve) => {
          release = () => resolve({ ok: true })
        }),
    )

    const first = batchDeleteModels()
    // 确认层已弹出但删除 IPC 尚未发出：busy 已置位，连点直接拦截
    const second = await batchDeleteModels()
    expect(second).toBeUndefined()
    expect(state.multiSelect.busy).toBe(true)

    acceptConfirm() // 通过第一个（已在途的）确认层
    await new Promise((resolve) => setTimeout(resolve, 0))
    release()
    await first
    expect(api.models.deleteModel).toHaveBeenCalledTimes(1)
    expect(state.models).toHaveLength(0)
    expect(state.multiSelect.busy).toBe(false)
  })

  it('批量填入自动触发词（F3）：仅填空触发词且有候选的模型，绝不覆盖已有标注', async () => {
    state.models = [
      makeModel('fresh', {
        autoInfo: { triggerCandidates: ['tag-a', 'tag-b'] },
      }),
      makeModel('owned', {
        triggerWords: '已有词',
        autoInfo: { triggerCandidates: ['tag-x'] },
      }),
      makeModel('nocand', { autoInfo: null }),
    ]
    state.multiSelect.ids = ['fresh', 'owned', 'nocand']
    api.models.saveModelData.mockImplementation(({ triggerWords }) =>
      Promise.resolve({ meta: { triggerWords, triggerWordsSource: '' } }),
    )

    await batchApplyTriggers()

    // 仅对「fresh」发起保存：已有触发词与无候选的模型跳过
    expect(api.models.saveModelData).toHaveBeenCalledTimes(1)
    expect(api.models.saveModelData.mock.calls[0][0]).toEqual({
      id: 'fresh',
      triggerWords: 'tag-a, tag-b',
    })
    // 本地列表同步填入结果，其余模型不受影响
    expect(state.models[0].triggerWords).toBe('tag-a, tag-b')
    expect(state.models[1].triggerWords).toBe('已有词')
    expect(
      state.toasts.some(
        (t) =>
          t.type === 'success' && t.text.includes('已为 1 个模型填入触发词'),
      ),
    ).toBe(true)
    expect(
      state.toasts.some((t) => t.text.includes('2 个已有触发词或无候选')),
    ).toBe(true)
  })

  it('批量填入触发词按统一限流执行：同时在途 IPC 不超过上限', async () => {
    const ids = Array.from({ length: 40 }, (_, i) => `t${i}`)
    state.models = ids.map((id) =>
      makeModel(id, {
        autoInfo: { triggerCandidates: ['tag'] },
        triggerWords: '',
      }),
    )
    state.multiSelect.ids = ids
    let inFlight = 0
    let maxInFlight = 0
    api.models.saveModelData.mockImplementation(async () => {
      inFlight += 1
      maxInFlight = Math.max(maxInFlight, inFlight)
      await new Promise((resolve) => setTimeout(resolve, 5))
      inFlight -= 1
      return { meta: { triggerWords: 'tag', triggerWordsSource: 'civitai' } }
    })

    await batchApplyTriggers()

    expect(api.models.saveModelData).toHaveBeenCalledTimes(40)
    expect(maxInFlight).toBeGreaterThan(0)
    expect(maxInFlight).toBeLessThanOrEqual(16)
  })

  it('批量填入触发词：选中模型全部无可填时提示且零 IPC', async () => {
    state.models = [makeModel('owned', { triggerWords: 'x' })]
    state.multiSelect.ids = ['owned']
    await batchApplyTriggers()
    expect(api.models.saveModelData).not.toHaveBeenCalled()
    expect(
      state.toasts.some((t) => t.text.includes('均已有触发词或无自动解析候选')),
    ).toBe(true)
  })

  it('批量 Civitai 识别：串行逐个调用，未收录不算失败，civitaiUrl 单趟同步', async () => {
    state.models = [makeModel('a'), makeModel('b'), makeModel('c')]
    state.multiSelect.ids = ['a', 'b', 'c']
    api.models.civitaiIdentify.mockImplementation((id) => {
      if (id === 'a')
        return Promise.resolve({
          found: true,
          meta: { civitaiUrl: 'https://civitai.com/models/1' },
        })
      if (id === 'b') return Promise.resolve({ found: false })
      return Promise.reject(new Error('网络断开'))
    })
    await batchCivitaiIdentify()
    // 逐个串行调用（而非并发）
    expect(api.models.civitaiIdentify).toHaveBeenCalledTimes(3)
    expect(api.models.civitaiIdentify.mock.calls.map((c) => c[0])).toEqual([
      'a',
      'b',
      'c',
    ])
    // 识别成功者同步 civitaiUrl，未收录/失败者保持空串
    expect(state.models[0].civitaiUrl).toBe('https://civitai.com/models/1')
    expect(state.models[1].civitaiUrl).toBeUndefined()
    expect(state.models[2].civitaiUrl).toBeUndefined()
    // 汇总提示含未收录与失败统计
    expect(
      state.toasts.some(
        (t) => t.type === 'warn' && t.text.includes('成功 1 个'),
      ),
    ).toBe(true)
    expect(state.toasts.some((t) => t.text.includes('未收录 1 个'))).toBe(true)
    expect(state.toasts.some((t) => t.text.includes('失败 1 个'))).toBe(true)
    // 批量结束后忙碌与进度复位
    expect(state.multiSelect.busy).toBe(false)
    expect(state.multiSelect.progress).toBe('')
  })

  it('批量 Civitai 识别：首条失败原因聚合到汇总提示', async () => {
    state.models = [makeModel('a'), makeModel('b'), makeModel('c')]
    state.multiSelect.ids = ['a', 'b', 'c']
    api.models.civitaiIdentify.mockImplementation((id) => {
      if (id === 'a')
        return Promise.resolve({
          found: true,
          meta: { civitaiUrl: 'https://civitai.com/models/1' },
        })
      if (id === 'b')
        return Promise.resolve({
          found: false,
          error: '网络请求失败: net::ERR_CONNECTION_RESET',
        })
      return Promise.resolve({
        found: false,
        error: 'Civitai 查询失败（HTTP 500）',
      })
    })
    await batchCivitaiIdentify()
    const toast = state.toasts.find((t) => t.text.includes('失败 2 个'))
    expect(toast).toBeTruthy()
    // 首条失败原因随汇总提示透出：网络抖动类失败无需逐个排查
    expect(toast.text).toContain(
      '失败 2 个（网络请求失败: net::ERR_CONNECTION_RESET）',
    )
  })

  it('批量 Civitai 识别：识别期间更新逐个进度文案', async () => {
    state.models = [makeModel('a'), makeModel('b')]
    state.multiSelect.ids = ['a', 'b']
    const seen = []
    api.models.civitaiIdentify.mockImplementation(() => {
      seen.push(state.multiSelect.progress)
      return Promise.resolve({ found: false })
    })
    await batchCivitaiIdentify()
    expect(seen).toEqual(['识别中 1/2：a', '识别中 2/2：b'])
  })

  it('批量获取示例图：仅处理无封面模型，取前 4 张并同步封面状态', async () => {
    const coversRsp = {
      cover: 'D:\\m\\.modelvault\\covers\\1.png',
      coverUrl: 'mvimg:///1.png',
      covers: [
        { rel: 'covers/1.png', path: 'D:\\m\\1.png', url: 'mvimg:///1.png' },
      ],
    }
    state.models = [
      makeModel('nocover'),
      makeModel('hascover', {
        hasManualCover: true,
        covers: [{ rel: 'covers/x.png' }],
      }),
    ]
    state.multiSelect.ids = ['nocover', 'hascover']
    api.models.civitaiIdentify.mockImplementation((id) =>
      id === 'nocover'
        ? Promise.resolve({
            found: true,
            meta: { civitaiUrl: 'https://civitai.com/models/9' },
            info: {
              images: [
                { url: 'u1' },
                { url: 'u2' },
                { url: 'u3' },
                { url: 'u4' },
                { url: 'u5' },
                { url: 'u6' },
              ],
            },
          })
        : Promise.resolve({ found: false }),
    )
    api.models.civitaiImportImages.mockResolvedValue({ added: 4, ...coversRsp })

    await batchCivitaiImages()

    // 已有封面的模型完全跳过（识别与导入均不调用）
    expect(api.models.civitaiIdentify).toHaveBeenCalledTimes(1)
    // O8：批量识别附带取消令牌（第 4 参 opId）
    expect(api.models.civitaiIdentify).toHaveBeenCalledWith(
      'nocover',
      false,
      false,
      expect.any(String),
    )
    // 单模型最多取前 4 张（BATCH_CIVITAI_IMAGES_PER_MODEL）
    expect(api.models.civitaiImportImages).toHaveBeenCalledTimes(1)
    // O8 收尾：导入附带取消令牌（第 3 参 opId）
    expect(api.models.civitaiImportImages).toHaveBeenCalledWith(
      'nocover',
      [{ url: 'u1' }, { url: 'u2' }, { url: 'u3' }, { url: 'u4' }],
      expect.any(String),
    )
    // 封面结果与 civitaiUrl 同步到本地列表
    const m = state.models.find((mm) => mm.id === 'nocover')
    expect(m.hasManualCover).toBe(true)
    expect(m.cover).toBe(coversRsp.cover)
    expect(m.covers).toEqual(coversRsp.covers)
    expect(m.civitaiUrl).toBe('https://civitai.com/models/9')
    expect(
      state.toasts.some(
        (t) =>
          t.type === 'success' &&
          t.text.includes('已为 1 个模型添加共 4 张示例图'),
      ),
    ).toBe(true)
    expect(
      state.toasts.some((t) => t.text.includes('已有示例图跳过 1 个')),
    ).toBe(true)
  })

  it('批量获取示例图：选中模型均已有封面时提示且零 IPC', async () => {
    state.models = [
      makeModel('a', {
        hasManualCover: true,
        covers: [{ rel: 'covers/a.png' }],
      }),
    ]
    state.multiSelect.ids = ['a']
    await batchCivitaiImages()
    expect(api.models.civitaiIdentify).not.toHaveBeenCalled()
    expect(api.models.civitaiImportImages).not.toHaveBeenCalled()
    expect(state.toasts.some((t) => t.text.includes('均已有示例图'))).toBe(true)
  })
})

describe('批量取消（Esc 请求取消，串行批量提前收尾）', () => {
  it('requestBatchCancel 仅在 busy 期间置位', () => {
    state.multiSelect.busy = false
    requestBatchCancel()
    expect(state.multiSelect.cancelRequested).toBe(false)
    state.multiSelect.busy = true
    requestBatchCancel()
    expect(state.multiSelect.cancelRequested).toBe(true)
  })

  it('批量禁用进行中请求取消：循环提前收尾、标志位 finally 复位、提示已完成数', async () => {
    state.models = [makeModel('a'), makeModel('b'), makeModel('c')]
    state.multiSelect.ids = ['a', 'b', 'c']
    state.multiSelect.busy = false
    state.scanning = true // 跳过禁用后的整表重扫（该链路由 scanner/watcher 测试覆盖）
    let calls = 0
    api.models.toggleDisabled.mockImplementation(() => {
      calls += 1
      if (calls === 1) requestBatchCancel() // 第一个完成后按 Esc 请求取消（busy 已置位的真实路径）
      return Promise.resolve({ ok: true })
    })

    await batchToggleDisabled(true)

    expect(calls).toBe(1) // 第二轮循环顶部检查取消标志，提前 break
    expect(state.multiSelect.busy).toBe(false)
    expect(state.multiSelect.cancelRequested).toBe(false)
    expect(
      state.toasts.some((t) => t.text.includes('已取消（完成 1/3）')),
    ).toBe(true)
  })

  it('批量识别进行中请求取消：已完成部分保存并提示进度', async () => {
    state.models = [makeModel('a'), makeModel('b'), makeModel('c')]
    state.multiSelect.ids = ['a', 'b', 'c']
    let calls = 0
    api.models.civitaiIdentify.mockImplementation(() => {
      calls += 1
      if (calls === 2) requestBatchCancel() // 识别完第二个后请求取消
      return Promise.resolve({
        found: true,
        meta: { civitaiUrl: 'https://civitai.com/models/x' },
      })
    })

    await batchCivitaiIdentify()

    expect(calls).toBe(2)
    expect(state.multiSelect.cancelRequested).toBe(false)
    expect(
      state.toasts.some((t) => t.text.includes('识别已取消（完成 2/3）')),
    ).toBe(true)
    // 已识别部分已保存：a/b 的 civitaiUrl 已写入
    expect(state.models.find((m) => m.id === 'a').civitaiUrl).toBe(
      'https://civitai.com/models/x',
    )
    expect(state.models.find((m) => m.id === 'b').civitaiUrl).toBe(
      'https://civitai.com/models/x',
    )
  })

  it('并发批量（批量收藏）进行中请求取消：批量照常完成，结束后标志位复位（A3）', async () => {
    state.models = [makeModel('a'), makeModel('b')]
    state.multiSelect.ids = ['a', 'b']
    state.multiSelect.busy = false
    api.models.setMetaFlagsBulk.mockImplementation(async ({ ids }) => {
      requestBatchCancel() // 并发型批量进行中按 Esc：置位但不响应
      return {
        updated: ids.map((id) => ({
          id,
          favorite: true,
          nsfw: false,
          rating: 0,
        })),
        failed: [],
      }
    })

    await batchFavorite(true)

    expect(api.models.setMetaFlagsBulk).toHaveBeenCalledTimes(1)
    // finally 统一复位：取消意图不得跨批量泄漏（A3 毒化根因）
    expect(state.multiSelect.cancelRequested).toBe(false)
  })

  it('并发批量期间 Esc 不毒化后续串行批量（A3 回归）', async () => {
    state.models = [makeModel('a'), makeModel('b')]
    state.multiSelect.ids = ['a', 'b']
    api.models.setMetaFlagsBulk.mockImplementation(async ({ ids }) => {
      requestBatchCancel()
      return {
        updated: ids.map((id) => ({
          id,
          favorite: true,
          nsfw: false,
          rating: 0,
        })),
        failed: [],
      }
    })
    await batchFavorite(true)

    // 修复前：遗留的 cancelRequested 使禁用批量首轮即收尾（「已取消（完成 0/2）」）
    state.scanning = true // 跳过禁用后的整表重扫（该链路由 scanner/watcher 测试覆盖）
    api.models.toggleDisabled.mockResolvedValue({ ok: true })
    await batchToggleDisabled(true)

    expect(api.models.toggleDisabled).toHaveBeenCalledTimes(2)
    expect(state.toasts.some((t) => t.text.includes('已禁用 2 个模型'))).toBe(
      true,
    )
  })

  it('批量删除（并发型）进行中请求取消：照常完成且结束后标志位复位（A3）', async () => {
    state.models = [makeModel('a'), makeModel('b')]
    state.multiSelect.ids = ['a', 'b']
    state.multiSelect.busy = false
    api.models.deleteModel.mockResolvedValue({ ok: true })
    const p = batchDeleteModels()
    acceptConfirm() // 确认层通过后进入并发删除
    requestBatchCancel() // 删除进行中按 Esc（置位但不响应）
    await p

    expect(api.models.deleteModel).toHaveBeenCalledTimes(2)
    expect(state.multiSelect.cancelRequested).toBe(false)
  })
})

describe('批量启用/禁用并发提交（PERF-TOGGLE）', () => {
  it('有界并发：在途请求可重叠，且不超过并发窗口', async () => {
    const ids = ['a', 'b', 'c', 'd', 'e', 'f']
    state.models = ids.map((id) => makeModel(id))
    state.multiSelect.ids = [...ids]
    state.multiSelect.busy = false
    state.scanning = true // 跳过收尾的局部扫描（该链路单独覆盖）
    let inFlight = 0
    let maxInFlight = 0
    api.models.toggleDisabled.mockImplementation(async () => {
      inFlight += 1
      maxInFlight = Math.max(maxInFlight, inFlight)
      await new Promise((resolve) => setTimeout(resolve, 1))
      inFlight -= 1
      return { ok: true }
    })

    await batchToggleDisabled(true)

    expect(api.models.toggleDisabled).toHaveBeenCalledTimes(6)
    // 逐项串行实现的在途数恒为 1；有界并发必须出现重叠，且受并发窗口约束
    // （上限 4，调整该常量时同步更新此断言）
    expect(maxInFlight).toBeGreaterThan(1)
    expect(maxInFlight).toBeLessThanOrEqual(4)
    expect(state.toasts.some((t) => t.text.includes('已禁用 6 个模型'))).toBe(
      true,
    )
  })

  it('失败明细按输入顺序回填（不受并发完成顺序影响）', async () => {
    const ids = ['a', 'b', 'c', 'd']
    state.models = ids.map((id) => makeModel(id))
    state.multiSelect.ids = [...ids]
    state.scanning = true
    api.models.toggleDisabled.mockImplementation(async (id) => {
      // 靠前的项返回更慢：明细顺序必须仍是输入顺序，而非完成顺序
      const delay = id === 'a' ? 8 : id === 'b' ? 4 : 1
      await new Promise((resolve) => setTimeout(resolve, delay))
      if (id === 'a' || id === 'c') return { error: `失败-${id}` }
      return { ok: true }
    })

    await batchToggleDisabled(true)

    expect(state.multiSelect.failures?.items.map((it) => it.id)).toEqual([
      'a',
      'c',
    ])
    expect(state.multiSelect.failures?.items.map((it) => it.error)).toEqual([
      '失败-a',
      '失败-c',
    ])
    expect(
      state.toasts.some((t) => t.text.includes('成功 2 个，失败 2 个')),
    ).toBe(true)
  })
})

describe('批量循环陈旧目标跳过（#54：与 civitai-queue 陈旧目标语义对齐）', () => {
  it('批量禁用：脱离当前列表的 id 跳过不发 IPC，不计失败不误报取消', async () => {
    state.models = [makeModel('a'), makeModel('b')]
    state.multiSelect.ids = ['a', 'b', 'ghost']
    state.scanning = true // 跳过禁用后的收敛扫描（该链路单独覆盖）
    api.models.toggleDisabled.mockResolvedValue({ ok: true })

    await batchToggleDisabled(true)

    expect(api.models.toggleDisabled).toHaveBeenCalledTimes(2)
    expect(api.models.toggleDisabled.mock.calls.map((c) => c[0])).toEqual([
      'a',
      'b',
    ])
    expect(state.multiSelect.failures).toBeNull()
    expect(
      state.toasts.some(
        (t) => t.type === 'success' && t.text.includes('已禁用 2 个模型'),
      ),
    ).toBe(true)
    expect(state.toasts.some((t) => t.text.includes('已取消'))).toBe(false)
  })

  it('批量禁用：收敛扫描发起前先释放批量 busy（全量回退不被自身互斥拦截）', async () => {
    state.models = [makeModel('a')]
    state.multiSelect.ids = ['a']
    state.folder = 'D:\\lib'
    state.scanning = false
    api.models.toggleDisabled.mockResolvedValue({ ok: true })
    // modelRelDirs 为空（模型无 relDir）时局部扫描自动回退全量扫描；
    // 修复前该回退被批量自身 busy 拦截（误提示「正在批量操作」且列表不收敛）
    api.models.scan.mockResolvedValue({
      root: 'D:\\lib',
      models: [makeModel('a2')],
      errors: [],
      durationMs: 1,
    })

    await batchToggleDisabled(true)

    expect(api.models.toggleDisabled).toHaveBeenCalledTimes(1)
    expect(api.models.scan).toHaveBeenCalledWith('D:\\lib', null)
    expect(state.scanning).toBe(false)
    expect(state.toasts.some((t) => t.text.includes('请稍候'))).toBe(false)
  })

  it('批量识别：脱离当前列表的 id 跳过不发 IPC 也不计失败', async () => {
    state.models = [makeModel('a')]
    state.multiSelect.ids = ['a', 'ghost']
    api.models.civitaiIdentify.mockResolvedValue({
      found: true,
      meta: { civitaiUrl: 'https://civitai.com/models/x' },
    })

    await batchCivitaiIdentify()

    expect(api.models.civitaiIdentify).toHaveBeenCalledTimes(1)
    // O8：批量识别附带取消令牌（第 4 参 opId）
    expect(api.models.civitaiIdentify).toHaveBeenCalledWith(
      'a',
      false,
      false,
      expect.any(String),
    )
    expect(state.multiSelect.failures).toBeNull()
    expect(
      state.toasts.some(
        (t) => t.type === 'success' && t.text.includes('成功 1 个'),
      ),
    ).toBe(true)
    expect(state.toasts.some((t) => t.text.includes('已取消'))).toBe(false)
  })

  it('批量删除：脱离当前列表的 id 跳过不发删除 IPC', async () => {
    state.models = [makeModel('a')]
    state.multiSelect.ids = ['a', 'ghost']
    api.models.deleteModel.mockResolvedValue({ ok: true })
    const p = batchDeleteModels()
    acceptConfirm()
    await p

    expect(api.models.deleteModel).toHaveBeenCalledTimes(1)
    expect(api.models.deleteModel).toHaveBeenCalledWith('a')
    expect(state.models.map((m) => m.id)).toEqual([])
    expect(
      state.toasts.some(
        (t) =>
          t.type === 'success' && t.text.includes('已将 1 个模型移入回收站'),
      ),
    ).toBe(true)
  })
})
