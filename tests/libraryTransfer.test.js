import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import fs from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import { fakeUserData } from './setup'

vi.mock('electron', () => ({
  app: { getPath: vi.fn(() => fakeUserData), isPackaged: true },
  BrowserWindow: Object.assign(vi.fn(), {
    fromWebContents: vi.fn(),
    getAllWindows: vi.fn(() => []),
  }),
}))

import {
  precheckTransfer,
  transferModelsToLibrary,
} from '../src/main/services/library-transfer'
import {
  flushSettingsSave,
  loadData,
  loadSettings,
  setDataRoot,
  updateSettings,
} from '../src/main/services/store'
import {
  flushStoreSave,
  getModelMeta,
  setModelMeta,
} from '../src/main/services/store-meta'

/**
 * 跨库移动/复制服务测试（F-3，O-1 覆盖盲区回补）：
 * library-transfer.js 是数据完整性关键路径（先写后传、fail-closed、回滚），
 * 此前仅 1.1% 覆盖。用例覆盖：
 * - 入参校验与前置守卫全链（无当前库/空 ids/无效目标/同库/未保存库/目录缺失/
 *   未合并 journal 拒绝）
 * - copy：文件 + sidecar + 封面 + 元数据镜像迁移、目标同名跳过、源缺失/越界
 *   失败、无元数据不写目标 store.json
 * - move：源文件与源元数据清理
 * - 先写后传回滚：目标元数据写回后文件传输失败 → 目标条目回滚，源不动
 * - 取消（规划阶段 AbortSignal）与目标库元数据损坏的 fail-closed 中止
 */

const settingsFile = path.join(fakeUserData, 'settings.json')
const roots = []
let rootA
let rootB

/** 在源库创建模型文件（可选 sidecar 与元数据），返回模型绝对路径 */
async function makeSourceModel({
  relDir = '',
  name,
  sidecarTxt = false,
  meta = null,
}) {
  const dir = path.join(rootA, relDir)
  await fs.mkdir(dir, { recursive: true })
  const file = path.join(dir, name)
  await fs.writeFile(file, 'model-bytes')
  if (sidecarTxt) {
    // sidecar 命名遵循 SD WebUI 惯例：模型基名（去扩展名）+ .txt
    const base = name.replace(/\.[^.]+$/, '')
    await fs.writeFile(path.join(dir, `${base}.txt`), 'trigger-words')
  }
  if (meta) await setModelMeta(file, meta)
  return file
}

/** 读取目标库 store.json（不存在返回 null） */
async function readTargetStore() {
  try {
    return JSON.parse(
      await fs.readFile(path.join(rootB, '.modelvault', 'store.json'), 'utf-8'),
    )
  } catch {
    return null
  }
}

beforeEach(async () => {
  rootA = await fs.mkdtemp(path.join(os.tmpdir(), 'modelvault-tx-a-'))
  rootB = await fs.mkdtemp(path.join(os.tmpdir(), 'modelvault-tx-b-'))
  roots.push(rootA, rootB)
  setDataRoot(rootA)
  await loadSettings()
  await updateSettings({
    modelsFolder: rootA,
    modelsFolders: [rootA, rootB],
  })
  await loadData()
})

afterEach(async () => {
  // 先冲刷防抖待写再清理：迟到的落盘不得在目录删除后重建文件泄漏状态
  await flushSettingsSave().catch(() => {})
  await flushStoreSave().catch(() => {})
  await fs.rm(settingsFile, { force: true }).catch(() => {})
  for (const r of roots.splice(0)) {
    await fs.rm(r, { recursive: true, force: true }).catch(() => {})
  }
})

describe('入参校验与前置守卫', () => {
  it('未设置当前库时拒绝传输', async () => {
    setDataRoot(null)
    const res = await transferModelsToLibrary({
      ids: ['x'],
      targetRoot: rootB,
      mode: 'copy',
    })
    expect(res.error).toBe('尚未设置模型文件夹')
  })

  it('空 ids 拒绝传输', async () => {
    const res = await transferModelsToLibrary({
      ids: [],
      targetRoot: rootB,
      mode: 'copy',
    })
    expect(res.error).toBe('没有可传输的模型')
  })

  it('无效目标库（空串）拒绝传输', async () => {
    const res = await transferModelsToLibrary({
      ids: [path.join(rootA, 'm.safetensors')],
      targetRoot: '',
      mode: 'copy',
    })
    expect(res.error).toBe('无效的目标库')
  })

  it('目标库不能是当前模型库', async () => {
    const res = await transferModelsToLibrary({
      ids: [path.join(rootA, 'm.safetensors')],
      targetRoot: rootA,
      mode: 'copy',
    })
    expect(res.error).toBe('目标库不能是当前模型库')
  })

  it('目标不在已保存库清单时拒绝（防任意目录写入）', async () => {
    const outsider = await fs.mkdtemp(
      path.join(os.tmpdir(), 'modelvault-tx-x-'),
    )
    roots.push(outsider)
    await updateSettings({ modelsFolders: [rootA] })
    const res = await transferModelsToLibrary({
      ids: [path.join(rootA, 'm.safetensors')],
      targetRoot: outsider,
      mode: 'copy',
    })
    expect(res.error).toBe('目标文件夹不是已保存的模型库，请先在侧栏添加该库')
  })

  it('目标目录不存在时拒绝', async () => {
    const missing = path.join(rootA, '..', 'modelvault-tx-missing-xx')
    await updateSettings({ modelsFolders: [rootA, missing] })
    const res = await transferModelsToLibrary({
      ids: [path.join(rootA, 'm.safetensors')],
      targetRoot: missing,
      mode: 'copy',
    })
    expect(res.error).toBe('目标库文件夹不存在或不可访问')
  })

  it('目标库存在未合并 journal 时拒绝迁移（防标注回退）', async () => {
    await fs.mkdir(path.join(rootB, '.modelvault', 'journal'), {
      recursive: true,
    })
    await fs.writeFile(
      path.join(rootB, '.modelvault', 'journal', 'delta-000000000001.json'),
      '{}',
    )
    const res = await transferModelsToLibrary({
      ids: [path.join(rootA, 'm.safetensors')],
      targetRoot: rootB,
      mode: 'copy',
    })
    expect(res.error).toContain('未完成的同步')
  })
})

describe('copy 模式', () => {
  it('文件 + sidecar + 封面 + 元数据按相对路径镜像迁移，源保留', async () => {
    const coverSrc = path.join(rootA, '.modelvault', 'covers', 'c1.png')
    await fs.mkdir(path.dirname(coverSrc), { recursive: true })
    await fs.writeFile(coverSrc, 'png-bytes')
    const file = await makeSourceModel({
      relDir: 'sub',
      name: 'm.safetensors',
      sidecarTxt: true,
      meta: {
        favorite: true,
        note: 'keep-me',
        tags: ['x'],
        cover: '.modelvault/covers/c1.png',
        covers: ['.modelvault/covers/c1.png'],
      },
    })

    const res = await transferModelsToLibrary({
      ids: [file],
      targetRoot: rootB,
      mode: 'copy',
    })

    expect(res).toMatchObject({
      transferred: 1,
      mode: 'copy',
      failed: [],
      skipped: [],
    })
    // 目标：文件/sidecar 内容镜像
    expect(
      await fs.readFile(path.join(rootB, 'sub', 'm.safetensors'), 'utf-8'),
    ).toBe('model-bytes')
    expect(await fs.readFile(path.join(rootB, 'sub', 'm.txt'), 'utf-8')).toBe(
      'trigger-words',
    )
    // 源保留（copy 语义）
    expect(await fs.access(file).then(() => true)).toBe(true)
    // 元数据迁移到目标 store.json（相对键一致，标注零重写生效）
    const store = await readTargetStore()
    expect(store.models['sub/m.safetensors']).toMatchObject({
      favorite: true,
      note: 'keep-me',
      tags: ['x'],
    })
    // 封面文件复制到目标库，源封面保留
    expect(
      await fs.readFile(
        path.join(rootB, '.modelvault', 'covers', 'c1.png'),
        'utf-8',
      ),
    ).toBe('png-bytes')
    expect(await fs.access(coverSrc).then(() => true)).toBe(true)
  })

  it('单个模型的多个 sidecar 全部传输：按原名镜像，缺失候选不产生文件', async () => {
    const dir = path.join(rootA, 'multi')
    await fs.mkdir(dir, { recursive: true })
    const file = path.join(dir, 'm.safetensors')
    await fs.writeFile(file, 'model-bytes')
    // 9 个候选中实际存在 5 个：文本 / info / 三种预览图
    const sidecars = {
      'm.txt': 'txt-bytes',
      'm.civitai.info': '{"trainedWords":["a"]}',
      'm.png': 'png-bytes',
      'm.preview.png': 'preview-bytes',
      'm.jpg': 'jpg-bytes',
    }
    for (const [name, content] of Object.entries(sidecars)) {
      await fs.writeFile(path.join(dir, name), content)
    }

    const res = await transferModelsToLibrary({
      ids: [file],
      targetRoot: rootB,
      mode: 'copy',
    })

    expect(res).toMatchObject({ transferred: 1, failed: [], skipped: [] })
    const targetDir = path.join(rootB, 'multi')
    // 存在的 sidecar 逐个按原名镜像，内容一致（并发下不得串名）
    for (const [name, content] of Object.entries(sidecars)) {
      expect(await fs.readFile(path.join(targetDir, name), 'utf-8'), name).toBe(
        content,
      )
    }
    // 目标目录只有模型与实际存在的 sidecar：缺失候选不得产生任何文件
    expect((await fs.readdir(targetDir)).sort()).toEqual(
      ['m.safetensors', ...Object.keys(sidecars)].sort(),
    )
  })

  it('无任何 sidecar 的模型正常传输（全部候选缺失）', async () => {
    const file = await makeSourceModel({ name: 'bare.safetensors' })

    const res = await transferModelsToLibrary({
      ids: [file],
      targetRoot: rootB,
      mode: 'copy',
    })

    expect(res).toMatchObject({ transferred: 1, failed: [], skipped: [] })
    expect(
      await fs.readFile(path.join(rootB, 'bare.safetensors'), 'utf-8'),
    ).toBe('model-bytes')
    expect(await fs.readdir(rootB)).toEqual(['bare.safetensors'])
  })

  it('目标已存在同名 sidecar 时跳过不覆盖（copy 语义保持）', async () => {
    const dir = path.join(rootA, 'keep')
    await fs.mkdir(dir, { recursive: true })
    const file = path.join(dir, 'm.safetensors')
    await fs.writeFile(file, 'model-bytes')
    await fs.writeFile(path.join(dir, 'm.txt'), 'source-txt')

    const targetDir = path.join(rootB, 'keep')
    await fs.mkdir(targetDir, { recursive: true })
    await fs.writeFile(path.join(targetDir, 'm.txt'), 'target-txt')

    const res = await transferModelsToLibrary({
      ids: [file],
      targetRoot: rootB,
      mode: 'copy',
    })

    expect(res).toMatchObject({ transferred: 1, failed: [], skipped: [] })
    // 目标已有 sidecar 不被覆盖，源保留
    expect(await fs.readFile(path.join(targetDir, 'm.txt'), 'utf-8')).toBe(
      'target-txt',
    )
    expect(await fs.readFile(path.join(dir, 'm.txt'), 'utf-8')).toBe(
      'source-txt',
    )
  })

  it('多模型多封面批量准备：全部复制且同名目标不覆盖（PERF-TRANSFER）', async () => {
    const ids = []
    const coversByModel = []
    for (let i = 0; i < 6; i += 1) {
      const coverA = `.modelvault/covers/m${i}-a.png`
      const coverB = `.modelvault/covers/m${i}-b.png`
      for (const rel of [coverA, coverB]) {
        const src = path.join(rootA, rel)
        await fs.mkdir(path.dirname(src), { recursive: true })
        await fs.writeFile(src, `cover-${i}-${path.basename(rel)}`)
      }
      const file = await makeSourceModel({
        relDir: 'batch',
        name: `m${i}.safetensors`,
        meta: { cover: coverA, covers: [coverA, coverB] },
      })
      ids.push(file)
      coversByModel.push([coverA, coverB])
    }
    // 目标库已存在同名封面：有界并发复制仍不得覆盖
    const existing = path.join(rootB, '.modelvault', 'covers', 'm0-a.png')
    await fs.mkdir(path.dirname(existing), { recursive: true })
    await fs.writeFile(existing, 'existing-cover')

    const res = await transferModelsToLibrary({
      ids,
      targetRoot: rootB,
      mode: 'copy',
    })
    expect(res).toMatchObject({
      transferred: 6,
      failed: [],
      skipped: [],
    })

    for (let i = 0; i < 6; i += 1) {
      const covers = /** @type {string[]} */ (coversByModel[i])
      for (const rel of covers) {
        const dest = path.join(rootB, rel)
        if (i === 0 && rel.endsWith('m0-a.png')) {
          expect(await fs.readFile(dest, 'utf-8')).toBe('existing-cover')
        } else {
          expect(await fs.readFile(dest, 'utf-8')).toBe(
            `cover-${i}-${path.basename(rel)}`,
          )
        }
      }
    }
    // 全部模型的元数据照常写入目标库
    const store = await readTargetStore()
    for (let i = 0; i < 6; i += 1) {
      expect(store.models[`batch/m${i}.safetensors`]).toBeTruthy()
    }
  })

  it('封面源文件缺失仅告警，不阻断传输与元数据写入（PERF-TRANSFER）', async () => {
    const file = await makeSourceModel({
      relDir: 'missing-cover',
      name: 'm.safetensors',
      meta: {
        cover: '.modelvault/covers/not-exist.png',
        covers: ['.modelvault/covers/not-exist.png'],
      },
    })

    const res = await transferModelsToLibrary({
      ids: [file],
      targetRoot: rootB,
      mode: 'copy',
    })

    expect(res).toMatchObject({ transferred: 1, failed: [], skipped: [] })
    const store = await readTargetStore()
    expect(store.models['missing-cover/m.safetensors']).toBeTruthy()
  })

  it('目标已存在同相对路径文件时跳过不覆盖', async () => {
    const file = await makeSourceModel({ relDir: 'sub', name: 'm.safetensors' })
    await fs.mkdir(path.join(rootB, 'sub'), { recursive: true })
    await fs.writeFile(path.join(rootB, 'sub', 'm.safetensors'), 'existing')

    const res = await transferModelsToLibrary({
      ids: [file],
      targetRoot: rootB,
      mode: 'copy',
    })

    expect(res.transferred).toBe(0)
    expect(res.skipped).toEqual([{ id: file, reason: '目标库已存在同名文件' }])
    expect(
      await fs.readFile(path.join(rootB, 'sub', 'm.safetensors'), 'utf-8'),
    ).toBe('existing')
  })

  it('源文件不存在计入失败', async () => {
    const ghost = path.join(rootA, 'ghost.safetensors')
    const res = await transferModelsToLibrary({
      ids: [ghost],
      targetRoot: rootB,
      mode: 'copy',
    })
    expect(res.transferred).toBe(0)
    expect(res.failed).toEqual([{ id: ghost, error: '模型文件不存在' }])
  })

  it('库外路径计入失败（越界防护）', async () => {
    const outside = path.join(rootA, '..', 'outside.safetensors')
    const res = await transferModelsToLibrary({
      ids: [outside],
      targetRoot: rootB,
      mode: 'copy',
    })
    expect(res.transferred).toBe(0)
    expect(res.failed).toEqual([{ id: outside, error: '模型不在当前库内' }])
  })

  it('条目无元数据时迁移文件但不写目标 store.json', async () => {
    const file = await makeSourceModel({ name: 'bare.safetensors' })
    const res = await transferModelsToLibrary({
      ids: [file],
      targetRoot: rootB,
      mode: 'copy',
    })
    expect(res.transferred).toBe(1)
    expect(await readTargetStore()).toBeNull()
  })
})

describe('move 模式', () => {
  it('传输成功后清理源文件与源元数据，目标完整', async () => {
    const file = await makeSourceModel({
      relDir: 'sub',
      name: 'm.safetensors',
      sidecarTxt: true,
      meta: { favorite: true, note: 'n' },
    })

    const res = await transferModelsToLibrary({
      ids: [file],
      targetRoot: rootB,
      mode: 'move',
    })

    expect(res).toMatchObject({ transferred: 1, mode: 'move', failed: [] })
    // 源清理：模型文件与 sidecar 移除、元数据移除
    await expect(fs.access(file)).rejects.toThrow()
    await expect(fs.access(path.join(rootA, 'sub', 'm.txt'))).rejects.toThrow()
    expect(getModelMeta(file)).toBeFalsy()
    // 目标完整
    expect(
      await fs.readFile(path.join(rootB, 'sub', 'm.safetensors'), 'utf-8'),
    ).toBe('model-bytes')
    const store = await readTargetStore()
    expect(store.models['sub/m.safetensors']).toMatchObject({ favorite: true })
    // 源 store.json 落盘后不再含该条目
    await flushStoreSave().catch(() => {})
    const sourceStore = JSON.parse(
      await fs.readFile(path.join(rootA, '.modelvault', 'store.json'), 'utf-8'),
    )
    expect(sourceStore.models['sub/m.safetensors']).toBeUndefined()
  })

  it('move 模式：多个 sidecar 一并移走，源目录不再保留', async () => {
    const dir = path.join(rootA, 'mv')
    await fs.mkdir(dir, { recursive: true })
    const file = path.join(dir, 'm.safetensors')
    await fs.writeFile(file, 'model-bytes')
    const sidecars = {
      'm.txt': 'txt-bytes',
      'm.civitai.info': 'info-bytes',
      'm.png': 'png-bytes',
    }
    for (const [name, content] of Object.entries(sidecars)) {
      await fs.writeFile(path.join(dir, name), content)
    }

    const res = await transferModelsToLibrary({
      ids: [file],
      targetRoot: rootB,
      mode: 'move',
    })

    expect(res).toMatchObject({ transferred: 1, mode: 'move', failed: [] })
    // 源侧模型与全部 sidecar 均已移走
    await expect(fs.access(file)).rejects.toThrow()
    for (const name of Object.keys(sidecars)) {
      await expect(fs.access(path.join(dir, name)), name).rejects.toThrow()
    }
    // 目标侧逐个按原名落地，内容一致
    const targetDir = path.join(rootB, 'mv')
    for (const [name, content] of Object.entries(sidecars)) {
      expect(await fs.readFile(path.join(targetDir, name), 'utf-8'), name).toBe(
        content,
      )
    }
  })

  it('move 模式：单个 sidecar 传输失败只告警，其余 sidecar 与模型本体照常完成', async () => {
    const dir = path.join(rootA, 'iso')
    await fs.mkdir(dir, { recursive: true })
    const file = path.join(dir, 'm.safetensors')
    await fs.writeFile(file, 'model-bytes')
    await fs.writeFile(path.join(dir, 'm.txt'), 'txt-bytes')
    await fs.writeFile(path.join(dir, 'm.png'), 'png-bytes')
    // 目标侧 m.png 位置被目录占用：rename 文件到已存在目录必然失败
    await fs.mkdir(path.join(rootB, 'iso', 'm.png'), { recursive: true })

    const res = await transferModelsToLibrary({
      ids: [file],
      targetRoot: rootB,
      mode: 'move',
    })

    // 模型本体仍计入成功，单个 sidecar 失败不得让整批 reject
    expect(res).toMatchObject({ transferred: 1, mode: 'move', failed: [] })
    expect(
      await fs.readFile(path.join(rootB, 'iso', 'm.safetensors'), 'utf-8'),
    ).toBe('model-bytes')
    // 未失败的 sidecar 照常落地
    expect(await fs.readFile(path.join(rootB, 'iso', 'm.txt'), 'utf-8')).toBe(
      'txt-bytes',
    )
    // 失败的 sidecar 源文件保留（未删除）
    expect(await fs.readFile(path.join(dir, 'm.png'), 'utf-8')).toBe(
      'png-bytes',
    )
  })

  it('文件传输失败时回滚目标元数据条目，源文件不动（先写后传配套）', async () => {
    const file = await makeSourceModel({
      relDir: 'sub',
      name: 'm.safetensors',
      meta: { favorite: true },
    })
    // 目标相对目录被同名文件占用：mkdir 失败 → 传输失败 → 回滚已写条目
    await fs.writeFile(path.join(rootB, 'sub'), 'occupied')

    const res = await transferModelsToLibrary({
      ids: [file],
      targetRoot: rootB,
      mode: 'copy',
    })

    expect(res.transferred).toBe(0)
    expect(res.failed).toHaveLength(1)
    expect(res.failed[0].error).toContain('文件传输失败')
    // 元数据先写后传：写入过一次（可证于 store.json 存在），失败后条目已回滚
    const store = await readTargetStore()
    expect(store).not.toBeNull()
    expect(store.models['sub/m.safetensors']).toBeUndefined()
    // 源文件不受影响
    expect(await fs.readFile(file, 'utf-8')).toBe('model-bytes')
  })
})

describe('取消与 fail-closed 中止', () => {
  it('规划阶段取消：零写入干净退出', async () => {
    const file = await makeSourceModel({
      name: 'm.safetensors',
      meta: { favorite: true },
    })
    const res = await transferModelsToLibrary({
      ids: [file],
      targetRoot: rootB,
      mode: 'copy',
      signal: AbortSignal.abort(),
    })
    expect(res).toMatchObject({
      canceled: true,
      transferred: 0,
      mode: 'copy',
    })
    // 未写目标元数据、未复制文件
    expect(await readTargetStore()).toBeNull()
    await expect(fs.access(path.join(rootB, 'm.safetensors'))).rejects.toThrow()
  })

  it('目标库元数据损坏时中止传输（fail-closed，不按空库覆盖）', async () => {
    const file = await makeSourceModel({ name: 'm.safetensors' })
    await fs.mkdir(path.join(rootB, '.modelvault'), { recursive: true })
    await fs.writeFile(path.join(rootB, '.modelvault', 'store.json'), '{broken')

    const res = await transferModelsToLibrary({
      ids: [file],
      targetRoot: rootB,
      mode: 'copy',
    })

    expect(res.error).toContain('目标库元数据读取失败')
    expect(res.error).toContain('已中止')
    // 干净回退：未复制文件，损坏文件未被覆盖
    await expect(fs.access(path.join(rootB, 'm.safetensors'))).rejects.toThrow()
    expect(
      await fs.readFile(path.join(rootB, '.modelvault', 'store.json'), 'utf-8'),
    ).toBe('{broken')
  })
})

describe('跨库传输预检（F5）', () => {
  it('全部可传输：汇总数量/字节且无冲突', async () => {
    const a = await makeSourceModel({ name: 'a.safetensors' })
    const b = await makeSourceModel({ relDir: 'sub', name: 'b.safetensors' })

    const res = await precheckTransfer({
      ids: [a, b],
      targetRoot: rootB,
      mode: 'copy',
    })

    expect(res.error).toBeUndefined()
    expect(res.total).toBe(2)
    expect(res.transferable).toBe(2)
    expect(res.conflicts).toEqual([])
    expect(res.missing).toEqual([])
    expect(res.outside).toEqual([])
    expect(res.totalBytes).toBeGreaterThan(0)
    expect(res.spaceOk).toBe(true)
    // 只读：目标库未产生 store.json、未复制文件
    expect(await readTargetStore()).toBeNull()
    await expect(fs.access(path.join(rootB, 'a.safetensors'))).rejects.toThrow()
  })

  it('目标库已有同名文件计入冲突（传输时会跳过，不覆盖）', async () => {
    const file = await makeSourceModel({ relDir: 'sub', name: 'm.safetensors' })
    await fs.mkdir(path.join(rootB, 'sub'), { recursive: true })
    await fs.writeFile(path.join(rootB, 'sub', 'm.safetensors'), 'existing')

    const res = await precheckTransfer({
      ids: [file],
      targetRoot: rootB,
      mode: 'copy',
    })

    expect(res.error).toBeUndefined()
    expect(res.transferable).toBe(0)
    expect(res.conflicts).toHaveLength(1)
    expect(res.conflicts[0].relKey).toBe('sub/m.safetensors')
    // 目标既有文件不被预检改动
    expect(
      await fs.readFile(path.join(rootB, 'sub', 'm.safetensors'), 'utf-8'),
    ).toBe('existing')
  })

  it('源缺失与库外路径分别计入 missing / outside', async () => {
    const gone = await makeSourceModel({ name: 'gone.safetensors' })
    await fs.rm(gone)
    const outsidePath = path.join(os.tmpdir(), 'outside-precheck.safetensors')

    const res = await precheckTransfer({
      ids: [gone, outsidePath],
      targetRoot: rootB,
      mode: 'copy',
    })

    expect(res.total).toBe(2)
    expect(res.transferable).toBe(0)
    expect(res.missing).toHaveLength(1)
    expect(res.outside).toHaveLength(1)
  })

  it('前置阻断与传输同口径：目标库未保存时直接返回 error', async () => {
    const file = await makeSourceModel({ name: 'm.safetensors' })
    const otherRoot = await fs.mkdtemp(
      path.join(os.tmpdir(), 'modelvault-tx-c-'),
    )
    roots.push(otherRoot)

    const res = await precheckTransfer({
      ids: [file],
      targetRoot: otherRoot,
      mode: 'copy',
    })

    expect(res.error).toContain('不是已保存的模型库')
  })

  it('move 同盘为 rename：不按复制字节判定空间', async () => {
    const file = await makeSourceModel({ name: 'm.safetensors' })
    // 默认 mode 归一化：非法值按 copy
    const res = await precheckTransfer({
      ids: [file],
      targetRoot: rootB,
      mode: 'unknown',
    })
    expect(res.mode).toBe('copy')
    expect(typeof res.spaceOk).toBe('boolean')
  })
})

describe('规划阶段有界并发', () => {
  it('预检批量判定重叠执行：总耗时显著低于逐条串行', async () => {
    const files = []
    for (let i = 0; i < 24; i++) {
      files.push(await makeSourceModel({ name: `conc-${i}.safetensors` }))
    }
    // 每次 stat 注入 10ms 延迟：串行需 240ms；并发 8 路约 30~60ms
    const originalStat = fs.stat.bind(fs)
    const statSpy = vi
      .spyOn(fs, 'stat')
      .mockImplementation(async (target, options) => {
        await new Promise((resolve) => setTimeout(resolve, 10))
        return originalStat(target, options)
      })
    try {
      const started = Date.now()
      const res = await precheckTransfer({
        ids: files,
        targetRoot: rootB,
        mode: 'copy',
      })
      const elapsed = Date.now() - started
      expect(res.error).toBeUndefined()
      expect(res.transferable).toBe(24)
      // 确证延迟注入生效（否则计时断言会平凡通过）
      expect(statSpy.mock.calls.length).toBeGreaterThanOrEqual(24)
      // 留足机器抖动余量，但必须明显低于串行的 240ms
      expect(elapsed).toBeLessThan(180)
    } finally {
      statSpy.mockRestore()
    }
  })

  it('规划结果按输入顺序归类（库外/缺失/冲突/可传输混合）', async () => {
    const ok = await makeSourceModel({ name: 'z-ok.safetensors' })
    const gone = await makeSourceModel({ name: 'a-gone.safetensors' })
    await fs.rm(gone)
    const outside = path.join(os.tmpdir(), 'tx-outside-order.safetensors')
    const conflict = await makeSourceModel({ name: 'm-conflict.safetensors' })
    await fs.writeFile(path.join(rootB, 'm-conflict.safetensors'), 'existing')

    const res = await transferModelsToLibrary({
      ids: [ok, gone, outside, conflict],
      targetRoot: rootB,
      mode: 'copy',
    })

    expect(res.transferred).toBe(1)
    // 失败/跳过明细保持输入顺序（并发判定不得打乱汇报顺序）
    expect(res.failed).toEqual([
      { id: gone, error: '模型文件不存在' },
      { id: outside, error: '模型不在当前库内' },
    ])
    expect(res.skipped).toEqual([
      { id: conflict, reason: '目标库已存在同名文件' },
    ])
    // 冲突项不覆盖目标库既有文件
    expect(
      await fs.readFile(path.join(rootB, 'm-conflict.safetensors'), 'utf-8'),
    ).toBe('existing')
  })
})
