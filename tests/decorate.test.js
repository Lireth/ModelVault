import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import fs from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import { fakeUserData } from './setup'

/**
 * decorate.js 装饰管线单元测试（D2：IPC 层最大模块此前无直接测试）。
 * 依赖（thumbs/safetensors/scanner sidecar/协议 URL）均用真实实现 + 临时目录：
 * - 缩略图走 getThumbPathDeferred 未命中路径（返回 ''，登记后台任务，先用原图 URL）
 * - 元数据装饰合并（收藏/评分/别名/参数）与 checkpoint 自动基底分类
 * - 多封面校验：丢失的封面文件被过滤，默认封面回退 sidecar 预览图
 * - 增量装饰缓存：mtime 与元数据签名未变时复用结果对象
 * - 取消信号传播（AbortError）
 */

vi.mock('electron', () => ({
  app: { getPath: vi.fn(() => fakeUserData), isPackaged: true },
}))

// 缩略图渲染（P2 改造后经隐藏渲染进程）在测试中打桩：
// 模拟「可缩放大图 → 返回 JPEG 字节」，使缩略图链路真实走完落盘路径
vi.mock('../src/main/services/thumb-renderer', () => ({
  renderThumbJpeg: vi.fn(),
  renderThumbFromPath: vi.fn(),
  destroyThumbRenderer: vi.fn(),
  setThumbRenderTimeoutForTests: vi.fn(),
}))

// scanner 侧 sidecar 纯函数保持真实实现；findSidecarText 单独可控，
// 用于在 await 间隙注入并发用户保存（E3 竞态回归）
vi.mock('../src/main/services/scanner.js', async (importOriginal) => {
  const actual = await importOriginal()
  return { ...actual, findSidecarText: vi.fn() }
})

import {
  computeDecorateCacheLimit,
  decorateModels,
  estimateDecorateEntryBytes,
  metaSignature,
  primeHeaderInfoCache,
  resolveCoverSafe,
  setDecorateCachePolicyForTests,
  startThumbDrain,
  clearDeferredOwners,
  trackDeferredOwner,
} from '../src/main/ipc/models/decorate'
import {
  awaitThumbDrain,
  decorateCache,
  getDecorateCacheBytesForTests,
  getDecorateCacheLimit,
  getThumbDrainPromise,
  resetDecorateCache,
  setDecorateCacheBudgetForTests,
} from '../src/main/services/decorate/state'
import { createSidecarDirListings } from '../src/main/services/decorate/facts'
import {
  loadData,
  setDataRoot,
  getModelMeta,
  setModelMeta,
  DATA_DIR,
  COVERS_DIR,
} from '../src/main/services/store'
import { findSidecarText, sidecarFilesFor } from '../src/main/services/scanner'
import { clearDeferredJobs } from '../src/main/services/thumbs'
import * as thumbsModule from '../src/main/services/thumbs'
import { renderThumbFromPath } from '../src/main/services/thumb-renderer'
import logger from '../src/main/logger'

const PNG_MAGIC = Buffer.from([
  0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13,
])

let root
const roots = []

/** 构造扫描产出的模型对象（与 scanner.js 输出字段一致） */
function makeModel(id, overrides = {}) {
  return {
    id,
    name: path.basename(id, path.extname(id)),
    ext: path.extname(id),
    relDir: '',
    folder: root,
    type: 'checkpoint',
    size: 10,
    mtimeMs: 1000,
    ...overrides,
  }
}

beforeEach(async () => {
  root = await fs.mkdtemp(path.join(os.tmpdir(), 'modelvault-decorate-'))
  roots.push(root)
  setDataRoot(root)
  await loadData()
  setDecorateCachePolicyForTests()
  resetDecorateCache(root)
})

afterEach(async () => {
  setDecorateCachePolicyForTests()
  resetDecorateCache(null)
  for (const dir of roots) {
    await fs.rm(dir, { recursive: true, force: true }).catch(() => {})
  }
})

describe('decorateModels 元数据装饰', () => {
  it('合并元数据标注；checkpoint 未手动标注时自动标记基底模型', async () => {
    const abs = path.join(root, 'a.safetensors')
    await fs.writeFile(abs, 'x')
    setModelMeta(abs, {
      alias: '我的模型',
      note: '备注',
      favorite: true,
      nsfw: true,
      rating: 4,
      triggerWords: 'trigger-a',
      params: { steps: 28, cfgMin: 4, cfgMax: 12, sampler: 'euler' },
    })

    const [decorated] = await decorateModels([makeModel(abs)])
    expect(decorated.alias).toBe('我的模型')
    expect(decorated.note).toBe('备注')
    expect(decorated.favorite).toBe(true)
    expect(decorated.nsfw).toBe(true)
    expect(decorated.rating).toBe(4)
    expect(decorated.triggerWords).toBe('trigger-a')
    expect(decorated.params.steps).toBe(28)
    expect(decorated.subCategory).toBe('base')
    // 无封面且无 sidecar 预览图：cover 为空
    expect(decorated.cover).toBe('')
    expect(decorated.hasManualCover).toBe(false)
  })

  it('OPT-02：头部完好但数据区越过文件末尾时标记 suspect（截断检测）', async () => {
    // 头部声明数据区到 16 字节末尾，实际只写 4 字节数据——下载中断的典型形态
    const header = JSON.stringify({
      __metadata__: { 'modelspec.title': '截断模型' },
      'model.weight': { dtype: 'F32', shape: [2, 2], data_offsets: [0, 16] },
    })
    const lenBuf = Buffer.alloc(8)
    lenBuf.writeUInt32LE(Buffer.byteLength(header), 0)
    const abs = path.join(root, 'truncated.safetensors')
    await fs.writeFile(
      abs,
      Buffer.concat([lenBuf, Buffer.from(header), Buffer.alloc(4)]),
    )
    const stat = await fs.stat(abs)

    const [decorated] = await decorateModels([
      makeModel(abs, { size: stat.size, mtimeMs: stat.mtimeMs }),
    ])
    // 修复前：头部可解析 → 走成功路径，suspect 恒为 false（漏报）
    expect(decorated.suspect).toBe(true)
    // autoInfo 本身仍产出（头部完好），标题可读
    expect(decorated.autoInfo.title).toBe('截断模型')
  })

  it('OPT-02：数据区完整落在文件内时不误报 suspect', async () => {
    const header = JSON.stringify({
      'model.weight': { dtype: 'F32', shape: [2, 2], data_offsets: [0, 16] },
    })
    const lenBuf = Buffer.alloc(8)
    lenBuf.writeUInt32LE(Buffer.byteLength(header), 0)
    const abs = path.join(root, 'complete.safetensors')
    await fs.writeFile(
      abs,
      Buffer.concat([lenBuf, Buffer.from(header), Buffer.alloc(16)]),
    )
    const stat = await fs.stat(abs)

    const [decorated] = await decorateModels([
      makeModel(abs, { size: stat.size, mtimeMs: stat.mtimeMs }),
    ])
    // 8 + headerLen + 16 == 实际体积：恰好在边界内为健康
    expect(decorated.suspect).toBe(false)
    expect(decorated.autoInfo.expectedMinBytes).toBe(stat.size)
  })

  it('多封面校验：丢失文件被过滤，默认封面回退第一张有效封面', async () => {
    const abs = path.join(root, 'b.safetensors')
    await fs.writeFile(abs, 'x')
    const coversDir = path.join(root, DATA_DIR, COVERS_DIR)
    await fs.mkdir(coversDir, { recursive: true })
    const existsAbs = path.join(coversDir, 'exists.png')
    await fs.writeFile(existsAbs, PNG_MAGIC)
    setModelMeta(abs, {
      cover: `${DATA_DIR}/${COVERS_DIR}/exists.png`,
      covers: [
        `${DATA_DIR}/${COVERS_DIR}/exists.png`,
        `${DATA_DIR}/${COVERS_DIR}/gone.png`,
      ],
    })

    const [decorated] = await decorateModels([makeModel(abs)])
    // gone.png 不存在被过滤，仅保留有效封面
    expect(decorated.covers.map((c) => c.rel)).toEqual([
      `${DATA_DIR}/${COVERS_DIR}/exists.png`,
    ])
    expect(decorated.hasManualCover).toBe(true)
    // 缩略图未命中：登记后台任务，先用原图 URL
    expect(decorated.cover).toBe(existsAbs)
    expect(decorated.coverUrl).toContain('mvimg://local/')
    expect(decorated.thumbDeferred).toBeUndefined()
  })

  it('无元数据模型不产生封面，字段取安全默认值', async () => {
    const abs = path.join(root, 'c.ckpt')
    await fs.writeFile(abs, 'x')
    const [decorated] = await decorateModels([
      makeModel(abs, { type: 'other', ext: '.ckpt' }),
    ])
    expect(decorated.cover).toBe('')
    expect(decorated.favorite).toBe(false)
    expect(decorated.rating).toBe(0)
    expect(decorated.subCategory).toBe('')
    expect(decorated.autoInfo).toBeNull()
  })

  it('自动标签合成：lora 的文件夹标签优先于元数据标签', async () => {
    const abs = path.join(root, 'role-lora.safetensors')
    await fs.writeFile(abs, 'x')
    setModelMeta(abs, { subCategory: 'style' })
    const model = makeModel(abs, { type: 'lora', folderSubCategory: 'role' })
    const [decorated] = await decorateModels([model])
    expect(decorated.subCategory).toBe('role')
  })

  it('自动标签合成：lora 无文件夹标签时回退元数据标签（Civitai 分配结果保留）', async () => {
    const abs = path.join(root, 'style-lora.safetensors')
    await fs.writeFile(abs, 'x')
    setModelMeta(abs, { subCategory: 'style' })
    const model = makeModel(abs, { type: 'lora', folderSubCategory: '' })
    const [decorated] = await decorateModels([model])
    expect(decorated.subCategory).toBe('style')
  })

  it('自动标签合成：非 lora 类型忽略文件夹标签（checkpoint 仍自动 base）', async () => {
    const abs = path.join(root, 'ck.safetensors')
    await fs.writeFile(abs, 'x')
    const model = makeModel(abs, {
      type: 'checkpoint',
      folderSubCategory: 'role',
    })
    const [decorated] = await decorateModels([model])
    expect(decorated.subCategory).toBe('base')
  })

  it('增量缓存：mtime 与元数据签名未变时复用上次装饰结果', async () => {
    const abs = path.join(root, 'd.safetensors')
    await fs.writeFile(abs, 'x')
    setModelMeta(abs, { alias: '缓存命中' })
    const model = makeModel(abs)
    const [first] = await decorateModels([model])
    const [second] = await decorateModels([{ ...model }])
    // 同一对象引用：命中路径零文件 IO 直接复用
    expect(second).toBe(first)
    // 元数据变化后签名失效，重新装饰产生新对象
    setModelMeta(abs, { alias: '修改后' })
    const [third] = await decorateModels([{ ...model }])
    expect(third).not.toBe(first)
    expect(third.alias).toBe('修改后')
  })

  it('IDX-REUSE：索引头部快照在 mtime/size 一致时复用，不读取文件头', async () => {
    // 文件刻意不存在：若仍走 readSafetensorsInfo/健康检查，autoInfo 必为 null
    // 且 suspect=true；命中快照则直接返回索引中的解析结果
    const abs = path.join(root, 'indexed-missing.safetensors')
    primeHeaderInfoCache([
      {
        id: abs,
        ext: '.safetensors',
        size: 123,
        mtimeMs: 1000,
        autoInfo: { title: '索引头信息', expectedMinBytes: 100 },
        suspect: false,
      },
    ])
    const [decorated] = await decorateModels([
      makeModel(abs, { size: 123, mtimeMs: 1000 }),
    ])
    expect(decorated.autoInfo.title).toBe('索引头信息')
    expect(decorated.suspect).toBe(false)
  })

  it('IDX-REUSE：mtime 变化时快照失效并回退完整解析', async () => {
    const abs = path.join(root, 'indexed-stale.safetensors')
    primeHeaderInfoCache([
      {
        id: abs,
        ext: '.safetensors',
        size: 123,
        mtimeMs: 1000,
        autoInfo: { title: '旧头信息' },
        suspect: false,
      },
    ])
    const [decorated] = await decorateModels([
      makeModel(abs, { size: 123, mtimeMs: 2000 }),
    ])
    // 文件不存在且快照已失效：完整解析失败，按损坏处理
    expect(decorated.autoInfo).toBeNull()
    expect(decorated.suspect).toBe(true)
  })

  it('IDX-REUSE：切库清空快照；快照仍按 expectedMinBytes 复核截断', async () => {
    const stalePath = path.join(root, 'indexed-reset.safetensors')
    primeHeaderInfoCache([
      {
        id: stalePath,
        ext: '.safetensors',
        size: 123,
        mtimeMs: 1000,
        autoInfo: { title: '待清空' },
        suspect: false,
      },
    ])
    resetDecorateCache(root)
    const [afterReset] = await decorateModels([
      makeModel(stalePath, { size: 123, mtimeMs: 1000 }),
    ])
    expect(afterReset.autoInfo).toBeNull()

    // 快照声明的数据区超过当前文件体积：即使索引标记健康也必须重新判为损坏
    const truncated = path.join(root, 'indexed-truncated.safetensors')
    primeHeaderInfoCache([
      {
        id: truncated,
        ext: '.safetensors',
        size: 123,
        mtimeMs: 1000,
        autoInfo: { title: '截断', expectedMinBytes: 200 },
        suspect: false,
      },
    ])
    const [decorated] = await decorateModels([
      makeModel(truncated, { size: 123, mtimeMs: 1000 }),
    ])
    expect(decorated.suspect).toBe(true)
  })

  it('缓存命中的缩略图引用失效时丢弃缓存重建；引用有效时照常复用（A6）', async () => {
    const abs = path.join(root, 'thumb-stale.safetensors')
    await fs.writeFile(abs, 'x')
    setModelMeta(abs, { alias: '缓存' })
    const model = makeModel(abs)
    const [first] = await decorateModels([model])
    const entry = decorateCache.get(abs)
    expect(entry).toBeTruthy()

    // 模拟 thumbs 目录被外部清空/备份恢复替换后的陈旧缓存：引用不存在的缩略图
    entry.thumbPath = path.join(root, DATA_DIR, 'thumbs', 'ghost.jpg')
    entry.decorated.coverUrl = 'mvimg://stale'
    const [second] = await decorateModels([{ ...model }])
    // 命中探针发现引用失效：缓存被丢弃，完整重建产生新对象（坏图自愈）
    expect(second).not.toBe(first)
    expect(decorateCache.get(abs).thumbPath).toBe('')

    // 引用有效（缩略图真实存在）时命中路径照常复用缓存对象
    const thumbsDir = path.join(root, DATA_DIR, 'thumbs')
    await fs.mkdir(thumbsDir, { recursive: true })
    const realThumb = path.join(thumbsDir, 'real.jpg')
    await fs.writeFile(realThumb, 't')
    const entry2 = decorateCache.get(abs)
    entry2.thumbPath = realThumb
    entry2.decorated.coverUrl = 'mvimg://real'
    const [third] = await decorateModels([{ ...model }])
    expect(third).toBe(entry2.decorated)
  })

  // OPT-22 扩展：快照命中时缓存命中路径不再逐封面 fs.access
  it('thumbs 快照命中时缓存路径零 fs.access（每模型探测 1→0）', async () => {
    const abs = path.join(root, 'snap-hit.safetensors')
    await fs.writeFile(abs, 'x')
    const model = makeModel(abs)
    await decorateModels([model])
    const entry = decorateCache.get(abs)
    expect(entry).toBeTruthy()
    const thumbsDir = path.join(root, DATA_DIR, 'thumbs')
    await fs.mkdir(thumbsDir, { recursive: true })
    const realThumb = path.join(thumbsDir, 'snap.jpg')
    await fs.writeFile(realThumb, 't')
    entry.thumbPath = realThumb
    entry.decorated.coverUrl = 'mvimg://snap'

    const accessSpy = vi.spyOn(fs, 'access')
    try {
      const [second] = await decorateModels([{ ...model }])
      expect(second).toBe(entry.decorated)
      // 旧实现：每个封面 1 次 access；快照命中后本批次零系统调用
      expect(accessSpy).not.toHaveBeenCalled()
    } finally {
      accessSpy.mockRestore()
    }
  })

  // OPT-22 扩展：快照未命中回退原探测路径（缺失仍自愈）
  it('thumbs 快照未命中时回退 fs.access，缺失引用仍触发重建', async () => {
    const abs = path.join(root, 'snap-miss.safetensors')
    await fs.writeFile(abs, 'x')
    await fs.writeFile(path.join(root, 'snap-miss.preview.png'), 'p')
    const model = makeModel(abs)
    const [first] = await decorateModels([model])
    const entry = decorateCache.get(abs)
    const ghost = path.join(root, DATA_DIR, 'thumbs', 'ghost.jpg')
    entry.thumbPath = ghost
    entry.decorated.coverUrl = 'mvimg://stale'

    const accessSpy = vi.spyOn(fs, 'access')
    try {
      const [second] = await decorateModels([{ ...model }])
      expect(second).not.toBe(first)
      expect(decorateCache.get(abs).thumbPath).toBe('')
      expect(accessSpy.mock.calls.some(([p]) => p === ghost)).toBe(true)
    } finally {
      accessSpy.mockRestore()
    }
  })

  // OPT-22 扩展：目录被清空（readdir ENOENT）时降级并按缺失自愈
  it('thumbs 目录在扫描前被清空时降级探测并自愈', async () => {
    const abs = path.join(root, 'snap-wiped.safetensors')
    await fs.writeFile(abs, 'x')
    const model = makeModel(abs)
    await decorateModels([model])
    const entry = decorateCache.get(abs)
    const thumbsDir = path.join(root, DATA_DIR, 'thumbs')
    await fs.mkdir(thumbsDir, { recursive: true })
    const realThumb = path.join(thumbsDir, 'wiped.jpg')
    await fs.writeFile(realThumb, 't')
    entry.thumbPath = realThumb
    entry.decorated.coverUrl = 'mvimg://wiped'
    const [reused] = await decorateModels([{ ...model }])
    expect(reused).toBe(entry.decorated)

    // 模拟外部清空/备份恢复：目录整体消失，快照枚举 ENOENT → 回退 access
    await fs.rm(thumbsDir, { recursive: true, force: true })
    const [healed] = await decorateModels([{ ...model }])
    expect(healed).not.toBe(entry.decorated)
    expect(decorateCache.get(abs).thumbPath).toBe('')
  })

  // OPT-22 扩展：枚举抛错（权限等）不得中断扫描，必须降级
  it('thumbs 快照枚举抛错时降级为逐个探测且不中断装饰', async () => {
    const abs = path.join(root, 'snap-denied.safetensors')
    await fs.writeFile(abs, 'x')
    const model = makeModel(abs)
    const [first] = await decorateModels([model])
    const entry = decorateCache.get(abs)
    entry.thumbPath = path.join(root, DATA_DIR, 'thumbs', 'ghost.jpg')
    entry.decorated.coverUrl = 'mvimg://stale'

    const readdirSpy = vi
      .spyOn(fs, 'readdir')
      .mockRejectedValueOnce(
        Object.assign(new Error('denied'), { code: 'EACCES' }),
      )
    const warnSpy = vi.spyOn(logger, 'warn')
    try {
      const [second] = await decorateModels([{ ...model }])
      expect(second).not.toBe(first)
      expect(
        warnSpy.mock.calls.some(([msg]) =>
          String(msg).includes('缩略图目录枚举失败'),
        ),
      ).toBe(true)
    } finally {
      readdirSpy.mockRestore()
      warnSpy.mockRestore()
    }
  })

  it('取消信号在批间生效：aborted 时抛出 AbortError', async () => {
    const abs = path.join(root, 'e.safetensors')
    await fs.writeFile(abs, 'x')
    const controller = new AbortController()
    controller.abort()
    await expect(
      decorateModels([makeModel(abs)], controller.signal),
    ).rejects.toMatchObject({
      name: 'AbortError',
    })
  })

  it('多批规模（>2×并发上限）下结果顺序与输入一致（流式池索引回填，P1-1）', async () => {
    // 150 超过原批模型的 2×64：流式池完成顺序不定（各模型 sidecar 探测/
    // 头部解析耗时不同），顺序只能由索引回填保证
    const models = []
    for (let i = 0; i < 150; i++) {
      const abs = path.join(
        root,
        `order-${String(i).padStart(3, '0')}.safetensors`,
      )
      await fs.writeFile(abs, 'x')
      models.push(makeModel(abs))
    }
    const decorated = await decorateModels(models)
    expect(decorated).toHaveLength(150)
    expect(decorated.map((m) => m.name)).toEqual(models.map((m) => m.name))
  })
})

describe('OPT-04 装饰缓存容量与生命周期', () => {
  it('容量策略：最小 8000、按模型数留 10% 余量、硬上限 50000', () => {
    expect(computeDecorateCacheLimit(0)).toBe(8000)
    expect(computeDecorateCacheLimit(100)).toBe(8000)
    expect(computeDecorateCacheLimit(9000)).toBe(9900)
    expect(computeDecorateCacheLimit(200000)).toBe(50000)
  })

  it('全量快照扩容缓存、清理已删除条目并按容量裁剪', async () => {
    setDecorateCachePolicyForTests({ min: 2, max: 10 })
    const models = []
    for (let i = 0; i < 6; i++) {
      const abs = path.join(root, `cache-${i}.safetensors`)
      await fs.writeFile(abs, 'x')
      models.push(makeModel(abs))
    }

    await decorateModels(models, undefined, { adaptCacheSize: true })
    // ceil(6 * 1.1) = 7：整库 6 条全部留在缓存
    expect(getDecorateCacheLimit()).toBe(7)
    expect(decorateCache.size).toBe(6)

    // 模拟库内 3 个文件被删除后的全量扫描：容量收敛到 4，陈旧条目清理
    await decorateModels(models.slice(0, 3), undefined, {
      adaptCacheSize: true,
    })
    expect(getDecorateCacheLimit()).toBe(4)
    expect(decorateCache.size).toBe(3)
    const ids = new Set(models.slice(0, 3).map((m) => m.id))
    expect([...decorateCache.keys()].every((id) => ids.has(id))).toBe(true)
  })

  it('模型数超过硬上限时按 LRU 保留不超过上限的条目', async () => {
    setDecorateCachePolicyForTests({ min: 2, max: 5 })
    const models = []
    for (let i = 0; i < 8; i++) {
      const abs = path.join(root, `cap-${i}.safetensors`)
      await fs.writeFile(abs, 'x')
      models.push(makeModel(abs))
    }
    await decorateModels(models, undefined, { adaptCacheSize: true })
    expect(getDecorateCacheLimit()).toBe(5)
    expect(decorateCache.size).toBe(5)
  })
})

describe('装饰缓存字节预算（finding-5：条数之外的体积上限）', () => {
  it('体积估算随备注/封面/自动解析信息增长，且不做序列化', () => {
    const base = estimateDecorateEntryBytes({ id: 'a', name: 'a' })
    const heavy = estimateDecorateEntryBytes({
      id: 'a',
      name: 'a',
      note: 'x'.repeat(2000),
      covers: [
        {
          rel: '.modelvault/covers/1.png',
          path: 'D:\\m\\.modelvault\\covers\\1.png',
          url: 'mvimg:///D%3A/m/.modelvault/covers/1.png',
          thumbPath: 'D:\\m\\.modelvault\\thumbs\\1.jpg',
          thumbUrl: 'mvimg:///D%3A/m/.modelvault/thumbs/1.jpg',
        },
      ],
      autoInfo: {
        title: '标题',
        author: '作者',
        baseModel: 'sdxl',
        triggerCandidates: ['t1', 't2'],
        tensorStats: { dtypes: [{ dtype: 'F16', params: 1, tensors: 2 }] },
      },
    })
    // 2000 字符备注按 UTF-16 计 4000 字节，加上封面/自动解析信息必然更大
    expect(heavy).toBeGreaterThan(base + 4000)
    // 相同内容重复估算结果稳定（纯函数，无缓存副作用）
    expect(
      estimateDecorateEntryBytes({
        id: 'a',
        name: 'a',
        note: 'x'.repeat(2000),
      }),
    ).toBe(
      estimateDecorateEntryBytes({
        id: 'a',
        name: 'a',
        note: 'x'.repeat(2000),
      }),
    )
  })

  it('超出字节预算时先于条数上限淘汰最旧条目', async () => {
    // 条数上限放宽到 6（5 个模型全部可容纳）：唯一触发淘汰的是字节预算
    setDecorateCachePolicyForTests({ min: 2, max: 100 })
    const models = []
    for (let i = 0; i < 5; i++) {
      const abs = path.join(root, `bytes-${i}.safetensors`)
      await fs.writeFile(abs, 'x')
      // 备注经元数据规范化截断到 2000 字符（估算 4000 字节），
      // 连同元数据签名每条约 8KB 估算体积
      setModelMeta(abs, { note: 'x'.repeat(3000) })
      models.push(makeModel(abs))
    }
    // 预算只够容纳一条：装饰完成后必须按字节预算淘汰，而非等条数上限
    setDecorateCacheBudgetForTests(13 * 1024)
    await decorateModels(models, undefined, { adaptCacheSize: true })

    expect(getDecorateCacheLimit()).toBe(6)
    expect(decorateCache.size).toBeLessThanOrEqual(2)
    expect(decorateCache.size).toBeGreaterThan(0)
    expect(getDecorateCacheBytesForTests()).toBeLessThanOrEqual(13 * 1024)
  })

  it('切库 reset 清零字节计数并复位预算', async () => {
    const abs = path.join(root, 'reset-bytes.safetensors')
    await fs.writeFile(abs, 'x')
    setModelMeta(abs, { note: 'x'.repeat(500) })
    await decorateModels([makeModel(abs)])

    expect(decorateCache.size).toBe(1)
    expect(getDecorateCacheBytesForTests()).toBeGreaterThan(0)

    resetDecorateCache(root)
    expect(decorateCache.size).toBe(0)
    expect(getDecorateCacheBytesForTests()).toBe(0)
  })
})

describe('OPT-07 局部扫描缓存感知 sidecar/封面变化', () => {
  it('forceRefresh 重新读取新增 civitai.info sidecar（模型 mtime 未变）', async () => {
    const abs = path.join(root, 'late-info-lora.safetensors')
    await fs.writeFile(abs, 'x')
    const model = makeModel(abs, { type: 'lora' })
    const [first] = await decorateModels([model])
    expect(first.triggerWords).toBe('')

    // sidecar 新增不改变模型文件 mtime，默认缓存命中仍返回旧结果
    await fs.writeFile(
      path.join(root, 'late-info-lora.civitai.info'),
      JSON.stringify({ trainedWords: ['late-trigger'] }),
    )
    const [cached] = await decorateModels([{ ...model }])
    expect(cached.triggerWords).toBe('')

    // 局部扫描携带 forceRefresh：重新读取 sidecar 并导入触发词
    const [refreshed] = await decorateModels([{ ...model }], undefined, {
      forceRefresh: true,
    })
    expect(refreshed.triggerWords).toBe('late-trigger')
    expect(refreshed.triggerWordsSource).toBe('civitai')
  })

  it('显式「非 NSFW」且触发词已填时不读 civitai.info（#173）', async () => {
    const abs = path.join(root, 'explicit-safe-lora.safetensors')
    await fs.writeFile(abs, 'x')
    await fs.writeFile(
      path.join(root, 'explicit-safe-lora.civitai.info'),
      JSON.stringify({ trainedWords: ['from-civitai'], nsfw: true }),
    )
    setModelMeta(abs, { triggerWords: '我的触发词', nsfw: false })

    const readSpy = vi.spyOn(fs, 'readFile')
    const [decorated] = await decorateModels([makeModel(abs, { type: 'lora' })])
    const civitaiReads = readSpy.mock.calls.filter(
      ([p]) => typeof p === 'string' && p.endsWith('.civitai.info'),
    )
    readSpy.mockRestore()

    // 补丁写入门槛为 nsfw === undefined，显式 false 时结论必然不落盘：
    // 读取属纯无效 IO（≤1MB/模型），判据必须与 civitaiImportPatch 对齐
    expect(civitaiReads).toHaveLength(0)
    // 用户标注一字未动
    expect(decorated.triggerWords).toBe('我的触发词')
    expect(decorated.nsfw).toBe(false)
  })

  it('forceRefresh 重新识别新增同名预览图（默认封面变化）', async () => {
    const abs = path.join(root, 'late-preview.safetensors')
    await fs.writeFile(abs, 'x')
    const model = makeModel(abs)
    const [first] = await decorateModels([model])
    expect(first.cover).toBe('')

    const preview = path.join(root, 'late-preview.png')
    await fs.writeFile(preview, PNG_MAGIC)
    const [cached] = await decorateModels([{ ...model }])
    expect(cached.cover).toBe('')

    const [refreshed] = await decorateModels([{ ...model }], undefined, {
      forceRefresh: true,
    })
    expect(refreshed.cover).toBe(preview)
    expect(refreshed.coverUrl).toContain('mvimg://local/')
  })
})

describe('sidecar 导入与用户并发保存的竞态（E3 回归）', () => {
  afterEach(() => {
    vi.mocked(findSidecarText).mockReset()
  })

  it('await 间隙内用户保存的字段不被 sidecar 写回覆盖', async () => {
    const abs = path.join(root, 'lora-race.ckpt')
    await fs.writeFile(abs, 'x')
    // sidecar 读取挂起，制造 importSidecarMeta 的读-写间隙
    let releaseSidecar
    vi.mocked(findSidecarText).mockImplementation(
      () =>
        new Promise((resolve) => {
          releaseSidecar = () => resolve('自动导入的备注')
        }),
    )

    const pending = decorateModels([
      makeModel(abs, { type: 'lora', ext: '.ckpt' }),
    ])
    const deadline = Date.now() + 5000
    while (typeof releaseSidecar !== 'function' && Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 5))
    }
    expect(typeof releaseSidecar).toBe('function')

    // 间隙内模拟用户经 setMetaFlags 并发保存（同步读-改-写，即时落盘）
    setModelMeta(abs, { rating: 5, favorite: true })
    releaseSidecar()

    const [decorated] = await pending
    // sidecar 导入生效（基于重读后的最新 meta 计算）
    expect(decorated.note).toBe('自动导入的备注')
    expect(decorated.noteSource).toBe('sidecar')
    expect(decorated.triggerWords).toBe('自动导入的备注')
    // 用户并发保存的字段保留（旧实现基于 await 前的空 meta 展开写回而丢失）
    expect(decorated.rating).toBe(5)
    expect(decorated.favorite).toBe(true)
    const persisted = getModelMeta(abs)
    expect(persisted.rating).toBe(5)
    expect(persisted.favorite).toBe(true)
    expect(persisted.note).toBe('自动导入的备注')
    expect(persisted.noteSource).toBe('sidecar')
  })

  it('间隙内用户已填备注时，重读后不再导入 sidecar（用户编辑优先）', async () => {
    const abs = path.join(root, 'lora-race-user-note.ckpt')
    await fs.writeFile(abs, 'x')
    let releaseSidecar
    vi.mocked(findSidecarText).mockImplementation(
      () =>
        new Promise((resolve) => {
          releaseSidecar = () => resolve('sidecar 全文')
        }),
    )

    const pending = decorateModels([
      makeModel(abs, { type: 'lora', ext: '.ckpt' }),
    ])
    const deadline = Date.now() + 5000
    while (typeof releaseSidecar !== 'function' && Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 5))
    }
    // 间隙内用户保存了备注（saveModelData 语义：note + 清除来源标记）
    setModelMeta(abs, { note: '用户手写备注', noteSource: '' })
    releaseSidecar()

    await pending
    const persisted = getModelMeta(abs)
    expect(persisted.note).toBe('用户手写备注')
    expect(persisted.noteSource).toBe('')
  })
})

describe('resolveCoverSafe', () => {
  it('相对路径换算为绝对路径；非法输入容错返回空串', () => {
    const abs = path.join(root, DATA_DIR, COVERS_DIR, 'x.png')
    expect(resolveCoverSafe(`${DATA_DIR}/${COVERS_DIR}/x.png`)).toBe(abs)
    expect(resolveCoverSafe(null)).toBe('')
  })
})

describe('startThumbDrain 窗口生命周期（A7）', () => {
  // 前后用例可能往模块级队列登记了指向已删临时目录的陈旧任务，
  // 其 fs.stat 失败会产生「合法但与本用例无关」的失败警告，先清空再测
  beforeEach(() => {
    clearDeferredOwners()
    clearDeferredJobs()
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  /** 准备一个缩略图未命中的模型：装饰阶段登记后台生成任务 */
  async function setupDeferredThumb() {
    const abs = path.join(root, 'with-cover.safetensors')
    await fs.writeFile(abs, 'x')
    const coversDir = path.join(root, DATA_DIR, COVERS_DIR)
    await fs.mkdir(coversDir, { recursive: true })
    await fs.writeFile(path.join(coversDir, 'cover.png'), PNG_MAGIC)
    setModelMeta(abs, { cover: `${DATA_DIR}/${COVERS_DIR}/cover.png` })
    // 缩略图渲染桩：模拟可缩放大图，使缩略图生成真实走完落盘路径
    vi.mocked(renderThumbFromPath).mockResolvedValue({
      jpeg: Buffer.from('fake-jpeg'),
    })
    const [decorated] = await decorateModels([makeModel(abs)])
    return { abs, decorated }
  }

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('扫描中窗口关闭（win 为 null）时 drain 正常完成：缓存更新且无误导性失败日志', async () => {
    const { decorated } = await setupDeferredThumb()
    // 未命中缓存：先用原图 URL
    const urlBefore = decorated.coverUrl
    expect(urlBefore).toContain('cover.png')
    const warnSpy = vi.spyOn(logger, 'warn')

    // win 为 null：模拟扫描进行中窗口被关闭（scan.js 经 fromWebContents 取得 null）
    startThumbDrain(null)
    await awaitThumbDrain()

    // drain 正常完成且装饰缓存已更新为缩略图 URL（下一轮扫描命中即显示缩略图）。
    // 未修复时：回调内 win.isDestroyed() 抛 TypeError，被 allSettled 吞掉并记为
    // 「后台缩略图生成失败」误导日志，推送中断但无人知晓
    // （toImageUrl 对路径做百分位编码，按编码中立的 'thumbs' 目录名断言）
    expect(decorated.coverUrl).toContain('thumbs')
    expect(decorated.coverUrl).not.toBe(urlBefore)
    const misleading = warnSpy.mock.calls.filter((c) =>
      String(c[0]).includes('后台缩略图生成失败'),
    )
    expect(misleading).toHaveLength(0)
  })

  it('窗口存活时 drain 完成推送 thumbsReady 更新（回归护栏）', async () => {
    const { abs } = await setupDeferredThumb()
    const win = { isDestroyed: () => false, webContents: { send: vi.fn() } }

    startThumbDrain(win)
    await awaitThumbDrain()

    // OPT-1：默认封面同时是 covers 条目，更新携带 coverUrl 与 coverThumb 双字段
    expect(win.webContents.send).toHaveBeenCalledWith('models:thumbsReady', {
      updates: [
        {
          id: abs,
          coverUrl: expect.stringContaining('thumbs'),
          coverThumb: {
            path: expect.any(String),
            thumbUrl: expect.stringContaining('thumbs'),
          },
        },
      ],
    })
  })

  it('上一轮 drain 未完成时新一轮排队等待：不并发执行，链尾才清登记（B5）', async () => {
    // spy 真实 drainDeferredThumbs：按调用序挂起，手动释放以控制时序
    const releases = []
    const drainSpy = vi
      .spyOn(thumbsModule, 'drainDeferredThumbs')
      .mockImplementation(
        () =>
          new Promise((resolve) => {
            releases.push(() => resolve())
          }),
      )

    try {
      const win1 = { isDestroyed: () => false, webContents: { send: vi.fn() } }
      const win2 = { isDestroyed: () => false, webContents: { send: vi.fn() } }

      await setupDeferredThumb() // 登记任务 1
      startThumbDrain(win1) // 第一轮取走任务 1（drain 挂起中）
      // 第二轮的归属登记：第二模型不能走 setupDeferredThumb——同一模型会命中
      // 装饰缓存而不登记任何新任务，导致第二轮被 deferredOwners 空表短路
      trackDeferredOwner(
        path.join(root, 'second.safetensors'),
        path.join(root, 'second.png'),
      )
      startThumbDrain(win2) // 第二轮登记：必须排队，不得并发启动

      // 让出事件循环：排队实现的 spy 调用发生在微任务中。
      // 修复前：覆盖式登记使两轮并发执行（drain 内部现取 getThumbsDir()，
      // 切根窗口期会把旧根源图写进新根 thumbs 目录），此处已有 2 个调用
      await new Promise((resolve) => setImmediate(resolve))
      expect(releases).toHaveLength(1)

      releases[0]() // 放行第一轮
      await new Promise((resolve) => setImmediate(resolve))
      // 第一轮完成后第二轮才启动
      expect(releases).toHaveLength(2)

      releases[1]()
      await awaitThumbDrain()
      // 链尾正确清空登记（修复前旧轮的 finally 会把新轮 promise 误清为 null，
      // 使 awaitThumbDrain 的切根保护彻底失效）
      expect(getThumbDrainPromise()).toBeNull()
    } finally {
      drainSpy.mockRestore()
    }
  })
})

describe('健康检查与 civitai 自动导入（F6/F8 集成）', () => {
  /** 构造合法 safetensors 文件（可无 __metadata__） */
  async function writeSafetensors(abs, metadata) {
    const header = JSON.stringify({
      weight: { dtype: 'F16', shape: [1], data_offsets: [0, 2] },
      ...(metadata ? { __metadata__: metadata } : {}),
    })
    const lenBuf = Buffer.alloc(8)
    lenBuf.writeUInt32LE(Buffer.byteLength(header), 0)
    await fs.writeFile(
      abs,
      Buffer.concat([lenBuf, Buffer.from(header), Buffer.from([1, 2])]),
    )
  }

  it('0 字节与损坏 safetensors 标记 suspect；合法但无元信息的不标记（F6）', async () => {
    // 0 字节文件（任意扩展名）
    const empty = path.join(root, 'empty.ckpt')
    await fs.writeFile(empty, '')
    const [d0] = await decorateModels([
      makeModel(empty, { ext: '.ckpt', type: 'other', size: 0 }),
    ])
    expect(d0.suspect).toBe(true)

    // 损坏 safetensors（垃圾字节，头部不可解析）
    const broken = path.join(root, 'broken.safetensors')
    await fs.writeFile(
      broken,
      Buffer.from('garbage — not a safetensors container!!'),
    )
    const [d1] = await decorateModels([makeModel(broken)])
    expect(d1.suspect).toBe(true)
    expect(d1.autoInfo).toBeNull()

    // 合法但无 __metadata__：F-1 起返回仅含张量统计的 autoInfo，不标记 suspect
    // （结构合法；健康补检仅在解析失败时触发，此处装饰结果直接可用）。
    // OPT-02 起数据区比对依赖真实体积，须按 scanner 语义传真实 stat
    const healthy = path.join(root, 'healthy.safetensors')
    await writeSafetensors(healthy, null)
    const hs = await fs.stat(healthy)
    const [d2] = await decorateModels([
      makeModel(healthy, { size: hs.size, mtimeMs: hs.mtimeMs }),
    ])
    expect(d2.suspect).toBe(false)
    expect(d2.autoInfo).not.toBeNull()
    expect(d2.autoInfo.tensorStats).toMatchObject({ tensorCount: 1 })
  })

  it('civitai.info 的 trainedWords 与 nsfw 空字段自动导入（F8）', async () => {
    const abs = path.join(root, 'girl-lora.safetensors')
    await writeSafetensors(abs, null)
    await fs.writeFile(
      path.join(root, 'girl-lora.civitai.info'),
      JSON.stringify({
        name: 'Girl LoRA',
        trainedWords: ['cat-girl', 'masterpiece'],
        nsfw: true,
      }),
    )
    const [decorated] = await decorateModels([makeModel(abs, { type: 'lora' })])
    expect(decorated.triggerWords).toBe('cat-girl, masterpiece')
    expect(decorated.triggerWordsSource).toBe('civitai')
    expect(decorated.nsfw).toBe(true)

    // 已导入字段不被再次装饰覆盖（幂等；「空字段才写入」原则）
    const [again] = await decorateModels([makeModel(abs, { type: 'lora' })])
    expect(again.triggerWords).toBe('cat-girl, masterpiece')
  })

  it('civitai 导入不覆盖用户已有触发词（空字段才写入）', async () => {
    const abs = path.join(root, 'owned-lora.safetensors')
    await writeSafetensors(abs, null)
    await fs.writeFile(
      path.join(root, 'owned-lora.civitai.info'),
      JSON.stringify({ trainedWords: ['should-not-apply'] }),
    )
    setModelMeta(abs, { triggerWords: '用户已有' })
    const [decorated] = await decorateModels([makeModel(abs, { type: 'lora' })])
    expect(decorated.triggerWords).toBe('用户已有')
    expect(decorated.triggerWordsSource).toBe('')
  })
})

describe('OPT-1 轮播封面复用缩略图管线', () => {
  beforeEach(() => {
    clearDeferredOwners()
    clearDeferredJobs()
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  /** 准备一个双封面模型（默认封面 c0），缩略图渲染桩允许缩略图真实落盘 */
  async function setupMultiCover() {
    const abs = path.join(root, 'multi.safetensors')
    await fs.writeFile(abs, 'x')
    const coversDir = path.join(root, DATA_DIR, COVERS_DIR)
    await fs.mkdir(coversDir, { recursive: true })
    const c0 = path.join(coversDir, 'c0.png')
    const c1 = path.join(coversDir, 'c1.png')
    await fs.writeFile(c0, PNG_MAGIC)
    await fs.writeFile(c1, PNG_MAGIC)
    setModelMeta(abs, {
      cover: `${DATA_DIR}/${COVERS_DIR}/c0.png`,
      covers: [
        `${DATA_DIR}/${COVERS_DIR}/c0.png`,
        `${DATA_DIR}/${COVERS_DIR}/c1.png`,
      ],
    })
    vi.mocked(renderThumbFromPath).mockResolvedValue({
      jpeg: Buffer.from('fake-jpeg'),
    })
    return { abs, c0, c1 }
  }

  it('装饰阶段为全部封面登记缩略图；drain 后回写 covers 条目并推送 coverThumb', async () => {
    const { abs, c0, c1 } = await setupMultiCover()
    const [decorated] = await decorateModels([makeModel(abs)])
    // 缩略图未命中：所有封面先用原图 URL，登记后台任务
    expect(decorated.covers.map((c) => c.thumbUrl)).toEqual(['', ''])
    expect(decorated.coverUrl).toContain('c0.png')

    const win = { isDestroyed: () => false, webContents: { send: vi.fn() } }
    startThumbDrain(win)
    await awaitThumbDrain()

    // drain 后：默认封面 coverUrl 与全部 covers 条目均回写缩略图 URL
    expect(decorated.coverUrl).toContain('thumbs')
    expect(decorated.covers.map((c) => c.thumbUrl)).toEqual([
      expect.stringContaining('thumbs'),
      expect.stringContaining('thumbs'),
    ])
    // O2：同一轮 drain 的两张缩略图完成事件合并为一次 thumbsReady 推送
    const readyCalls = win.webContents.send.mock.calls.filter(
      (c) => c[0] === 'models:thumbsReady',
    )
    expect(readyCalls).toHaveLength(1)
    // 推送载荷：默认封面条目 coverUrl + coverThumb 双字段；非默认仅 coverThumb
    const updates = readyCalls.flatMap((c) => c[1].updates)
    expect(updates).toHaveLength(2)
    const defaultUpdate = updates.find((u) => u.coverUrl)
    const carouselUpdate = updates.find((u) => !u.coverUrl)
    expect(defaultUpdate.id).toBe(abs)
    expect(defaultUpdate.coverThumb).toEqual({
      path: c0,
      thumbUrl: expect.any(String),
    })
    expect(carouselUpdate.id).toBe(abs)
    expect(carouselUpdate.coverUrl).toBe('')
    expect(carouselUpdate.coverThumb).toEqual({
      path: c1,
      thumbUrl: expect.any(String),
    })
  })

  it('缩略图生成后再次装饰命中缓存：thumbUrl 保留且缓存文件不被 prune 误删', async () => {
    const { abs } = await setupMultiCover()
    await decorateModels([makeModel(abs)])
    startThumbDrain(null)
    await awaitThumbDrain()

    // 二次装饰（mtime/签名未变）走缓存命中路径：保留 drain 回写的 thumbUrl
    const [cached] = await decorateModels([{ ...makeModel(abs) }])
    expect(cached.covers.every((c) => c.thumbUrl.includes('thumbs'))).toBe(true)
    // prune 名单必须包含全部封面缩略图（命中路径计入），文件仍然存在
    for (const c of cached.covers) {
      await expect(fs.access(c.thumbPath)).resolves.toBeUndefined()
    }
  })

  it('默认封面回退 sidecar 预览图时仍走既有 coverUrl 链路（不进 covers）', async () => {
    const abs = path.join(root, 'sidecar-default.safetensors')
    await fs.writeFile(abs, 'x')
    // 同名 sidecar 预览图（非 covers 成员）
    const sidecar = path.join(root, 'sidecar-default.png')
    await fs.writeFile(sidecar, PNG_MAGIC)
    vi.mocked(renderThumbFromPath).mockResolvedValue({
      jpeg: Buffer.from('fake-jpeg'),
    })

    const win = { isDestroyed: () => false, webContents: { send: vi.fn() } }
    const [decorated] = await decorateModels([makeModel(abs)])
    expect(decorated.covers).toEqual([])
    startThumbDrain(win)
    await awaitThumbDrain()
    expect(decorated.coverUrl).toContain('thumbs')
    // sidecar 默认封面不在 covers 列表内：更新仅含 coverUrl，无 coverThumb
    const updates = win.webContents.send.mock.calls
      .filter((c) => c[0] === 'models:thumbsReady')
      .flatMap((c) => c[1].updates)
    expect(updates).toHaveLength(1)
    expect(updates[0].coverUrl).toContain('thumbs')
    expect(updates[0].coverThumb).toBeUndefined()
  })
})

describe('metaSignature（装饰缓存签名，A-08 记忆化表征）', () => {
  function baseMeta(overrides = {}) {
    return {
      cover: '',
      covers: [],
      alias: '',
      note: '',
      subCategory: '',
      triggerWords: '',
      favorite: false,
      nsfw: false,
      rating: 0,
      params: { steps: 20 },
      hash: '',
      noteSource: '',
      triggerWordsSource: '',
      ...overrides,
    }
  }

  it('内容相同的独立对象签名一致（按值语义，缓存不得按引用返回不同结果）', () => {
    expect(metaSignature(baseMeta())).toBe(metaSignature(baseMeta()))
  })

  it('同一对象重复调用结果稳定', () => {
    const meta = baseMeta()
    const first = metaSignature(meta)
    expect(typeof first).toBe('string')
    expect(metaSignature(meta)).toBe(first)
  })

  it.each([
    ['cover', { cover: '.modelvault/covers/a.png' }],
    ['covers', { covers: ['a.png'] }],
    ['alias', { alias: '别名' }],
    ['note', { note: '备注' }],
    ['subCategory', { subCategory: 'role' }],
    ['triggerWords', { triggerWords: 'word' }],
    ['favorite', { favorite: true }],
    ['nsfw', { nsfw: true }],
    ['rating', { rating: 5 }],
    ['params', { params: { steps: 28 } }],
    ['hash', { hash: 'a'.repeat(64) }],
    ['noteSource', { noteSource: 'sidecar' }],
    ['triggerWordsSource', { triggerWordsSource: 'sidecar' }],
  ])('%s 变化时签名改变', (_key, overrides) => {
    expect(metaSignature(baseMeta(overrides))).not.toBe(
      metaSignature(baseMeta()),
    )
  })
})

describe('局部扫描装饰缓存文件级复核（OPT-8）', () => {
  /** 创建真实模型文件并返回与扫描一致的 model 对象（mtime 取自真实 stat） */
  async function makeRealModel(rel, content = 'x'.repeat(10)) {
    const abs = path.join(root, rel)
    await fs.writeFile(abs, content)
    const { mtimeMs, size } = await fs.stat(abs)
    return { ...makeModel(abs, { mtimeMs, size }) }
  }

  it('forceRefresh 下 sidecar 家族未变：照常命中缓存（不再一刀切重装饰）', async () => {
    const model = await makeRealModel('unchanged.safetensors')
    const [first] = await decorateModels([model])
    const cachedDecorated = decorateCache.get(model.id).decorated
    expect(first).toBe(cachedDecorated)

    // 局部扫描（forceRefresh）对未变化的模型：sidecar 家族事实与缓存一致
    // → 复用同一装饰对象。旧实现在此无条件完整重装饰（新对象），子树内
    // 全部模型随每轮局部扫描重做 16MB 级 safetensors 头解析
    const [second] = await decorateModels([{ ...model }], null, {
      forceRefresh: true,
    })
    expect(second).toBe(cachedDecorated)
  })

  it('新增 sidecar 文本：forceRefresh 复核到事实变化，完整重装饰并导入', async () => {
    const model = await makeRealModel('late-txt.safetensors')
    await decorateModels([model])
    const before = decorateCache.get(model.id).decorated

    // 下载器补写同名说明文本（模型 mtime 不变）：事实签名变化 → 重装饰，
    // sidecar 导入把文本填入空缺触发词（LoRA 类型需覆盖 model.type）。
    // findSidecarText 在本文件被 mock（E3 竞态用例），此处注入真实返回
    findSidecarText.mockResolvedValue('master piece, best')
    const loraModel = { ...model, type: 'lora' }
    await fs.writeFile(path.join(root, 'late-txt.txt'), 'master piece, best')
    const [second] = await decorateModels([loraModel], null, {
      forceRefresh: true,
    })
    expect(second).not.toBe(before)
    expect(second.triggerWords).toBe('master piece, best')
    expect(getModelMeta(model.id).triggerWordsSource).toBe('sidecar')
  })

  it('sidecar 内容变化（mtime 变化）：复核到事实变化并完整重装饰', async () => {
    const model = await makeRealModel('rewritten.safetensors')
    await fs.writeFile(path.join(root, 'rewritten.txt'), 'v1')
    await decorateModels([{ ...model, type: 'lora' }])
    const before = decorateCache.get(model.id).decorated

    await fs.writeFile(path.join(root, 'rewritten.txt'), 'v2 words')
    const [second] = await decorateModels([{ ...model, type: 'lora' }], null, {
      forceRefresh: true,
    })
    expect(second).not.toBe(before)
  })

  it('sidecar 预览图删除：回退默认封面被复核清空（事实变化 → 重装饰）', async () => {
    const model = await makeRealModel('preview-only.safetensors')
    const preview = path.join(root, 'preview-only.png')
    await fs.writeFile(preview, PNG_MAGIC)
    await decorateModels([model])
    // 无元数据封面时默认封面回退 sidecar 预览图
    expect(decorateCache.get(model.id).decorated.cover).toBe(preview)

    await fs.rm(preview)
    const [second] = await decorateModels([{ ...model }], null, {
      forceRefresh: true,
    })
    expect(second.cover).toBe('')
  })
})

describe('O-3 sidecar 候选探测按目录清单剪枝', () => {
  /** 创建真实模型文件并返回与扫描一致的 model 对象（mtime/size 取自真实 stat） */
  async function writeModel(rel, content = 'x'.repeat(10)) {
    const abs = path.join(root, rel)
    await fs.writeFile(abs, content)
    const { mtimeMs, size } = await fs.stat(abs)
    return { ...makeModel(abs, { mtimeMs, size, type: 'lora' }) }
  }

  /** 装饰层同构的目录清单（目录 → 条目名数组，模拟扫描期 dirSnapshot） */
  async function snapshotOfDir() {
    return new Map([[root, await fs.readdir(root)]])
  }

  it('清单剪枝后装饰结果与旧路径逐字段一致（部分候选存在）', async () => {
    const model = await writeModel('prune-parity.safetensors')
    await fs.writeFile(path.join(root, 'prune-parity.txt'), 'first line\nrest')
    await fs.writeFile(path.join(root, 'prune-parity.png'), PNG_MAGIC)
    findSidecarText.mockReset()
    findSidecarText.mockResolvedValue('first line\nrest')

    // 旧路径（无清单，逐个候选 stat）
    const [legacy] = await decorateModels([model])
    resetDecorateCache(root)
    // 剪枝路径（复用扫描期目录清单）
    const [pruned] = await decorateModels([{ ...model }], null, {
      dirSnapshot: await snapshotOfDir(),
    })
    for (const key of [
      'cover',
      'coverUrl',
      'note',
      'triggerWords',
      'hasManualCover',
      'subCategory',
      'suspect',
    ]) {
      expect(pruned[key]).toEqual(legacy[key])
    }
  })

  it('不存在的候选不再产生 stat：每模型候选探测 9 → 2', async () => {
    const model = await writeModel('prune-count.safetensors')
    await fs.writeFile(path.join(root, 'prune-count.txt'), 'note')
    await fs.writeFile(
      path.join(root, 'prune-count.civitai.info'),
      '{"trainedWords":["a"]}',
    )
    const candidates = new Set(
      sidecarFilesFor(model.id).map((p) => p.toLowerCase()),
    )
    findSidecarText.mockReset()
    const statSpy = vi.spyOn(fs, 'stat')
    try {
      await decorateModels([model], null, {
        dirSnapshot: await snapshotOfDir(),
      })
      // 目录内仅有 txt + civitai.info 两个 sidecar：其余 7 个候选被清单剪掉
      expect(
        statSpy.mock.calls.filter(([p]) =>
          candidates.has(String(p).toLowerCase()),
        ),
      ).toHaveLength(2)
    } finally {
      statSpy.mockRestore()
    }
  })

  it('目录清单 readdir 失败时回退逐个 stat 且不中断装饰', async () => {
    const model = await writeModel('prune-denied.safetensors')
    await fs.writeFile(path.join(root, 'prune-denied.txt'), 'words')
    const originalReaddir = fs.readdir.bind(fs)
    const readdirSpy = vi
      .spyOn(fs, 'readdir')
      .mockImplementation((dir, opts) => {
        if (String(dir) === root) {
          return Promise.reject(
            Object.assign(new Error('denied'), { code: 'EACCES' }),
          )
        }
        return opts ? originalReaddir(dir, opts) : originalReaddir(dir)
      })
    const warnSpy = vi.spyOn(logger, 'warn')
    findSidecarText.mockReset()
    findSidecarText.mockResolvedValue('words')
    try {
      // 未传 dirSnapshot：装饰层按目录懒 readdir，失败 → null → 旧逐个探测
      const [decorated] = await decorateModels([model])
      expect(decorated.note).toBe('words')
      expect(
        warnSpy.mock.calls.some(([msg]) =>
          String(msg).includes('sidecar 目录枚举失败'),
        ),
      ).toBe(true)
    } finally {
      readdirSpy.mockRestore()
      warnSpy.mockRestore()
    }
  })

  it('清单陈旧（扫描后外部新增 sidecar）：本轮漏检且不删除已有注解，下一轮修正', async () => {
    const model = await writeModel('prune-late.safetensors')
    setModelMeta(model.id, { note: '用户备注', triggerWords: '' })
    findSidecarText.mockReset()
    // 首轮：无 sidecar，缓存事实签名全部为 '-'
    const [first] = await decorateModels([model])
    expect(first.note).toBe('用户备注')

    // 扫描期清单（此时 txt 尚不存在），随后目录被外部写入新 sidecar
    const staleNames = await fs.readdir(root)
    await fs.writeFile(path.join(root, 'prune-late.txt'), 'late words')
    const staleSnapshot = new Map([[root, staleNames]])

    // 第 4 条约定：清单未含 txt → 剪枝为缺失 → 事实与缓存一致 → 命中缓存，
    // 允许本轮漏检（下一轮修正）；已有注解/元数据不得被删除或改写
    const [stale] = await decorateModels([{ ...model }], null, {
      forceRefresh: true,
      dirSnapshot: staleSnapshot,
    })
    expect(stale).toBe(first)
    expect(getModelMeta(model.id).note).toBe('用户备注')
    expect(stale.triggerWords).toBe('')

    // 下一轮扫描拿到新清单：事实变化 → 完整重装饰并导入 sidecar
    findSidecarText.mockResolvedValue('late words')
    const [fresh] = await decorateModels([{ ...model }], null, {
      forceRefresh: true,
      dirSnapshot: await snapshotOfDir(),
    })
    expect(fresh).not.toBe(stale)
    expect(fresh.triggerWords).toBe('late words')
    expect(getModelMeta(model.id).note).toBe('用户备注')
  })

  it('O-3b：清单构建优先全量清单、回落可见快照、两者不含该目录返回 null', async () => {
    const dirA = path.join(root, 'only-raw')
    const dirB = path.join(root, 'both')
    const dirC = path.join(root, 'neither')
    const visible = new Map([
      [dirB, ['b.safetensors']],
      [dirC, ['c.safetensors']],
    ])
    const raw = new Map([
      [dirA, ['a.safetensors', 'a.png']],
      [dirB, ['b.safetensors', 'b.png']],
    ])
    const listings = createSidecarDirListings(visible, raw)
    // 全量清单命中：含可见性过滤掉的符号链接/隐藏条目名
    expect(await listings.get(dirA)).toEqual(
      new Set(['a.safetensors', 'a.png']),
    )
    // 两表都含该目录：全量优先（可见清单缺 b.png）
    expect(await listings.get(dirB)).toEqual(
      new Set(['b.safetensors', 'b.png']),
    )
    // 仅可见清单：回落（该目录无被过滤条目，两者等价）
    expect(await listings.get(dirC)).toEqual(new Set(['c.safetensors']))
    // 都不含：null → 不剪枝，回退逐个 stat（不额外 readdir）
    expect(await listings.get(path.join(root, 'unknown'))).toBeNull()
  })

  it('O-3b：符号链接 sidecar 预览图经全量清单命中（可见清单漏检回归）', async (ctx) => {
    const model = await writeModel('prune-sym.safetensors')
    const target = path.join(root, 'prune-sym-target.png')
    await fs.writeFile(target, PNG_MAGIC)
    const link = path.join(root, 'prune-sym.png')
    try {
      // Windows 普通权限可能无法创建文件符号链接：受限环境跳过（同 junction 用例约定）
      await fs.symlink(target, link, 'file')
    } catch {
      ctx.skip()
    }
    const allNames = await fs.readdir(root)
    // 模拟扫描期两表：dirSnapshot 为可见性口径（不含符号链接名），
    // dirRawNames 为全量口径（含）
    const visibleNames = allNames.filter((n) => n !== 'prune-sym.png')

    // 仅可见清单（回归前的剪枝口径）：符号链接预览图被剪掉 → 封面漏检
    const [visibleOnly] = await decorateModels([{ ...model }], null, {
      forceRefresh: true,
      dirSnapshot: new Map([[root, visibleNames]]),
    })
    expect(visibleOnly.cover).not.toBe(link)

    // 全量清单（O-3b 修复后口径）：与基线盲 stat 一致命中符号链接预览图
    resetDecorateCache(root)
    const [withRaw] = await decorateModels([{ ...model }], null, {
      forceRefresh: true,
      dirSnapshot: new Map([[root, visibleNames]]),
      dirRawNames: new Map([[root, allNames]]),
    })
    expect(withRaw.cover).toBe(link)
    expect(withRaw.coverUrl).toContain(encodeURIComponent(link))
  })
})
