import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { computed, nextTick } from 'vue'
import {
  applyModelDelta,
  clearHashOverrides,
  effectiveModelHash,
  effectiveModelHashBatchReader,
  setHashOverride,
  setMetaOverride,
} from '../src/renderer/src/store/state'
import {
  ensurePinyinEngine,
  pinyinReady,
} from '../src/renderer/src/store/pinyin'
import { prepareKeywordSearch } from '../src/renderer/src/store/filter/search'
import {
  applyFiltersWithoutTypeLinkage,
  prebuildPinyinSearchIndex,
} from '../src/renderer/src/store/filter'
import {
  makeApiMock,
  resetStoreTestState,
  makeModel,
} from './helpers/storeTest'
import {
  allFilteredSelected,
  applyHashUpdate,
  duplicateGroups,
  duplicateIdSet,
  duplicateWastedBytes,
  allDuplicateGroups,
  allDuplicateWastedBytes,
  allTags,
  visibleModels,
  visibleTags,
  isModelVisible,
  filteredModels,
  formatSize,
  multiSelectIdSet,
  replaceModels,
  selectedModel,
  sortDirectional,
  state,
  tagCounts,
  typeCounts,
} from '../src/renderer/src/store/appStore'

/**
 * appStoreFilter.test.js（ENG-1 自 appStore.test.js 按域拆分，用例内容保持原样）
 */

let api

beforeEach(() => {
  api = makeApiMock()
  resetStoreTestState(api)
})

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('formatSize', () => {
  it('按区间选单位；非法输入返回 -', () => {
    expect(formatSize(512)).toBe('512 B')
    expect(formatSize(2048)).toBe('2.0 KB')
    expect(formatSize(1024 * 1024 * 3.5)).toBe('3.5 MB')
    expect(formatSize(-1)).toBe('-')
    expect(formatSize(Number.NaN)).toBe('-')
  })
})

describe('筛选与排序（filteredModels）', () => {
  beforeEach(() => {
    state.models = [
      makeModel('a', {
        name: '动漫风格',
        type: 'lora',
        favorite: true,
        rating: 4,
        size: 300,
        mtimeMs: 30,
      }),
      makeModel('b', {
        name: '写实大模型',
        type: 'checkpoint',
        rating: 5,
        size: 900,
        mtimeMs: 10,
      }),
      makeModel('c', {
        name: 'quick-fix',
        type: 'vae',
        size: 600,
        mtimeMs: 20,
        alias: '快速修复',
      }),
    ]
  })

  it('按分类筛选；LoRA 子分类仅在选中 LoRA 时生效', () => {
    state.typeFilter = 'lora'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a'])
    state.typeFilter = 'all'
    expect(filteredModels.value).toHaveLength(3)
  })

  it('程序化整批写入豁免主分类联动，普通切换仍清空 sub/base（P0-2）', () => {
    // 豁免路径：智能视图恢复/兼容性一键筛选的程序化写入自带完整字段赋值，
    // typeFilter 与 sub/base 同帧写入不被联动清空（旧实现靠 nextTick 对抗
    // 异步 watcher，flush 时机变化即静默抹掉）
    applyFiltersWithoutTypeLinkage(() => {
      state.typeFilter = 'lora'
      state.subFilter = 'role'
      state.baseFilter = 'pony'
    })
    expect(state.typeFilter).toBe('lora')
    expect(state.subFilter).toBe('role')
    expect(state.baseFilter).toBe('pony')
    // 普通路径：用户切换主分类仍清空残留子/基底筛选（sync 联动同帧生效）
    state.typeFilter = 'all'
    expect(state.subFilter).toBe('')
    expect(state.baseFilter).toBe('')
  })

  it('搜索覆盖名称/备注名/备注/触发词/分类中文标签', () => {
    state.search = '写实'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b'])
    state.search = '快速'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['c'])
  })

  it('搜索命中分类标签中文标签（放大模型）', () => {
    state.models = [makeModel('u', { type: 'other', subCategory: 'upscale' })]
    state.search = '放大'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['u'])
  })

  it('搜索域缓存随模型对象替换失效（O3）：新备注可命中、旧备注不再命中', () => {
    state.models = [makeModel('m1', { note: '旧备注内容' })]
    state.search = '旧备注'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['m1'])
    // 模拟标注保存路径：整体替换元素对象（note 变更）
    state.models = [makeModel('m1', { note: '新备注内容' })]
    state.search = '旧备注'
    expect(filteredModels.value).toHaveLength(0)
    state.search = '新备注'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['m1'])
  })

  it('搜索域纳入 safetensors 自动解析信息（F2）：作者/基底模型/训练标签可命中', () => {
    state.models = [
      makeModel('lora1', {
        name: '神秘模型',
        autoInfo: {
          baseModel: 'sd_xl_base_1.0',
          author: 'KohyaStyle',
          triggerCandidates: ['masterpiece', 'best quality'],
        },
      }),
      makeModel('lora2', { name: '普通模型', autoInfo: null }),
    ]
    // 按基底模型搜（「那个 SDXL 的 LoRA 在哪」；真实头部值形如 sd_xl_base_1.0，
    // 搜索为子串匹配——搜「sd_xl」或「xl_base」均可命中）
    state.search = 'sd_xl'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['lora1'])
    // 按作者搜
    state.search = 'kohya'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['lora1'])
    // 按训练标签候选搜
    state.search = 'masterpiece'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['lora1'])
    // 无 autoInfo 的模型不受空字段干扰
    state.search = '普通'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['lora2'])
    state.search = ''
  })

  it('自由标签筛选与标签池（F-5/FEAT-01）：单标签命中、多标签 AND、跨类型不清空', () => {
    state.models = [
      makeModel('a', { type: 'lora', tags: ['赛博朋克', '服装'] }),
      makeModel('b', { type: 'checkpoint', tags: ['赛博朋克'] }),
      makeModel('c', { type: 'vae', tags: [] }),
    ]
    // 标签池：按使用次数降序
    expect(allTags.value).toEqual(['赛博朋克', '服装'])
    // 筛选：包含该标签的模型命中（跨类型）
    state.tagFilters = ['赛博朋克']
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'b'])
    state.tagFilters = ['服装']
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a'])
    // 多标签为 AND：同时包含两个标签才命中
    state.tagFilters = ['赛博朋克', '服装']
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a'])
    // 跨类型维度：切主分类不清空（与 subFilter/baseFilter 不同）
    state.typeFilter = 'lora'
    expect(state.tagFilters).toEqual(['赛博朋克', '服装'])
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a'])
    state.typeFilter = 'all'
    state.tagFilters = []
    // 库内无标签时标签池为空
    state.models = [makeModel('x', { tags: [] })]
    expect(allTags.value).toEqual([])
  })

  it('标签池全量化：超过 50 个标签不截断，可见池同样保留全量', () => {
    const tags = Array.from(
      { length: 60 },
      (_, i) => `rare-${String(i).padStart(2, '0')}`,
    )
    state.models = [makeModel('many-tags', { tags })]
    expect(allTags.value).toHaveLength(60)
    expect(allTags.value).toContain('rare-59')
    expect(visibleTags.value).toHaveLength(60)
    expect(visibleTags.value).toContain('rare-59')
  })

  it('收藏优先排序：收藏在前，组内按名称；固定语义不响应方向翻转（O1）', () => {
    state.models = [
      makeModel('x', { name: 'a', favorite: false }),
      makeModel('y', { name: 'b', favorite: true }),
      makeModel('z', { name: 'c', favorite: true }),
    ]
    state.sortBy = 'favorite'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['y', 'z', 'x'])
    state.sortAsc = false
    expect(filteredModels.value.map((m) => m.id)).toEqual(['y', 'z', 'x'])
  })

  it('按评分排序：高分在前，同分按名称；固定语义不响应方向翻转（O1）', () => {
    state.models = [
      makeModel('a', { name: 'a', rating: 4 }),
      makeModel('b', { name: 'b', rating: 5 }),
      makeModel('c', { name: 'c', rating: 0 }),
    ]
    state.sortBy = 'rating'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b', 'a', 'c'])
    state.sortAsc = false
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b', 'a', 'c'])
  })

  it('sortDirectional 标记固定语义排序（O1）：favorite/rating 不支持方向切换', () => {
    expect(sortDirectional('name')).toBe(true)
    expect(sortDirectional('type')).toBe(true)
    expect(sortDirectional('size')).toBe(true)
    expect(sortDirectional('mtime')).toBe(true)
    expect(sortDirectional('added')).toBe(true)
    expect(sortDirectional('lastOpened')).toBe(true)
    expect(sortDirectional('openCount')).toBe(true)
    expect(sortDirectional('favorite')).toBe(false)
    expect(sortDirectional('rating')).toBe(false)
  })

  it('按大小/修改时间排序（比较器恒为大/新在前），sortAsc=false 翻转', () => {
    state.sortBy = 'size'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b', 'c', 'a'])
    state.sortAsc = false
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'c', 'b'])
    state.sortBy = 'mtime'
    state.sortAsc = true
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'c', 'b'])
  })

  it('按添加时间排序（OPT-1）：ctimeMs 新在前，缺失时回退 mtimeMs，sortAsc=false 翻转', () => {
    // c（ctime 最新）> b（无 ctimeMs，回退 mtime 旧值）> a（ctime 最早）
    replaceModels([
      makeModel('a', { ctimeMs: 100 }),
      makeModel('b', { mtimeMs: 300 }),
      makeModel('c', { ctimeMs: 500, mtimeMs: 200 }),
    ])
    state.sortBy = 'added'
    state.sortAsc = true
    expect(filteredModels.value.map((m) => m.id)).toEqual(['c', 'b', 'a'])
    state.sortAsc = false
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'b', 'c'])
  })

  it('按最近使用/使用次数排序（F3）：新/多在前，缺失值沉底，方向可翻转', () => {
    replaceModels([
      makeModel('old', { name: 'a', lastOpenedAt: 1000, openCount: 1 }),
      makeModel('never', { name: 'b', lastOpenedAt: 0, openCount: 0 }),
      makeModel('new', { name: 'c', lastOpenedAt: 3000, openCount: 5 }),
    ])
    state.sortBy = 'lastOpened'
    state.sortAsc = true
    expect(filteredModels.value.map((m) => m.id)).toEqual([
      'new',
      'old',
      'never',
    ])
    state.sortAsc = false
    expect(filteredModels.value.map((m) => m.id)).toEqual([
      'never',
      'old',
      'new',
    ])

    state.sortBy = 'openCount'
    state.sortAsc = true
    expect(filteredModels.value.map((m) => m.id)).toEqual([
      'new',
      'old',
      'never',
    ])
    state.sortAsc = false
    expect(filteredModels.value.map((m) => m.id)).toEqual([
      'never',
      'old',
      'new',
    ])
  })

  it('排序结果复用（PERF-SORT）：排序键不变时返回新对象且顺序不变；键变化才重排', () => {
    state.sortBy = 'size'
    state.sortAsc = true
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b', 'c', 'a'])
    // 同尺寸同 id 的替换对象：排序键未变 → 复用有序下标，且物化取新引用
    const swapped = state.models.map((m) => (m.id === 'c' ? { ...m } : m))
    const sameSize = swapped.find((m) => m.id === 'c')
    replaceModels(swapped)
    const afterReplace = filteredModels.value
    expect(afterReplace.map((m) => m.id)).toEqual(['b', 'c', 'a'])
    expect(afterReplace.find((m) => m.id === 'c')).toBe(sameSize)
    // 尺寸变化：排序键改变，缓存必须失效并重新排序
    replaceModels(
      state.models.map((m) => (m.id === 'c' ? { ...m, size: 9999 } : m)),
    )
    expect(filteredModels.value.map((m) => m.id)).toEqual(['c', 'b', 'a'])
  })

  it('收藏优先排序随标注覆盖即时重排（对象引用不变也须失效）', () => {
    state.sortBy = 'favorite'
    state.sortAsc = true
    const before = filteredModels.value.map((m) => m.id)
    expect(before[0]).toBe('a') // 初始唯一收藏
    setMetaOverride('c', { favorite: true, nsfw: false, rating: 0 })
    const ids = filteredModels.value.map((m) => m.id)
    // 收藏组按名称排序：a/c 在前，未收藏的 b 落到最后
    expect(ids.slice(0, 2).sort()).toEqual(['a', 'c'])
    expect(ids[2]).toBe('b')
  })

  it('按分类排序遵循固定分类顺序（checkpoint → vae → lora 依 MODEL_TYPES）', () => {
    state.sortBy = 'type'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b', 'c', 'a'])
  })

  it('typeCounts 从当前模型列表派生', () => {
    expect(typeCounts.value).toEqual({ all: 3, lora: 1, checkpoint: 1, vae: 1 })
  })
})

describe('计数派生缓存（PERF-COUNTS）：无关字段保存不重建整表计数', () => {
  it('tagCounts：仅改备注时复用同一 Map，标签写入新数组后重建', () => {
    const a = makeModel('a', { tags: ['x', 'y'] })
    replaceModels([a, makeModel('b', { tags: ['x'] })])
    const first = tagCounts.value
    expect(first.get('x')).toBe(2)

    // 模拟 saveModelData：元素整体替换，但 tags 数组引用不变 → 复用
    state.models[0] = { ...a, note: '改备注' }
    expect(tagCounts.value).toBe(first)
    expect(tagCounts.value.get('x')).toBe(2)

    // 标签变更（主进程返回新数组）→ 必须重建，旧标签随之消失
    state.models[0] = { ...state.models[0], tags: ['x', 'z'] }
    expect(tagCounts.value).not.toBe(first)
    expect(tagCounts.value.get('x')).toBe(2)
    expect(tagCounts.value.get('y')).toBeUndefined()
    expect(tagCounts.value.get('z')).toBe(1)
  })

  it('tagCounts：标签清空与整表替换同样触发重建，不残留旧计数', () => {
    const a = makeModel('a', { tags: ['x'] })
    replaceModels([a, makeModel('b', { tags: ['x'] })])
    expect(tagCounts.value.get('x')).toBe(2)

    // 单模型标签清空（新空数组）→ 计数减一
    state.models[1] = { ...state.models[1], tags: [] }
    expect(tagCounts.value.get('x')).toBe(1)

    // 整表替换为更短的列表 → 长度判据失配，按新列表重建
    state.models = [a]
    expect(tagCounts.value.get('x')).toBe(1)
  })

  it('typeCounts：非类型字段变化复用同一对象，类型变化后重建', () => {
    replaceModels([
      makeModel('a', { type: 'lora' }),
      makeModel('b', { type: 'checkpoint' }),
    ])
    const first = typeCounts.value
    expect(first).toEqual({ all: 2, lora: 1, checkpoint: 1 })

    // 备注保存（元素换身、type 不变）→ 复用同一对象，侧栏不重渲染
    state.models[0] = { ...state.models[0], note: '改备注' }
    expect(typeCounts.value).toBe(first)

    // 重扫后 type 改变 → 重建并反映新分类
    state.models[0] = { ...state.models[0], type: 'vae' }
    expect(typeCounts.value).not.toBe(first)
    expect(typeCounts.value).toEqual({ all: 2, vae: 1, checkpoint: 1 })
  })
})

describe('派生查找优化（O4）', () => {
  it('selectedModel 按 id O(1) 命中，未知 id 返回 null', () => {
    state.models = [makeModel('a'), makeModel('b')]
    state.selectedId = 'b'
    expect(selectedModel.value?.id).toBe('b')
    state.selectedId = 'missing'
    expect(selectedModel.value).toBeNull()
  })

  it('selectedModel 随元素替换同步（元数据更新后读到新引用字段）', () => {
    state.models = [makeModel('a', { alias: '' })]
    state.selectedId = 'a'
    state.models = [makeModel('a', { alias: '备注名' })]
    expect(selectedModel.value?.alias).toBe('备注名')
  })

  it('multiSelectIdSet 随 ids 同步，has 判断 O(1) 语义与 includes 一致', () => {
    state.multiSelect.ids = ['a', 'b']
    expect(multiSelectIdSet.value.has('a')).toBe(true)
    expect(multiSelectIdSet.value.has('c')).toBe(false)
    state.multiSelect.ids = []
    expect(multiSelectIdSet.value.size).toBe(0)
  })

  it('allFilteredSelected 基于选中集合：全选为 true、部分选中为 false', () => {
    state.models = [makeModel('a'), makeModel('b')]
    state.multiSelect.ids = ['a']
    expect(allFilteredSelected.value).toBe(false)
    state.multiSelect.ids = ['a', 'b']
    expect(allFilteredSelected.value).toBe(true)
    // 列表新增未选中项后自动变回 false
    state.models = [makeModel('a'), makeModel('b'), makeModel('c')]
    expect(allFilteredSelected.value).toBe(false)
  })
})

describe('重复模型检测与筛选（FEAT-1）', () => {
  /** 注入两重复组 + 干扰项：A 组（p1/p2 同哈希，p2 评分更高）、B 组（q1/q2 同哈希）、s 独立。
   * 须经 replaceModels 注入（包 shallowReactive）；s 与 A 组同大小，便于回填同哈希后入组 */
  function seedDupes() {
    replaceModels([
      makeModel('p1', {
        hash: 'a'.repeat(64),
        size: 100,
        mtimeMs: 1,
        rating: 0,
      }),
      makeModel('p2', {
        hash: 'a'.repeat(64),
        size: 100,
        mtimeMs: 2,
        rating: 4,
      }),
      makeModel('q1', { hash: 'b'.repeat(64), size: 50, mtimeMs: 1 }),
      makeModel('q2', { hash: 'b'.repeat(64), size: 50, mtimeMs: 2 }),
      makeModel('s', { hash: '', size: 100 }),
    ])
  }

  it('按哈希分组：仅保留成员数大于 1 的组，冗余空间按 (n-1)×大小 计', () => {
    seedDupes()
    expect(duplicateGroups.value).toHaveLength(2)
    expect(duplicateGroups.value[0]).toMatchObject({
      hash: 'a'.repeat(64),
      wastedBytes: 100,
    })
    expect(duplicateGroups.value[0].models.map((m) => m.id)).toEqual([
      'p1',
      'p2',
    ])
    // 无哈希的独立模型不入组
    expect(duplicateIdSet.value.has('s')).toBe(false)
    expect(duplicateWastedBytes.value).toBe(150)
  })

  it('重复筛选：仅保留组内成员；哈希回填后分组即时出现（渐进可用）', () => {
    seedDupes()
    state.showDuplicatesOnly = true
    expect(filteredModels.value.map((m) => m.id)).toEqual([
      'p1',
      'p2',
      'q1',
      'q2',
    ])

    // 独立模型的哈希经预热完成事件回填为与 p1 相同 → 立即进入重复组
    applyHashUpdate({ active: false, id: 's', hash: 'a'.repeat(64) })
    expect(effectiveModelHash(state.models.find((m) => m.id === 's'))).toBe(
      'a'.repeat(64),
    )
    expect(duplicateGroups.value[0].models.map((m) => m.id)).toEqual([
      'p1',
      'p2',
      's',
    ])
    // a 组 3 成员冗余 2×100，b 组 2 成员冗余 1×50
    expect(duplicateWastedBytes.value).toBe(250)
    expect(filteredModels.value.map((m) => m.id)).toEqual([
      'p1',
      'p2',
      's',
      'q1',
      'q2',
    ])
  })

  it('重复筛选下按哈希稳定排序聚拢同组（组内保持既有排序结果）', () => {
    seedDupes()
    state.showDuplicatesOnly = true
    // mtime 排序制造 A/B 组交错（q2 mtime 3 > p2 2 > q1 1.5 > p1 1）：
    // sortBy=mtime 的基础比较器为「新在前」，sortAsc=true 不翻转 → 纯 mtime
    // 降序为 q2/p2/q1/p1（A/B 交错）；重复筛选下按哈希稳定排序聚拢为
    // a 组（p2/p1）在前、b 组（q2/q1）在后，组内 mtime 降序保持
    replaceModels([
      makeModel('p1', { hash: 'a'.repeat(64), size: 100, mtimeMs: 1 }),
      makeModel('p2', { hash: 'a'.repeat(64), size: 100, mtimeMs: 2 }),
      makeModel('q1', { hash: 'b'.repeat(64), size: 50, mtimeMs: 1.5 }),
      makeModel('q2', { hash: 'b'.repeat(64), size: 50, mtimeMs: 3 }),
    ])
    state.sortBy = 'mtime'
    state.sortAsc = true
    expect(filteredModels.value.map((m) => m.id)).toEqual([
      'p2',
      'p1',
      'q2',
      'q1',
    ])
  })

  it('applyHashUpdate：写覆盖映射且对象引用不变；进行中/未知/同值安全跳过', () => {
    seedDupes()
    const sIdx = 4 // s 为 seedDupes 的最后一个模型
    const before = state.models[sIdx]
    // 进行中事件（active=true）不回填
    applyHashUpdate({ active: true, id: 's', hash: 'c'.repeat(64) })
    expect(effectiveModelHash(state.models[sIdx])).toBe('')
    // 未知 id / 空 hash 忽略
    applyHashUpdate({ active: false, id: 'no-such', hash: 'c'.repeat(64) })
    applyHashUpdate({ active: false, id: 's', hash: '' })
    expect(state.models[sIdx]).toBe(before)
    // 首次回填：O7 写覆盖映射，模型对象保持引用稳定（列表派生不失效）
    applyHashUpdate({ active: false, id: 's', hash: 'c'.repeat(64) })
    expect(state.models[sIdx]).toBe(before)
    expect(state.models[sIdx].hash).toBe('')
    expect(effectiveModelHash(state.models[sIdx])).toBe('c'.repeat(64))
    // 同值幂等：覆盖值不变
    applyHashUpdate({ active: false, id: 's', hash: 'c'.repeat(64) })
    expect(effectiveModelHash(state.models[sIdx])).toBe('c'.repeat(64))
  })

  it('O7 批次：completions 一次回填多个模型，未知/同值项安全跳过且不换对象', () => {
    seedDupes()
    const beforeP1 = state.models[0]
    applyHashUpdate({
      active: false,
      id: '',
      hash: '',
      completions: [
        { id: 'p1', hash: 'c'.repeat(64) },
        { id: 'no-such', hash: 'd'.repeat(64) },
        { id: 'p2', hash: 'a'.repeat(64) }, // 同值
      ],
    })

    expect(state.models[0]).toBe(beforeP1)
    expect(effectiveModelHash(state.models[0])).toBe('c'.repeat(64))
    expect(effectiveModelHash(state.models[1])).toBe('a'.repeat(64))
  })

  it('哈希搜索使用覆盖映射（O7）：无需重扫即可按 hash: 前缀命中', () => {
    seedDupes()
    applyHashUpdate({ active: false, id: 's', hash: 'c'.repeat(64) })
    state.search = `hash:${'c'.repeat(8)}`
    expect(filteredModels.value.map((m) => m.id)).toEqual(['s'])
  })

  it('replaceModels 清理已移除 id 的哈希覆盖（避免陈旧哈希复活）', () => {
    seedDupes()
    applyHashUpdate({ active: false, id: 's', hash: 'c'.repeat(64) })
    expect(effectiveModelHash(state.models[4])).toBe('c'.repeat(64))

    // 移除 s 后再以无哈希对象重新加入：旧覆盖不得复活
    replaceModels(state.models.filter((m) => m.id !== 's'))
    replaceModels([...state.models, makeModel('s', { hash: '' })])
    expect(effectiveModelHash(state.models.find((m) => m.id === 's'))).toBe('')
  })

  it('关闭重复筛选后视图恢复全量（筛选随开关生效与退出）', () => {
    seedDupes()
    state.showDuplicatesOnly = true
    expect(filteredModels.value).toHaveLength(4)
    state.showDuplicatesOnly = false
    expect(filteredModels.value).toHaveLength(5)
  })
})

describe('拼音/模糊搜索（FEAT-07）', () => {
  it('中文全拼、拼音首字母、英文模糊子序列与多 token AND', async () => {
    await ensurePinyinEngine()
    replaceModels([
      makeModel('moon', { name: '月光宝盒' }),
      makeModel('sdxl', { name: 'Stable Diffusion XL' }),
      makeModel('other', { name: '完全无关' }),
    ])

    state.search = 'yueguang'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['moon'])

    state.search = 'ygbh'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['moon'])

    // 拼音域模糊子序列：字符顺序命中即可（允许中间空缺）
    state.search = 'yguang'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['moon'])

    // 英文模糊子序列：sdxl 命中 stable diffusion xl
    state.search = 'sdxl'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['sdxl'])

    // 多 token AND：两个 token 分别精确命中
    state.search = 'diff xl'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['sdxl'])
    state.search = ''
  })

  it('拼音域分片预构建（O2）：按 start/max 推进，已缓存条目跳过', async () => {
    await ensurePinyinEngine()
    const models = [
      makeModel('moon', { name: '月光宝盒' }),
      makeModel('sdxl', { name: 'Stable Diffusion XL' }),
    ]
    const first = prebuildPinyinSearchIndex(models, { start: 0, max: 1 })
    expect(first).toMatchObject({ built: 1, next: 1, done: false })

    const second = prebuildPinyinSearchIndex(models, {
      start: first.next,
      max: 1,
    })
    expect(second).toMatchObject({ built: 1, next: 2, done: true })

    // 已缓存条目不再重复生成（WeakMap 按模型对象引用命中）
    const again = prebuildPinyinSearchIndex(models)
    expect(again).toMatchObject({ built: 0, next: 2, done: true })
  })

  it('引擎就绪后模型列表替换触发空闲预构建（O2）', async () => {
    await ensurePinyinEngine()
    const idleCallbacks = []
    vi.stubGlobal('requestIdleCallback', (cb) => {
      idleCallbacks.push(cb)
      return idleCallbacks.length
    })
    vi.stubGlobal('cancelIdleCallback', vi.fn())

    replaceModels([makeModel('moon', { name: '月光宝盒' })])
    await nextTick()
    expect(idleCallbacks).toHaveLength(1)

    idleCallbacks.shift()()
    // 空闲回调已填充缓存：再次预构建应全部命中，无新建条目
    expect(prebuildPinyinSearchIndex(state.models)).toMatchObject({
      built: 0,
      done: true,
    })
  })

  it('大库冷查询不同步生成全库拼音域：首帧轻量返回，分片构建后补全结果（PERF-PINYIN）', async () => {
    await ensurePinyinEngine()
    // 超过同步兜底上限（400）：冷查询必须走分片构建而非全库同步生成
    const models = Array.from({ length: 1500 }, (_, i) =>
      makeModel(`m${i}`, { name: `模型${i}` }),
    )
    models.push(makeModel('moon', { name: '月光宝盒' }))
    replaceModels(models)
    state.search = 'yueguang'
    // 首帧不等待拼音域生成：尚未建成的模型按未命中处理，不阻塞渲染线程
    expect(filteredModels.value.map((m) => m.id)).toEqual([])
    // 分片构建在后续定时器片内推进，结果经版本号驱动渐进补全
    await vi.waitFor(
      () => {
        expect(filteredModels.value.map((m) => m.id)).toEqual(['moon'])
      },
      { timeout: 5000, interval: 10 },
    )
  })

  it('列表替换后旧列表的拼音分片构建作废，不污染新列表结果（PERF-PINYIN）', async () => {
    await ensurePinyinEngine()
    const oldModels = Array.from({ length: 1500 }, (_, i) =>
      makeModel(`old${i}`, { name: `旧模型${i}` }),
    )
    // 目标模型放在队尾：首个分片结束后仍未建成，确保切换发生在构建中途
    oldModels.push(makeModel('oldmoon', { name: '月光宝盒' }))
    replaceModels(oldModels)
    state.search = 'yueguang'
    expect(filteredModels.value.map((m) => m.id)).toEqual([]) // 登记旧列表分片构建
    await new Promise((resolve) => setTimeout(resolve, 0)) // 让首个分片执行

    // 切库：新列表规模落入同步兜底，立即可命中，旧列表结果不得混入
    replaceModels([makeModel('newmoon', { name: '月光宝盒' })])
    await nextTick()
    expect(filteredModels.value.map((m) => m.id)).toEqual(['newmoon'])
    // 等待若干定时器片：旧列表构建已作废，结果保持稳定
    await new Promise((resolve) => setTimeout(resolve, 60))
    expect(filteredModels.value.map((m) => m.id)).toEqual(['newmoon'])
  })
})

describe('关键词预解析（PERF-KEYWORD：分词与模糊资格提升到模型循环外）', () => {
  /**
   * 分词结果与各 token 的模糊匹配资格是循环不变量，改为在进入模型循环前
   * 由 prepareKeywordSearch 一次算好。本组锁定预解析产出口径（原 tokenMatches
   * 的两道早退：长度阈值 + 形态正则）以及纯中文查询下不经拼音域的端到端行为。
   */
  it('预解析产出整串、token 列表与逐 token 模糊资格', () => {
    const q = prepareKeywordSearch('diff xl 月光 s1')
    expect(q.keyword).toBe('diff xl 月光 s1')
    expect(q.tokens).toEqual(['diff', 'xl', '月光', 's1'])
    // 仅长度达阈值且为英文/数字/连接符形态的 token 才允许回退模糊子序列
    expect(q.fuzzy).toEqual([true, false, false, false])
    expect(q.latin).toBe(true)
  })

  it('形态与长度边界：连接符/点号允许模糊，过短与中文不允许', () => {
    const q = prepareKeywordSearch('a1b sdxl v1.0 x_y 中文词')
    expect(q.tokens).toEqual(['a1b', 'sdxl', 'v1.0', 'x_y', '中文词'])
    expect(q.fuzzy).toEqual([true, true, true, true, false])
    // 长度 2 的英文 token 不达阈值
    expect(prepareKeywordSearch('ab').fuzzy).toEqual([false])
    expect(prepareKeywordSearch('ab').latin).toBe(true)
  })

  it('纯中文查询不启用拉丁判定；空白与空查询 token 为空', () => {
    expect(prepareKeywordSearch('月光').latin).toBe(false)
    expect(prepareKeywordSearch('').tokens).toEqual([])
    expect(prepareKeywordSearch('').fuzzy).toEqual([])
    expect(prepareKeywordSearch('   ').tokens).toEqual([])
  })

  it('中文 token 不回退模糊：是子序列但非子串的汉字不命中（不经拼音域）', () => {
    replaceModels([
      makeModel('moon', { name: '月光宝盒' }),
      makeModel('other', { name: '完全无关' }),
    ])
    // '月盒' 与 '月宝盒' 都是「月光宝盒」的子序列但不是子串：若门禁失效
    // （误对中文启用模糊子序列）即会命中；纯中文查询不查拼音域
    state.search = '月盒'
    expect(filteredModels.value.map((m) => m.id)).toEqual([])
    state.search = '月宝盒'
    expect(filteredModels.value.map((m) => m.id)).toEqual([])
    // 顺序正确则按精确子串命中
    state.search = '月光'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['moon'])
    state.search = ''
  })

  it('多 token AND：全部 token 命中才返回；过短 token 仍按精确子串参与', () => {
    replaceModels([
      makeModel('cyber', { name: '赛博朋克风格' }),
      makeModel('real', { name: '写实摄影风格' }),
    ])
    state.search = '赛博 风格'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['cyber'])
    // 单字 token（长度 1，不达模糊阈值）作为精确子串参与 AND
    state.search = '赛博 风'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['cyber'])
    // 任一 token 未命中即排除
    state.search = '赛博 写实'
    expect(filteredModels.value.map((m) => m.id)).toEqual([])
    state.search = ''
  })

  it('空白查询不过滤任何模型', () => {
    replaceModels([
      makeModel('a', { name: '甲' }),
      makeModel('b', { name: '乙' }),
    ])
    state.search = '   '
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'b'])
    state.search = ''
  })

  it('空查询不登记 pinyinReady 依赖：拼音引擎就绪不使过滤计算失效（PERF-KEYWORD）', () => {
    const prevReady = pinyinReady.value
    pinyinReady.value = false
    try {
      let evaluations = 0
      const query = computed(() => {
        evaluations += 1
        return prepareKeywordSearch('')
      })
      expect(query.value.deferPinyin).toBe(false)
      expect(evaluations).toBe(1)
      // 模拟拼音引擎异步加载完成：若空查询读取过 pinyinReady，computed 会被置脏重算
      pinyinReady.value = true
      expect(query.value.deferPinyin).toBe(false)
      expect(evaluations).toBe(1)
    } finally {
      pinyinReady.value = prevReady
    }
  })
})

describe('可见模型谓词（OPT-03）', () => {
  it('隐藏 NSFW 后：列表、分类计数、标签池、重复分组统一收敛；全库口径保持独立', () => {
    replaceModels([
      makeModel('a', {
        type: 'checkpoint',
        nsfw: false,
        tags: ['公开', '双份'],
        hash: 'h1',
        size: 100,
      }),
      makeModel('b', {
        type: 'lora',
        nsfw: true,
        tags: ['隐藏', '双份'],
        hash: 'h1',
        size: 100,
      }),
      makeModel('c', {
        type: 'vae',
        nsfw: false,
        tags: ['双份'],
        hash: 'h2',
        size: 50,
      }),
      makeModel('d', {
        type: 'vae',
        nsfw: false,
        tags: ['公开', '双份'],
        hash: 'h2',
        size: 50,
      }),
    ])
    const prevHide = state.settings.hideNsfwModels
    state.settings.hideNsfwModels = true
    try {
      expect(visibleModels.value.map((m) => m.id)).toEqual(['a', 'c', 'd'])
      expect(isModelVisible(state.models[1])).toBe(false)
      expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'c', 'd'])
      // 侧栏分类计数不再包含隐藏的 LoRA
      expect(typeCounts.value).toEqual({ all: 3, checkpoint: 1, vae: 2 })
      // 筛选标签池剔除「只属于隐藏模型」的标签；标签管理仍保留全库池
      expect(visibleTags.value).toEqual(['双份', '公开'])
      expect(allTags.value).toEqual(['双份', '公开', '隐藏'])
      // h1 仅剩 1 个可见成员 → 不再构成可见重复；h2 仍为 2 个可见副本
      expect(duplicateGroups.value).toHaveLength(1)
      expect(duplicateGroups.value[0].hash).toBe('h2')
      expect(duplicateGroups.value[0].wastedBytes).toBe(50)
      expect(duplicateWastedBytes.value).toBe(50)
      // 统计页全库口径不受隐藏开关影响
      expect(allDuplicateGroups.value).toHaveLength(2)
      expect(allDuplicateWastedBytes.value).toBe(150)
    } finally {
      state.settings.hideNsfwModels = prevHide
    }
  })
})

describe('可见重复分组逐成员判定（不构建全库可见 id 集合）', () => {
  /**
   * 开关开启时按成员走 isModelVisible 收敛：结果必须与「全库可见 id 集合 +
   * 逐组 has」完全一致，含 wastedBytes 按可见副本重算、仅剩 1 个可见成员的
   * 整组剔除、标注覆盖层即时生效，以及无关模型的标注变化不影响分组结果。
   */
  let prevHide

  beforeEach(() => {
    prevHide = state.settings.hideNsfwModels
    state.settings.hideNsfwModels = true
  })

  afterEach(() => {
    state.settings.hideNsfwModels = prevHide
  })

  it('成员数按可见副本重算 wastedBytes；仅剩 1 个可见成员的整组剔除', () => {
    replaceModels([
      makeModel('a', { nsfw: false, hash: 'h1', size: 100 }),
      makeModel('b', { nsfw: true, hash: 'h1', size: 100 }),
      makeModel('c', { nsfw: false, hash: 'h1', size: 100 }),
      makeModel('d', { nsfw: false, hash: 'h2', size: 50 }),
      makeModel('e', { nsfw: true, hash: 'h2', size: 50 }),
    ])
    // h1：3 成员中 1 个 NSFW → 2 个可见副本，wastedBytes = 100 × 1
    // h2：2 成员中 1 个 NSFW → 仅剩 1 个可见成员，整组剔除
    expect(duplicateGroups.value).toHaveLength(1)
    expect(duplicateGroups.value[0].hash).toBe('h1')
    expect(duplicateGroups.value[0].models.map((m) => m.id)).toEqual(['a', 'c'])
    expect(duplicateGroups.value[0].wastedBytes).toBe(100)
    expect(duplicateWastedBytes.value).toBe(100)
    // 全库口径不受隐藏开关影响
    expect(allDuplicateGroups.value).toHaveLength(2)
  })

  it('标注覆盖层的 NSFW 变更即时生效（对象引用不变）', () => {
    replaceModels([
      makeModel('a', { nsfw: false, hash: 'h1', size: 100 }),
      makeModel('b', { nsfw: false, hash: 'h1', size: 100 }),
    ])
    expect(duplicateGroups.value).toHaveLength(1)
    expect(duplicateGroups.value[0].wastedBytes).toBe(100)
    // b 经覆盖层标记为 NSFW：组内仅剩 1 个可见成员 → 整组剔除
    setMetaOverride('b', { nsfw: true })
    expect(duplicateGroups.value).toHaveLength(0)
    // 取消覆盖后恢复
    setMetaOverride('b', { nsfw: false })
    expect(duplicateGroups.value).toHaveLength(1)
  })

  it('无关模型（非重复组成员）的标注变化不改变分组结果', () => {
    replaceModels([
      makeModel('a', { nsfw: false, hash: 'h1', size: 100 }),
      makeModel('b', { nsfw: false, hash: 'h1', size: 100 }),
      makeModel('solo', { nsfw: false, hash: 'h9', size: 10 }),
    ])
    const before = duplicateGroups.value.map((g) => ({
      hash: g.hash,
      ids: g.models.map((m) => m.id),
      wastedBytes: g.wastedBytes,
    }))
    expect(before).toEqual([{ hash: 'h1', ids: ['a', 'b'], wastedBytes: 100 }])
    // 唯一哈希的模型不在任何重复组内：其可见性变化不得影响分组
    setMetaOverride('solo', { nsfw: true })
    expect(
      duplicateGroups.value.map((g) => ({
        hash: g.hash,
        ids: g.models.map((m) => m.id),
        wastedBytes: g.wastedBytes,
      })),
    ).toEqual(before)
  })

  it('关闭隐藏开关时与全库分组一致（含对象引用复用）', () => {
    replaceModels([
      makeModel('a', { nsfw: false, hash: 'h1', size: 100 }),
      makeModel('b', { nsfw: true, hash: 'h1', size: 100 }),
    ])
    // 开关开启：h1 仅剩 a 一个可见成员 → 整组剔除
    expect(duplicateGroups.value).toHaveLength(0)
    state.settings.hideNsfwModels = false
    // 开关关闭：直接复用全库分组（同一引用，零额外分配）
    expect(duplicateGroups.value).toBe(allDuplicateGroups.value)
    expect(duplicateGroups.value[0].models.map((m) => m.id)).toEqual(['a', 'b'])
    // 重新开启后按可见成员收敛：h1 仅剩 a 一个可见成员 → 整组剔除
    state.settings.hideNsfwModels = true
    expect(duplicateGroups.value).toHaveLength(0)
  })
})

describe('重复分组对哈希覆盖的失效语义（版本号依赖，逐条写入口锁定）', () => {
  /**
   * allDuplicateGroups 改为「登记一次版本号依赖 + 裸映射读取」后，覆盖映射的
   * 每一条写入路径都必须递增版本号，否则分组会静默陈旧。本组逐条锁定：
   * 新增覆盖、覆盖已有 id（响应式映射的 SET 路径，size/ITERATE_KEY 依赖无法
   * 覆盖）、定向删除、整体清空、replaceModels 剪枝、applyModelDelta 移除。
   */
  beforeEach(() => {
    clearHashOverrides()
  })

  afterEach(() => {
    clearHashOverrides()
  })

  it('新增覆盖后分组重算（ADD 路径）', () => {
    replaceModels([
      makeModel('a', { hash: 'h1', size: 100 }),
      makeModel('b', { hash: 'h2', size: 100 }),
    ])
    expect(allDuplicateGroups.value).toHaveLength(0)
    setHashOverride('a', 'h2')
    expect(allDuplicateGroups.value).toHaveLength(1)
    expect(allDuplicateGroups.value[0].models.map((m) => m.id)).toEqual([
      'a',
      'b',
    ])
  })

  it('覆盖已有 id 的哈希变更后分组重算（SET 路径）', () => {
    replaceModels([
      makeModel('a', { hash: 'h1', size: 100 }),
      makeModel('b', { hash: 'h2', size: 100 }),
    ])
    setHashOverride('a', 'h2')
    expect(allDuplicateGroups.value).toHaveLength(1)
    // a 已有覆盖条目：改写其值属于 SET（键数不变），仍必须触发重算
    setHashOverride('a', 'h1')
    expect(allDuplicateGroups.value).toHaveLength(0)
  })

  it('定向清理覆盖后分组重算（DELETE 路径）', () => {
    replaceModels([
      makeModel('a', { hash: '', size: 100 }),
      makeModel('b', { hash: '', size: 100 }),
      makeModel('c', { hash: '', size: 100 }),
    ])
    setHashOverride('a', 'h1')
    setHashOverride('b', 'h1')
    setHashOverride('c', 'h1')
    expect(allDuplicateGroups.value[0].models.map((m) => m.id)).toEqual([
      'a',
      'b',
      'c',
    ])
    // 逐个删除：c 回退模型自带空哈希 → 不再计入分组
    clearHashOverrides(['c'])
    expect(allDuplicateGroups.value[0].models.map((m) => m.id)).toEqual([
      'a',
      'b',
    ])
    clearHashOverrides(['b'])
    // 仅剩 a 一个成员 → 不构成重复
    expect(allDuplicateGroups.value).toHaveLength(0)
  })

  it('整体清空覆盖后分组重算（CLEAR 路径）', () => {
    replaceModels([
      makeModel('a', { hash: 'h1', size: 100 }),
      makeModel('b', { hash: '', size: 100 }),
    ])
    setHashOverride('b', 'h1')
    expect(allDuplicateGroups.value).toHaveLength(1)
    clearHashOverrides()
    // b 回退空哈希 → 不再构成重复
    expect(allDuplicateGroups.value).toHaveLength(0)
  })

  it('replaceModels 剪枝已移除 id 的覆盖后分组重算，且覆盖不复活', () => {
    replaceModels([
      makeModel('a', { hash: '', size: 100 }),
      makeModel('b', { hash: '', size: 100 }),
    ])
    setHashOverride('a', 'h1')
    setHashOverride('b', 'h1')
    expect(allDuplicateGroups.value).toHaveLength(1)
    // 整体替换为只含 a 的列表：b 的覆盖被剪枝
    replaceModels([makeModel('a', { hash: '', size: 100 })])
    expect(allDuplicateGroups.value).toHaveLength(0)
    // b 重新回到列表时其覆盖不得复活
    replaceModels([
      makeModel('a', { hash: '', size: 100 }),
      makeModel('b', { hash: '', size: 100 }),
    ])
    expect(allDuplicateGroups.value).toHaveLength(0)
  })

  it('applyModelDelta 移除条目时同步清理覆盖并重算', () => {
    replaceModels([
      makeModel('a', { hash: '', size: 100 }),
      makeModel('b', { hash: '', size: 100 }),
      makeModel('c', { hash: '', size: 100 }),
    ])
    setHashOverride('a', 'h1')
    setHashOverride('b', 'h1')
    setHashOverride('c', 'h1')
    expect(allDuplicateGroups.value[0].models.map((m) => m.id)).toEqual([
      'a',
      'b',
      'c',
    ])
    applyModelDelta({ remove: ['c'] })
    expect(allDuplicateGroups.value[0].models.map((m) => m.id)).toEqual([
      'a',
      'b',
    ])
  })

  it('批量读取入口与逐模型读取口径一致（覆盖优先、回退自带值）', () => {
    replaceModels([
      makeModel('a', { hash: 'own-a' }),
      makeModel('b', { hash: 'own-b' }),
      makeModel('c', { hash: '' }),
    ])
    setHashOverride('a', 'override-a')
    const read = effectiveModelHashBatchReader()
    for (const m of state.models) {
      expect(read(m)).toBe(effectiveModelHash(m))
    }
    expect(read(state.models[0])).toBe('override-a')
    expect(read(state.models[1])).toBe('own-b')
    expect(read(state.models[2])).toBe('')
    // 空模型与逐模型读取同一兜底
    expect(read(null)).toBe(effectiveModelHash(null))
    expect(read(undefined)).toBe('')
  })
})

describe('疑似损坏筛选（FEAT-01）', () => {
  it('仅保留 suspect=true 的模型；关闭后恢复全量；可与搜索语法叠加', () => {
    replaceModels([
      makeModel('ok', { suspect: false, name: '正常' }),
      makeModel('bad', { suspect: true, name: '损坏A' }),
      makeModel('truncated', { suspect: true, name: '损坏B' }),
    ])
    state.showSuspectOnly = true
    expect(filteredModels.value.map((m) => m.id)).toEqual(['bad', 'truncated'])
    // 与 broken:yes 搜索语法同语义：叠加后结果不变
    state.search = 'broken:yes'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['bad', 'truncated'])
    state.search = ''
    state.showSuspectOnly = false
    expect(filteredModels.value).toHaveLength(3)
  })
})

describe('排序结果缓存失效边界（O12 热路径锁定）', () => {
  /**
   * 缓存复用是列表性能的关键路径（PERF-SORT）：命中时跳过 O(n log n) 的
   * 中文 Collator 比较，但复用判定漏掉任一「会影响顺序」的输入都会让列表
   * 陈旧。本组用可观测行为锁定判定的四条失效边界，避免后续新增排序键或
   * 筛选条件时静默破坏正确性。
   */
  beforeEach(() => {
    replaceModels([
      makeModel('a', { name: 'A', rating: 1, size: 300, favorite: false }),
      makeModel('b', { name: 'B', rating: 5, size: 100, favorite: true }),
      makeModel('c', { name: 'C', rating: 3, size: 200, favorite: false }),
    ])
  })

  it('排序键变化后立即反映到顺序（不命中旧缓存）', () => {
    state.sortBy = 'name'
    state.sortAsc = true
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'b', 'c'])
    // 按评分：固定语义（高分恒在前，不响应方向）
    state.sortBy = 'rating'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b', 'c', 'a'])
    // 按大小：比较器恒为「大在前」，sortAsc=true 即默认
    state.sortBy = 'size'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'c', 'b'])
    // 方向翻转后顺序反转（可方向排序的键）
    state.sortAsc = false
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b', 'c', 'a'])
  })

  it('模型对象整体替换且键值不变时顺序一致（复用路径不产生顺序漂移）', () => {
    state.sortBy = 'size'
    state.sortAsc = true
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'c', 'b'])
    // 模拟缩略图/封面回填：同 id、同排序键，但对象引用整体替换
    replaceModels([
      makeModel('a', { name: 'A', rating: 1, size: 300, alias: '新别名A' }),
      makeModel('b', { name: 'B', rating: 5, size: 100, alias: '新别名B' }),
      makeModel('c', { name: 'C', rating: 3, size: 200, alias: '新别名C' }),
    ])
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'c', 'b'])
    // 物化的是当前数组的新对象（不是缓存里滞留的旧对象）
    expect(filteredModels.value[0].alias).toBe('新别名A')
  })

  it('排序键值原地变化后顺序更新（标注改动覆盖缓存）', () => {
    state.sortBy = 'rating'
    state.sortAsc = true
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b', 'c', 'a'])
    // 评分经覆盖映射生效：a 升到 5 分后与 b 并列，同分按名称
    setMetaOverride('a', { rating: 5 })
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'b', 'c'])
  })

  it('筛选集合变化后顺序与集合同步（搜索/分类组合）', () => {
    replaceModels([
      makeModel('a', { name: 'A', size: 300, alias: '赛博朋克' }),
      makeModel('b', { name: 'B', size: 100, alias: '写实风格' }),
      makeModel('c', { name: 'C', size: 200, alias: '水墨山水' }),
    ])
    state.sortBy = 'size'
    state.sortAsc = true
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'c', 'b'])
    state.search = '写实'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b'])
    state.search = ''
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'c', 'b'])
  })

  it('重复聚拢开关切换后集合与顺序按哈希分组（缓存按 duplicates 维度失效）', () => {
    replaceModels([
      makeModel('a', { name: 'A', size: 100, hash: 'h1' }),
      makeModel('b', { name: 'B', size: 100, hash: 'h1' }),
      makeModel('c', { name: 'C', size: 200, hash: 'h2' }),
    ])
    state.sortBy = 'name'
    state.sortAsc = true
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'b', 'c'])
    // 仅重复项：唯一哈希的 c 不再命中；同组成员相邻
    state.showDuplicatesOnly = true
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'b'])
    state.showDuplicatesOnly = false
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'b', 'c'])
  })
})

describe('排序键分量比对（标量位 + 名称位，不物化键串）', () => {
  /**
   * 排序键只用于缓存复用判定，拆成标量位与名称位后必须与原「拼接串相等」
   * 语义完全一致：名称参与比较的五种方式（最近使用/使用次数/收藏/评分/分类）
   * 在名称变化时必须失效重排，标量变化同样必须失效；数值位方式
   * （大小/修改时间/添加时间）的比较器不含名称，名称变化不得引入顺序漂移。
   */
  beforeEach(() => {
    state.sortAsc = true
    state.showDuplicatesOnly = false
  })

  it('名称位变化使缓存失效：同分按名称重排（rating）', () => {
    replaceModels([
      makeModel('a', { name: 'B', rating: 3 }),
      makeModel('b', { name: 'A', rating: 3 }),
    ])
    state.sortBy = 'rating'
    // 同分按名称：A 在前
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b', 'a'])
    // 仅名称互换、标量（评分）与 id 均不变：必须识别为键已变化并重排
    replaceModels([
      makeModel('a', { name: 'A', rating: 3 }),
      makeModel('b', { name: 'B', rating: 3 }),
    ])
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'b'])
  })

  it('名称位变化使缓存失效：同收藏态按名称重排（favorite）', () => {
    replaceModels([
      makeModel('a', { name: 'B', favorite: false }),
      makeModel('b', { name: 'A', favorite: false }),
    ])
    state.sortBy = 'favorite'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b', 'a'])
    replaceModels([
      makeModel('a', { name: 'A', favorite: false }),
      makeModel('b', { name: 'B', favorite: false }),
    ])
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'b'])
  })

  it('名称位变化使缓存失效：同使用次数按名称重排（openCount）', () => {
    replaceModels([
      makeModel('a', { name: 'B', openCount: 2 }),
      makeModel('b', { name: 'A', openCount: 2 }),
    ])
    state.sortBy = 'openCount'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b', 'a'])
    replaceModels([
      makeModel('a', { name: 'A', openCount: 2 }),
      makeModel('b', { name: 'B', openCount: 2 }),
    ])
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'b'])
  })

  it('名称位变化使缓存失效：同最近使用时间按名称重排（lastOpened）', () => {
    const at = 1_700_000_000_000
    replaceModels([
      makeModel('a', { name: 'B', lastOpenedAt: at }),
      makeModel('b', { name: 'A', lastOpenedAt: at }),
    ])
    state.sortBy = 'lastOpened'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b', 'a'])
    replaceModels([
      makeModel('a', { name: 'A', lastOpenedAt: at }),
      makeModel('b', { name: 'B', lastOpenedAt: at }),
    ])
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'b'])
  })

  it('名称位变化使缓存失效：同分类内按名称重排（type）', () => {
    replaceModels([
      makeModel('a', { name: 'B', type: 'lora' }),
      makeModel('b', { name: 'A', type: 'lora' }),
    ])
    state.sortBy = 'type'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b', 'a'])
    replaceModels([
      makeModel('a', { name: 'A', type: 'lora' }),
      makeModel('b', { name: 'B', type: 'lora' }),
    ])
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'b'])
  })

  it('标量位变化使缓存失效（rating 经覆盖映射）', () => {
    replaceModels([
      makeModel('a', { name: 'A', rating: 1 }),
      makeModel('b', { name: 'B', rating: 5 }),
    ])
    state.sortBy = 'rating'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b', 'a'])
    setMetaOverride('a', { rating: 5 })
    // 同分按名称：A 在前
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'b'])
  })

  it('数值位方式不引入名称依赖：名称变化不产生顺序漂移（size/mtime/added）', () => {
    for (const sortBy of ['size', 'mtime', 'added']) {
      replaceModels([
        makeModel('a', { name: 'B', size: 300, mtimeMs: 300, ctimeMs: 300 }),
        makeModel('b', { name: 'A', size: 100, mtimeMs: 100, ctimeMs: 100 }),
      ])
      state.sortBy = sortBy
      const before = filteredModels.value.map((m) => m.id)
      expect(before, sortBy).toEqual(['a', 'b'])
      // 名称互换：比较器不含名称，稳定排序保持输入顺序，不得重排
      replaceModels([
        makeModel('a', { name: 'A', size: 300, mtimeMs: 300, ctimeMs: 300 }),
        makeModel('b', { name: 'B', size: 100, mtimeMs: 100, ctimeMs: 100 }),
      ])
      expect(
        filteredModels.value.map((m) => m.id),
        sortBy,
      ).toEqual(before)
    }
  })

  it('未知分类的 type 标量位为 undefined：同组按名称排序且不抛错', () => {
    replaceModels([
      makeModel('a', { name: 'B', type: 'unknown-kind' }),
      makeModel('b', { name: 'A', type: 'unknown-kind' }),
    ])
    state.sortBy = 'type'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b', 'a'])
    replaceModels([
      makeModel('a', { name: 'A', type: 'unknown-kind' }),
      makeModel('b', { name: 'B', type: 'unknown-kind' }),
    ])
    expect(filteredModels.value.map((m) => m.id)).toEqual(['a', 'b'])
  })

  it('对象整体替换且两分量均未变时仍命中复用（物化取新对象）', () => {
    replaceModels([
      makeModel('a', { name: 'A', rating: 3, alias: '旧A' }),
      makeModel('b', { name: 'B', rating: 5, alias: '旧B' }),
    ])
    state.sortBy = 'rating'
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b', 'a'])
    replaceModels([
      makeModel('a', { name: 'A', rating: 3, alias: '新A' }),
      makeModel('b', { name: 'B', rating: 5, alias: '新B' }),
    ])
    expect(filteredModels.value.map((m) => m.id)).toEqual(['b', 'a'])
    expect(filteredModels.value[0].alias).toBe('新B')
  })
})
