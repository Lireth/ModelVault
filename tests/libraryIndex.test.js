import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import fs from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'

/**
 * 本地扫描索引（F1）：
 * - 写入/读取 roundtrip；
 * - root/version 不匹配、损坏、缺失时返回 null；
 * - 记录结构最低校验（坏记录剔除）。
 */

vi.mock('electron', () => ({
  app: { getPath: vi.fn(() => os.tmpdir()), isPackaged: true },
}))

import {
  INDEX_VERSION,
  flushIndexWrites,
  getLastRemoveScanVisitsForTests,
  getQueuedIndexUpdateCountForTests,
  queueLibraryIndexUpdate,
  readLibraryIndex,
  resetIndexWriteStateForTests,
  setIndexWorkerThresholdForTests,
  updateLibraryIndex,
  writeLibraryIndex,
} from '../src/main/services/library-index'
import { resetJsonSerializerForTests } from '../src/main/services/json-serializer'

let root
const roots = []

beforeEach(async () => {
  root = await fs.mkdtemp(path.join(os.tmpdir(), 'modelvault-index-'))
  roots.push(root)
})

afterEach(async () => {
  resetIndexWriteStateForTests()
  await resetJsonSerializerForTests()
  for (const dir of roots) {
    await fs.rm(dir, { recursive: true, force: true }).catch(() => {})
  }
})

function model(id, extra = {}) {
  return {
    id: path.join(root, id),
    name: path.basename(id),
    type: 'lora',
    ext: '.safetensors',
    size: 1,
    mtimeMs: 1,
    relDir: '',
    ...extra,
  }
}

describe('library-index', () => {
  it('写入后可读取，root/savedAt/duration/models 完整往返', async () => {
    const models = [model('a.safetensors'), model('b.safetensors')]
    expect(await writeLibraryIndex(root, { models, durationMs: 123 })).toBe(
      true,
    )

    const cached = await readLibraryIndex(root)
    expect(cached.models).toEqual(models)
    expect(cached.durationMs).toBe(123)
    expect(cached.savedAt).toBeGreaterThan(0)
  })

  it('缺失索引返回 null', async () => {
    expect(await readLibraryIndex(root)).toBeNull()
  })

  it('root 不匹配 / 版本不匹配时返回 null', async () => {
    await writeLibraryIndex(root, { models: [model('a.safetensors')] })
    const file = path.join(root, '.modelvault', 'index.json')
    const raw = JSON.parse(await fs.readFile(file, 'utf-8'))

    await fs.writeFile(
      file,
      JSON.stringify({ ...raw, root: path.join(root, 'other') }),
    )
    expect(await readLibraryIndex(root)).toBeNull()

    await fs.writeFile(
      file,
      JSON.stringify({ ...raw, version: INDEX_VERSION + 1 }),
    )
    expect(await readLibraryIndex(root)).toBeNull()
  })

  it('损坏 JSON 与坏记录：整体返回 null / 坏记录被剔除', async () => {
    const file = path.join(root, '.modelvault', 'index.json')
    await fs.mkdir(path.dirname(file), { recursive: true })
    await fs.writeFile(file, '{broken')
    expect(await readLibraryIndex(root)).toBeNull()

    await fs.writeFile(
      file,
      JSON.stringify({
        version: INDEX_VERSION,
        root,
        savedAt: 1,
        durationMs: 1,
        models: [model('ok.safetensors'), null, { id: '', name: 'x' }, 'bad'],
      }),
    )
    const cached = await readLibraryIndex(root)
    expect(cached.models).toHaveLength(1)
    expect(cached.models[0].name).toBe('ok.safetensors')
  })
})

describe('OPT-03 大库索引写盘降载', () => {
  it('内容未变化时跳过重复写盘（savedAt/durationMs 不参与指纹）', async () => {
    const models = [model('a.safetensors'), model('b.safetensors')]
    expect(await writeLibraryIndex(root, { models, durationMs: 123 })).toBe(
      true,
    )
    const file = path.join(root, '.modelvault', 'index.json')
    const first = JSON.parse(await fs.readFile(file, 'utf-8'))
    await new Promise((resolve) => setTimeout(resolve, 10))

    // 内容完全一致：即使扫描耗时不同也不重写
    expect(await writeLibraryIndex(root, { models, durationMs: 999 })).toBe(
      true,
    )
    const second = JSON.parse(await fs.readFile(file, 'utf-8'))
    expect(second.savedAt).toBe(first.savedAt)
    expect(second.durationMs).toBe(123)

    // 内容变化必须写盘
    models[0].size = 2
    expect(await writeLibraryIndex(root, { models, durationMs: 456 })).toBe(
      true,
    )
    const third = JSON.parse(await fs.readFile(file, 'utf-8'))
    expect(third.models[0].size).toBe(2)
    expect(third.savedAt).toBeGreaterThanOrEqual(first.savedAt)
  })

  it('索引文件被外部删除时即使指纹一致也重新写入', async () => {
    const models = [model('a.safetensors')]
    await writeLibraryIndex(root, { models })
    const file = path.join(root, '.modelvault', 'index.json')
    await fs.rm(file)
    expect(await writeLibraryIndex(root, { models })).toBe(true)
    await expect(fs.access(file)).resolves.toBeUndefined()
  })

  it('超过阈值时走 JSON worker 序列化路径', async () => {
    setIndexWorkerThresholdForTests(0)
    const models = [model('a.safetensors'), model('b.safetensors')]
    expect(await writeLibraryIndex(root, { models, durationMs: 7 })).toBe(true)
    const cached = await readLibraryIndex(root)
    expect(cached.models).toEqual(models)
    expect(cached.durationMs).toBe(7)
  })

  it('局部索引更新合并入队，flush 后一次应用全部变化', async () => {
    await writeLibraryIndex(root, { models: [model('a.safetensors')] })
    queueLibraryIndexUpdate(root, {
      upsertModels: [model('b.safetensors')],
    })
    queueLibraryIndexUpdate(root, {
      upsertModels: [model('c.safetensors')],
      removeIds: [path.join(root, 'a.safetensors')],
    })
    expect(getQueuedIndexUpdateCountForTests()).toBe(1)

    await flushIndexWrites()
    expect(getQueuedIndexUpdateCountForTests()).toBe(0)
    const cached = await readLibraryIndex(root)
    expect(cached.models.map((m) => m.name)).toEqual([
      'b.safetensors',
      'c.safetensors',
    ])
  })
})

describe('updateLibraryIndex（O8 增量维护）', () => {
  it('受影响子树内旧记录移除、incoming 更新、子树外保留；durationMs 不丢', async () => {
    await writeLibraryIndex(root, {
      models: [
        model('a.safetensors'),
        model('lora/old.safetensors', { relDir: 'lora' }),
        model('ckpt/keep.safetensors', { relDir: 'ckpt' }),
      ],
      durationMs: 99,
    })

    const ok = await updateLibraryIndex(root, {
      upsertModels: [model('lora/new.safetensors', { relDir: 'lora' })],
      affectedDirs: ['lora'],
    })

    expect(ok).toBe(true)
    const cached = await readLibraryIndex(root)
    const ids = cached.models.map((m) => path.basename(m.id))
    expect(ids).toContain('a.safetensors')
    expect(ids).toContain('ckpt/keep.safetensors'.split('/').pop())
    expect(ids).toContain('new.safetensors')
    expect(ids).not.toContain('old.safetensors')
    expect(cached.durationMs).toBe(99)
  })

  it('removeIds 精确移除（删除模型），大小写不敏感', async () => {
    const target = model('gone.safetensors')
    await writeLibraryIndex(root, {
      models: [target, model('keep.safetensors')],
    })

    expect(
      await updateLibraryIndex(root, { removeIds: [target.id.toUpperCase()] }),
    ).toBe(true)
    const cached = await readLibraryIndex(root)
    expect(cached.models.map((m) => m.name)).toEqual(['keep.safetensors'])
  })

  it('仅 removeIds 的更新不遍历全库 id 映射，移除结果不变', async () => {
    const target = model('gone.safetensors')
    const bulk = []
    for (let i = 0; i < 500; i++) bulk.push(model(`bulk-${i}.safetensors`))
    await writeLibraryIndex(root, { models: [target, ...bulk] })

    expect(await updateLibraryIndex(root, { removeIds: [target.id] })).toBe(
      true,
    )
    // 删除路径的候选集只有 removeIds：不应再全表遍历 id 映射
    expect(getLastRemoveScanVisitsForTests()).toBe(0)

    const cached = await readLibraryIndex(root)
    expect(cached.models).toHaveLength(500)
    expect(cached.models.some((m) => m.name === 'gone.safetensors')).toBe(false)
  })

  it('带受影响子树的更新仍遍历 id 映射，子树移除语义不变', async () => {
    await writeLibraryIndex(root, {
      models: [
        model('lora/a.safetensors', { relDir: 'lora' }),
        model('ckpt/b.safetensors', { relDir: 'ckpt' }),
      ],
    })

    expect(await updateLibraryIndex(root, { affectedDirs: ['lora'] })).toBe(
      true,
    )
    // 子树判定需要逐条比较 relDir：遍历条数等于当时的 id 映射规模
    expect(getLastRemoveScanVisitsForTests()).toBe(2)

    const cached = await readLibraryIndex(root)
    expect(cached.models.map((m) => m.name)).toEqual(['b.safetensors'])
  })

  it('upsert 已存在 id 时以新记录替换，不产生重复条目', async () => {
    await writeLibraryIndex(root, {
      models: [model('a.safetensors', { size: 1 })],
    })

    await updateLibraryIndex(root, {
      upsertModels: [model('a.safetensors', { size: 2, note: '新记录' })],
    })

    const cached = await readLibraryIndex(root)
    expect(cached.models).toHaveLength(1)
    expect(cached.models[0]).toMatchObject({ size: 2, note: '新记录' })
  })

  it('索引缺失/损坏时跳过，不凭空创建不完整索引', async () => {
    expect(
      await updateLibraryIndex(root, {
        upsertModels: [model('a.safetensors')],
      }),
    ).toBe(false)
    await expect(
      fs.access(path.join(root, '.modelvault', 'index.json')),
    ).rejects.toThrow()

    const file = path.join(root, '.modelvault', 'index.json')
    await fs.mkdir(path.dirname(file), { recursive: true })
    await fs.writeFile(file, '{broken')
    expect(
      await updateLibraryIndex(root, {
        upsertModels: [model('a.safetensors')],
      }),
    ).toBe(false)
  })

  it('旧记录缺 relDir 时按 id 推导目录，仍能正确按子树清理', async () => {
    const legacy = model('lora/legacy.safetensors')
    delete legacy.relDir
    await writeLibraryIndex(root, { models: [legacy, model('a.safetensors')] })

    await updateLibraryIndex(root, { affectedDirs: ['lora'] })

    const cached = await readLibraryIndex(root)
    expect(cached.models.map((m) => path.basename(m.id))).toEqual([
      'a.safetensors',
    ])
  })

  it('excludeDirs（B5）：失败子树的旧记录保留，兄弟子树照常移除', async () => {
    await writeLibraryIndex(root, {
      models: [
        model('a.safetensors'),
        model('lora/locked.safetensors', { relDir: 'lora/locked' }),
        model('lora/free.safetensors', { relDir: 'lora/free' }),
      ],
      durationMs: 1,
    })

    // 扫描子树 lora，其中 lora/locked 读取失败：仅 lora/free 被清理
    const ok = await updateLibraryIndex(root, {
      upsertModels: [],
      affectedDirs: ['lora'],
      excludeDirs: ['lora/locked'],
    })

    expect(ok).toBe(true)
    const cached = await readLibraryIndex(root)
    const ids = cached.models.map((m) => path.basename(m.id))
    expect(ids).toContain('locked.safetensors')
    expect(ids).not.toContain('free.safetensors')
    expect(ids).toContain('a.safetensors')
  })

  it('并发增量更新经串行链合并，不丢失任一变更', async () => {
    await writeLibraryIndex(root, { models: [model('a.safetensors')] })

    await Promise.all([
      updateLibraryIndex(root, { upsertModels: [model('b.safetensors')] }),
      updateLibraryIndex(root, {
        removeIds: [path.join(root, 'a.safetensors')],
      }),
    ])

    const cached = await readLibraryIndex(root)
    expect(cached.models.map((m) => path.basename(m.id))).toEqual([
      'b.safetensors',
    ])
  })
})

describe('O9 增量日志（局部更新不再整库读改写）', () => {
  const indexPath = () => path.join(root, '.modelvault', 'index.json')
  const journalDir = () => path.join(root, '.modelvault', 'index-journal')
  const journalFiles = async () =>
    (await fs.readdir(journalDir())).filter((name) => name.endsWith('.json'))

  it('局部更新只追加增量日志，不重写整份索引', async () => {
    await writeLibraryIndex(root, {
      models: [model('a.safetensors')],
      durationMs: 42,
    })
    const before = await fs.stat(indexPath())
    const rawBefore = await fs.readFile(indexPath(), 'utf-8')

    expect(
      await updateLibraryIndex(root, {
        upsertModels: [model('b.safetensors')],
      }),
    ).toBe(true)

    // 索引文件未被触碰：mtime/大小/内容全部不变，写盘量只与变更条目相关
    const after = await fs.stat(indexPath())
    expect(after.mtimeMs).toBe(before.mtimeMs)
    expect(after.size).toBe(before.size)
    expect(await fs.readFile(indexPath(), 'utf-8')).toBe(rawBefore)

    const files = await journalFiles()
    expect(files).toHaveLength(1)
    const delta = JSON.parse(
      await fs.readFile(path.join(journalDir(), files[0]), 'utf-8'),
    )
    expect(delta.upserts).toHaveLength(1)
    expect(delta.upserts[0].name).toBe('b.safetensors')

    // 读取侧回放：逻辑视图与旧「整库读改写」一致，durationMs 不丢
    const cached = await readLibraryIndex(root)
    expect(cached.models.map((m) => m.name).sort()).toEqual([
      'a.safetensors',
      'b.safetensors',
    ])
    expect(cached.durationMs).toBe(42)
  })

  it('单次局部更新的写盘量正比于变更条目，而非整库规模', async () => {
    // 300 条带备注的记录：整份索引约 150KB 量级
    const models = []
    for (let i = 0; i < 300; i++) {
      models.push(model(`bulk-${i}.safetensors`, { note: 'x'.repeat(200) }))
    }
    await writeLibraryIndex(root, { models })
    const indexSize = (await fs.stat(indexPath())).size
    expect(indexSize).toBeGreaterThan(50 * 1024)

    expect(
      await updateLibraryIndex(root, {
        upsertModels: [model('one.safetensors', { note: 'x'.repeat(200) })],
      }),
    ).toBe(true)

    const files = await journalFiles()
    const deltaSize = (await fs.stat(path.join(journalDir(), files[0]))).size
    // 单条变更的日志只有整份索引的一个零头（旧实现每次重写整份索引）
    expect(deltaSize).toBeLessThan(indexSize / 20)
    // 逻辑视图仍完整：300 条旧记录 + 1 条新增
    const cached = await readLibraryIndex(root)
    expect(cached.models).toHaveLength(301)
  })

  it('增量日志达到文件数阈值后合并为完整快照并清空日志', async () => {
    await writeLibraryIndex(root, { models: [model('base.safetensors')] })
    for (let i = 0; i < 8; i++) {
      expect(
        await updateLibraryIndex(root, {
          upsertModels: [model(`n-${i}.safetensors`)],
        }),
      ).toBe(true)
    }

    // 第 8 批触发合并：日志目录清空，快照包含全部逻辑条目
    await expect(fs.access(journalDir())).rejects.toThrow()
    const raw = JSON.parse(await fs.readFile(indexPath(), 'utf-8'))
    expect(raw.models.map((m) => m.name).sort()).toEqual([
      'base.safetensors',
      'n-0.safetensors',
      'n-1.safetensors',
      'n-2.safetensors',
      'n-3.safetensors',
      'n-4.safetensors',
      'n-5.safetensors',
      'n-6.safetensors',
      'n-7.safetensors',
    ])
    // 快照记录已并入的批次名：即使日志清理失败，旧批次也不会重复回放
    expect(raw.journalThrough.startsWith('delta-')).toBe(true)
    // 合并后读取仍然一致
    const cached = await readLibraryIndex(root)
    expect(cached.models).toHaveLength(9)
  })

  it('flush 收尾把增量日志合并进快照（下次启动无需回放）', async () => {
    await writeLibraryIndex(root, { models: [model('a.safetensors')] })
    queueLibraryIndexUpdate(root, {
      upsertModels: [model('b.safetensors')],
    })
    await flushIndexWrites()

    await expect(fs.access(journalDir())).rejects.toThrow()
    const raw = JSON.parse(await fs.readFile(indexPath(), 'utf-8'))
    expect(raw.models.map((m) => m.name).sort()).toEqual([
      'a.safetensors',
      'b.safetensors',
    ])
  })

  it('索引文件被外部改写后重建状态，增量不重复也不丢失', async () => {
    await writeLibraryIndex(root, {
      models: [model('a.safetensors')],
    })
    // 先在增量日志里留下 b
    await updateLibraryIndex(root, { upsertModels: [model('b.safetensors')] })

    // 模拟外部进程用新快照覆盖 index.json（新增 c，保留 a；日志未清）
    const external = {
      version: INDEX_VERSION,
      root,
      savedAt: Date.now(),
      durationMs: 7,
      models: [model('a.safetensors'), model('c.safetensors')],
    }
    await fs.writeFile(indexPath(), JSON.stringify(external))

    // 状态按新文件签名重建，再移除 b：b 来自日志回放，c 来自外部快照
    expect(
      await updateLibraryIndex(root, {
        removeIds: [path.join(root, 'b.safetensors')],
      }),
    ).toBe(true)

    const cached = await readLibraryIndex(root)
    expect(cached.models.map((m) => m.name).sort()).toEqual([
      'a.safetensors',
      'c.safetensors',
    ])
  })

  it('单个增量批次损坏时跳过该批，快照内容仍可读', async () => {
    await writeLibraryIndex(root, { models: [model('a.safetensors')] })
    await updateLibraryIndex(root, { upsertModels: [model('b.safetensors')] })

    const files = await journalFiles()
    expect(files).toHaveLength(1)
    await fs.writeFile(path.join(journalDir(), files[0]), '{broken')

    const cached = await readLibraryIndex(root)
    expect(cached.models.map((m) => m.name)).toEqual(['a.safetensors'])
  })
})
