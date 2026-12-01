import { describe, it, expect, vi, beforeEach, afterAll } from 'vitest'
import fs from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import { BrowserWindow } from 'electron'
import { fakeUserData } from './setup'
import {
  getRegisteredHandler,
  makeEvent,
  makeWindow,
} from './helpers/modelsIpc'

/**
 * Civitai 域 IPC handler 测试（O7 补强：此前 handler 层近零覆盖）：
 * - civitaiIdentify：越界拒绝、hashMtime 缓存命中零重算（Civitai 识别加速核心）、
 *   未命中经统一入口计算、无匹配 / API 错误三态、URL 与 baseModel 回填写盘
 * - civitaiComplete：补丁合并落盘、applied 透传
 * - civitaiCategory：非 LoRA 跳过、无链接 / 无效链接跳过、type 映射分配、未映射保底
 * - civitaiImportImages：空/超量拒绝、逐张串行（单张失败不中断）、全失败报错
 * - warmupHash：优先级入队即返回
 * 说明：services/civitai 与 hash-warmup 由各自测试文件覆盖，此处全 mock；
 * 元数据读写走真实关联存储（modelsCovers 同款脚手架）。
 */

vi.mock('electron', () => ({
  app: { getPath: vi.fn(() => fakeUserData), isPackaged: true },
  BrowserWindow: Object.assign(vi.fn(), {
    fromWebContents: vi.fn(),
    getAllWindows: vi.fn(() => []),
  }),
  clipboard: { read: vi.fn(), writeText: vi.fn() },
  dialog: { showOpenDialog: vi.fn() },
  ipcMain: { handle: vi.fn() },
  Menu: { buildFromTemplate: vi.fn() },
  shell: { trashItem: vi.fn(), showItemInFolder: vi.fn() },
  net: { fetch: vi.fn() },
  nativeImage: { createFromPath: vi.fn() },
  protocol: { registerSchemesAsPrivileged: vi.fn(), handle: vi.fn() },
}))

vi.mock('../src/main/services/civitai.js', () => ({
  CIVITAI_DISABLED_ERROR: 'Civitai 功能已关闭',
  civitaiCompletePatch: vi.fn(),
  downloadCivitaiImage: vi.fn(),
  fetchCivitaiModelType: vi.fn(),
  fetchCivitaiVersionByHash: vi.fn(),
  parseCivitaiModelId: vi.fn(),
}))

vi.mock('../src/main/services/hash-warmup.js', () => ({
  computeAndCacheHash: vi.fn(),
  requestHashWarmup: vi.fn(),
  setWarmupProgressListener: vi.fn(),
}))

vi.mock('../src/main/services/covers.js', () => ({
  saveCoverBuffer: vi.fn(),
}))

vi.mock('../src/main/ipc/models/covers.js', () => ({
  appendCoverMeta: vi.fn(),
  buildCoverResponse: vi.fn(),
  refreshCoverThumbnail: vi.fn(async () => {}),
}))

vi.mock('../src/main/ipc/models/decorate.js', () => ({
  clearDeferredOwners: vi.fn(),
  resolveCoverSafe: vi.fn((p) => p || ''),
}))

import {
  registerCivitaiHandlers,
  setupWarmupProgressForwarding,
} from '../src/main/ipc/models/civitai'
import {
  civitaiCompletePatch,
  downloadCivitaiImage,
  fetchCivitaiModelType,
  fetchCivitaiVersionByHash,
  parseCivitaiModelId,
} from '../src/main/services/civitai'
import {
  computeAndCacheHash,
  requestHashWarmup,
  setWarmupProgressListener,
} from '../src/main/services/hash-warmup'
import { saveCoverBuffer } from '../src/main/services/covers'
import {
  appendCoverMeta,
  buildCoverResponse,
  refreshCoverThumbnail,
} from '../src/main/ipc/models/covers'
import {
  getModelMeta,
  loadData,
  setDataRoot,
  setModelMeta,
  updateSettings,
} from '../src/main/services/store'

const roots = []
let root

/** 在当前根目录内创建模型占位文件（含子目录），返回绝对路径 */
async function touchModel(rel = 'm.safetensors') {
  const abs = path.join(root, rel)
  await fs.mkdir(path.dirname(abs), { recursive: true })
  await fs.writeFile(abs, 'x')
  return abs
}

/** Civitai 版本反查的成功载荷（handler 透传的信息结构锚点） */
function versionInfo(overrides = {}) {
  return {
    url: 'https://civitai.com/models/1?modelVersionId=11',
    modelName: 'Test Model',
    versionName: 'v1',
    baseModel: 'SDXL 1.0',
    trainedWords: 'trigger, words',
    description: 'desc',
    images: [{ url: 'https://civitai.com/a.png' }],
    ...overrides,
  }
}

beforeEach(async () => {
  vi.mocked(BrowserWindow.fromWebContents).mockReturnValue(makeWindow())
  root = await fs.mkdtemp(path.join(os.tmpdir(), 'modelvault-civ-ipc-'))
  roots.push(root)
  setDataRoot(root)
  await loadData()
  registerCivitaiHandlers()
  civitaiCompletePatch.mockReset()
  downloadCivitaiImage.mockReset()
  fetchCivitaiModelType.mockReset()
  fetchCivitaiVersionByHash.mockReset()
  parseCivitaiModelId.mockReset()
  computeAndCacheHash.mockReset()
  requestHashWarmup.mockReset()
  saveCoverBuffer.mockReset()
  appendCoverMeta.mockReset()
  buildCoverResponse.mockReset()
  vi.mocked(refreshCoverThumbnail).mockClear()
})

afterAll(async () => {
  for (const dir of roots) {
    await fs.rm(dir, { recursive: true, force: true }).catch(() => {})
  }
})

describe('models:civitaiIdentify', () => {
  it('非法 id 与越界 id 拒绝（进入业务代码前短路）', async () => {
    const identify = getRegisteredHandler('models:civitaiIdentify')
    expect(await identify(makeEvent(), { id: '' })).toEqual({
      error: '无效的模型标识',
    })
    expect(
      await identify(makeEvent(), { id: 'D:\\outside\\a.safetensors' }),
    ).toEqual({
      error: '模型不在当前根目录内',
    })
    expect(fetchCivitaiVersionByHash).not.toHaveBeenCalled()
  })

  it('模型文件已被删除时返回整洁错误（不泄漏 ENOENT 原文与路径）', async () => {
    const missing = path.join(root, 'missing.safetensors')
    const res = await getRegisteredHandler('models:civitaiIdentify')(
      makeEvent(),
      { id: missing },
    )
    expect(res).toEqual({ error: '模型文件不存在' })
    expect(computeAndCacheHash).not.toHaveBeenCalled()
    expect(fetchCivitaiVersionByHash).not.toHaveBeenCalled()
  })

  it('hashMtime 缓存命中：零哈希计算，直接反查并回填 URL/baseModel', async () => {
    const id = await touchModel('LoRA\\a.safetensors')
    const { mtimeMs } = await fs.stat(id)
    // 预置缓存哈希（规范化要求 64 位十六进制，与文件 mtime 一致）
    setModelMeta(id, { hash: 'a'.repeat(64), hashMtime: mtimeMs })
    fetchCivitaiVersionByHash.mockResolvedValue({
      found: true,
      info: versionInfo(),
    })

    const res = await getRegisteredHandler('models:civitaiIdentify')(
      makeEvent(),
      { id },
    )

    expect(computeAndCacheHash).not.toHaveBeenCalled()
    // O8：handler 透传取消信号（无 opId 时为 null）
    expect(fetchCivitaiVersionByHash).toHaveBeenCalledWith('a'.repeat(64), null)
    expect(res.found).toBe(true)
    expect(res.url).toBe(versionInfo().url)
    expect(res.info.modelName).toBe('Test Model')
    expect(res.info.trainedWords).toBe('trigger, words')
    const meta = getModelMeta(id)
    expect(meta.civitaiUrl).toBe(versionInfo().url)
    expect(meta.baseModel).toBe('SDXL 1.0')
  })

  it('缓存未命中：经统一入口计算哈希后反查', async () => {
    const id = await touchModel()
    const { mtimeMs } = await fs.stat(id)
    computeAndCacheHash.mockResolvedValue('fresh-hash')
    fetchCivitaiVersionByHash.mockResolvedValue({
      found: true,
      info: versionInfo(),
    })

    await getRegisteredHandler('models:civitaiIdentify')(makeEvent(), { id })

    expect(computeAndCacheHash).toHaveBeenCalledWith(id, mtimeMs, {
      priority: true,
    })
    expect(fetchCivitaiVersionByHash).toHaveBeenCalledWith('fresh-hash', null)
  })

  it('共享哈希被其他前台任务抢占时自动重试一次', async () => {
    const id = await touchModel('retry.safetensors')
    const { mtimeMs } = await fs.stat(id)
    const preempted = new Error('让路')
    preempted.name = 'PreemptedError'
    computeAndCacheHash
      .mockRejectedValueOnce(preempted)
      .mockResolvedValueOnce('retry-hash')
    fetchCivitaiVersionByHash.mockResolvedValue({ found: false })

    const res = await getRegisteredHandler('models:civitaiIdentify')(
      makeEvent(),
      { id },
    )

    expect(res).toEqual({ found: false })
    expect(computeAndCacheHash).toHaveBeenCalledTimes(2)
    expect(computeAndCacheHash).toHaveBeenNthCalledWith(1, id, mtimeMs, {
      priority: true,
    })
    expect(computeAndCacheHash).toHaveBeenNthCalledWith(2, id, mtimeMs, {
      priority: true,
    })
    expect(fetchCivitaiVersionByHash).toHaveBeenCalledWith('retry-hash', null)
  })

  it('已有 baseModel 不覆盖（宁留旧不覆盖）；无匹配与 API 错误透传', async () => {
    const id = await touchModel()
    computeAndCacheHash.mockResolvedValue('h1')
    fetchCivitaiVersionByHash.mockResolvedValue({
      found: true,
      info: versionInfo(),
    })
    await getRegisteredHandler('models:civitaiIdentify')(makeEvent(), { id })
    expect(getModelMeta(id).baseModel).toBe('SDXL 1.0')

    // 预置用户已标注 baseModel，再次识别不得覆盖
    setModelMeta(id, { baseModel: 'Pony' })
    fetchCivitaiVersionByHash.mockResolvedValue({
      found: true,
      info: versionInfo(),
    })
    await getRegisteredHandler('models:civitaiIdentify')(makeEvent(), { id })
    expect(getModelMeta(id).baseModel).toBe('Pony')

    fetchCivitaiVersionByHash.mockResolvedValue({ found: false })
    expect(
      await getRegisteredHandler('models:civitaiIdentify')(makeEvent(), { id }),
    ).toEqual({
      found: false,
    })
    fetchCivitaiVersionByHash.mockResolvedValue({ error: '触发限流' })
    expect(
      await getRegisteredHandler('models:civitaiIdentify')(makeEvent(), { id }),
    ).toEqual({
      error: '触发限流',
    })
  })

  it('fillMissing=true 复用同一次反查生成补丁落盘并透传 applied（FEAT-9）', async () => {
    const id = await touchModel('queue-fill.safetensors')
    computeAndCacheHash.mockResolvedValue('h-fill')
    fetchCivitaiVersionByHash.mockResolvedValue({
      found: true,
      info: versionInfo(),
    })
    civitaiCompletePatch.mockReturnValue({
      patch: { triggerWords: 'my trigger' },
      applied: ['triggerWords'],
    })

    const res = await getRegisteredHandler('models:civitaiIdentify')(
      makeEvent(),
      { id, fillMissing: true },
    )

    expect(res.found).toBe(true)
    expect(res.applied).toEqual(['triggerWords'])
    expect(getModelMeta(id).triggerWords).toBe('my trigger')
    expect(getModelMeta(id).civitaiUrl).toBe(versionInfo().url)
    // 补丁复用同一次反查结果：不额外请求 Civitai
    expect(fetchCivitaiVersionByHash).toHaveBeenCalledTimes(1)

    // 不传 fillMissing：不调补丁构造器、响应无 applied（详情页链路行为不变）
    civitaiCompletePatch.mockClear()
    const res2 = await getRegisteredHandler('models:civitaiIdentify')(
      makeEvent(),
      { id },
    )
    expect(civitaiCompletePatch).not.toHaveBeenCalled()
    expect(res2.applied).toBeUndefined()
  })

  it('OP-D：404 记入未收录负缓存，静默期内同哈希识别零网络快速返回', async () => {
    const id = await touchModel('miss.safetensors')
    computeAndCacheHash.mockResolvedValue('a'.repeat(64))
    fetchCivitaiVersionByHash.mockResolvedValue({ found: false })

    // 首次识别：真实请求 404，写入负缓存（哈希绑定 + 时间戳）
    const first = await getRegisteredHandler('models:civitaiIdentify')(
      makeEvent(),
      { id },
    )
    expect(first).toEqual({ found: false })
    const meta = getModelMeta(id)
    expect(meta.civitaiMissHash).toBe('a'.repeat(64))
    expect(meta.civitaiMissAt).toBeGreaterThan(0)

    // 二次识别（批量链路不传 force）：缓存命中零网络
    const second = await getRegisteredHandler('models:civitaiIdentify')(
      makeEvent(),
      { id },
    )
    expect(second).toEqual({ found: false, cachedMiss: true })
    expect(fetchCivitaiVersionByHash).toHaveBeenCalledTimes(1)
  })

  it('OP-D：force=true（详情页手动识别）绕过负缓存取最新结果', async () => {
    const id = await touchModel('miss-force.safetensors')
    computeAndCacheHash.mockResolvedValue('b'.repeat(64))
    fetchCivitaiVersionByHash.mockResolvedValue({ found: false })

    await getRegisteredHandler('models:civitaiIdentify')(makeEvent(), { id })
    expect(fetchCivitaiVersionByHash).toHaveBeenCalledTimes(1)

    // force 请求：仍走真实网络（模型可能刚被作者上架），404 刷新静默期
    await getRegisteredHandler('models:civitaiIdentify')(makeEvent(), {
      id,
      force: true,
    })
    expect(fetchCivitaiVersionByHash).toHaveBeenCalledTimes(2)
    expect(getModelMeta(id).civitaiMissAt).toBeGreaterThan(
      Date.now() - 60 * 1000,
    )
  })

  it('OP-D：静默期到期后恢复真实请求；识别成功清除负缓存', async () => {
    const id = await touchModel('miss-expire.safetensors')
    const { mtimeMs } = await fs.stat(id)
    // 预置已过期的负缓存（25h 前）
    setModelMeta(id, {
      hash: 'e'.repeat(64),
      hashMtime: mtimeMs,
      civitaiMissHash: 'e'.repeat(64),
      civitaiMissAt: Date.now() - 25 * 60 * 60 * 1000,
    })
    fetchCivitaiVersionByHash.mockResolvedValue({ found: false })

    await getRegisteredHandler('models:civitaiIdentify')(makeEvent(), { id })
    // 过期 → 真实请求，404 刷新静默期
    expect(fetchCivitaiVersionByHash).toHaveBeenCalledTimes(1)

    // 识别成功（手动 force 绕过刷新后的静默期）：负缓存清除（模型上架后
    // 的自愈即刻生效）
    fetchCivitaiVersionByHash.mockResolvedValue({
      found: true,
      info: versionInfo(),
    })
    await getRegisteredHandler('models:civitaiIdentify')(makeEvent(), {
      id,
      force: true,
    })
    const meta = getModelMeta(id)
    expect(meta.civitaiUrl).toBe(versionInfo().url)
    expect(meta.civitaiMissAt).toBe(0)
    expect(meta.civitaiMissHash).toBe('')
  })

  it('OP-D：哈希变化（文件替换）后旧负缓存失效', async () => {
    const id = await touchModel('miss-hash-change.safetensors')
    computeAndCacheHash.mockResolvedValue('9'.repeat(64))
    // 预置针对旧哈希的负缓存（仍在静默期内）
    setModelMeta(id, {
      civitaiMissHash: 'f'.repeat(64),
      civitaiMissAt: Date.now(),
    })
    fetchCivitaiVersionByHash.mockResolvedValue({ found: false })

    await getRegisteredHandler('models:civitaiIdentify')(makeEvent(), { id })

    // miss 绑定的旧哈希与本次哈希不匹配 → 真实请求
    expect(fetchCivitaiVersionByHash).toHaveBeenCalledTimes(1)
    expect(fetchCivitaiVersionByHash).toHaveBeenCalledWith('9'.repeat(64), null)
  })
})

describe('models:civitaiComplete', () => {
  it('反查后按补丁合并落盘，applied 透传', async () => {
    const id = await touchModel()
    computeAndCacheHash.mockResolvedValue('h2')
    const info = versionInfo()
    fetchCivitaiVersionByHash.mockResolvedValue({ found: true, info })
    civitaiCompletePatch.mockReturnValue({
      patch: { triggerWords: 'trigger, words', note: '自动备注' },
      applied: ['triggerWords', 'note'],
    })

    const res = await getRegisteredHandler('models:civitaiComplete')(
      makeEvent(),
      { id },
    )

    expect(res.found).toBe(true)
    expect(res.applied).toEqual(['triggerWords', 'note'])
    expect(res.info.modelName).toBe('Test Model')
    const meta = getModelMeta(id)
    expect(meta.triggerWords).toBe('trigger, words')
    expect(meta.note).toBe('自动备注')
    expect(meta.civitaiUrl).toBe(info.url)
  })

  it('无匹配与 API 错误透传（不写盘）', async () => {
    const id = await touchModel()
    computeAndCacheHash.mockResolvedValue('h3')
    fetchCivitaiVersionByHash.mockResolvedValue({ found: false })
    expect(
      await getRegisteredHandler('models:civitaiComplete')(makeEvent(), { id }),
    ).toEqual({
      found: false,
    })
    fetchCivitaiVersionByHash.mockResolvedValue({ error: 'x' })
    expect(
      await getRegisteredHandler('models:civitaiComplete')(makeEvent(), { id }),
    ).toEqual({
      error: 'x',
    })
    expect(civitaiCompletePatch).not.toHaveBeenCalled()
  })

  it('模型文件已被删除时返回整洁错误（不泄漏 ENOENT 原文与路径）', async () => {
    const missing = path.join(root, 'missing-complete.safetensors')
    const res = await getRegisteredHandler('models:civitaiComplete')(
      makeEvent(),
      { id: missing },
    )
    expect(res).toEqual({ error: '模型文件不存在' })
    expect(computeAndCacheHash).not.toHaveBeenCalled()
    expect(fetchCivitaiVersionByHash).not.toHaveBeenCalled()
    expect(civitaiCompletePatch).not.toHaveBeenCalled()
  })
})

describe('models:civitaiCategory', () => {
  it('非 LoRA 模型跳过（7 类标签为 LoRA 专属维度）', async () => {
    const id = await touchModel('Checkpoint\\a.safetensors')
    const res = await getRegisteredHandler('models:civitaiCategory')(
      makeEvent(),
      { id },
    )
    expect(res).toEqual({ skipped: true, reason: 'not-lora' })
    expect(fetchCivitaiModelType).not.toHaveBeenCalled()
  })

  it('LoRA 无链接 / 链接无效均跳过', async () => {
    const noUrl = await touchModel('LoRA\\b.safetensors')
    expect(
      await getRegisteredHandler('models:civitaiCategory')(makeEvent(), {
        id: noUrl,
      }),
    ).toEqual({
      skipped: true,
    })

    const badUrl = await touchModel('LoRA\\c.safetensors')
    // civitaiUrl 规范化仅放行 civitai.com 页面链接；parseCivitaiModelId 解析
    // 失败（mock 返回 null）模拟「合法链接但提取不到模型 id」的跳过分支
    setModelMeta(badUrl, { civitaiUrl: 'https://civitai.com/models/0' })
    parseCivitaiModelId.mockReturnValue(null)
    expect(
      await getRegisteredHandler('models:civitaiCategory')(makeEvent(), {
        id: badUrl,
      }),
    ).toEqual({
      skipped: true,
      reason: 'invalid-url',
    })
  })

  it('type 映射成功时分配分类标签（覆盖语义）并写盘', async () => {
    const id = await touchModel('LoRA\\d.safetensors')
    setModelMeta(id, {
      civitaiUrl: 'https://civitai.com/models/123',
      subCategory: '',
    })
    parseCivitaiModelId.mockReturnValue('123')
    fetchCivitaiModelType.mockResolvedValue({
      found: true,
      type: 'Character',
      tags: ['style'],
    })

    const res = await getRegisteredHandler('models:civitaiCategory')(
      makeEvent(),
      { id },
    )

    expect(res).toEqual({
      found: true,
      subCategory: 'role',
      type: 'Character',
      meta: expect.anything(),
    })
    expect(getModelMeta(id).subCategory).toBe('role')
  })

  it('type/tags 均未映射时保持现状', async () => {
    const id = await touchModel('LoRA\\e.safetensors')
    setModelMeta(id, { civitaiUrl: 'https://civitai.com/models/9' })
    parseCivitaiModelId.mockReturnValue('9')
    fetchCivitaiModelType.mockResolvedValue({
      found: true,
      type: 'Checkpoint',
      tags: [],
    })

    const res = await getRegisteredHandler('models:civitaiCategory')(
      makeEvent(),
      { id },
    )

    expect(res).toEqual({ found: true, unmapped: true, type: 'Checkpoint' })
    expect(getModelMeta(id).subCategory).toBe('')
  })

  it('查询错误与未找到透传', async () => {
    const id = await touchModel('LoRA\\f.safetensors')
    setModelMeta(id, { civitaiUrl: 'https://civitai.com/models/4' })
    parseCivitaiModelId.mockReturnValue('4')
    fetchCivitaiModelType.mockResolvedValue({ found: false })
    expect(
      await getRegisteredHandler('models:civitaiCategory')(makeEvent(), { id }),
    ).toEqual({
      found: false,
    })
    fetchCivitaiModelType.mockResolvedValue({ error: 'y' })
    expect(
      await getRegisteredHandler('models:civitaiCategory')(makeEvent(), { id }),
    ).toEqual({
      error: 'y',
    })
  })
})

describe('models:civitaiImportImages', () => {
  it('空列表与超量（>20）拒绝', async () => {
    const id = await touchModel()
    const handler = getRegisteredHandler('models:civitaiImportImages')
    expect(await handler(makeEvent(), { id, images: [] })).toEqual({
      error: '未选择要导入的示例图',
    })
    expect(await handler(makeEvent(), { id })).toEqual({
      error: '未选择要导入的示例图',
    })
    const tooMany = Array.from({ length: 21 }, () => ({
      url: 'https://civitai.com/a.png',
    }))
    // O1 门禁：schema 先于 handler 拒绝超量 payload（handler 内 MAX_IMPORT_IMAGES
    // 为同一上限的纵深防御，正常链路不可达）
    expect(await handler(makeEvent(), { id, images: tooMany })).toEqual({
      error: 'images 数量超限（≤20）',
    })
    expect(downloadCivitaiImage).not.toHaveBeenCalled()
  })

  it('逐张串行：单张失败不中断整批，成功图追加封面并刷新缩略图', async () => {
    const id = await touchModel()
    downloadCivitaiImage
      .mockResolvedValueOnce({ buf: Buffer.from('img1'), ext: 'png' })
      .mockResolvedValueOnce({ error: '网络错误' })
      .mockResolvedValueOnce({ buf: Buffer.from('img3'), ext: 'png' })
    saveCoverBuffer.mockResolvedValue({ cover: 'covers/x.png' })
    appendCoverMeta.mockImplementation((_id, cover) => ({
      meta: { cover, covers: [cover] },
    }))
    buildCoverResponse.mockReturnValue({
      cover: 'covers/x.png',
      coverUrl: 'mvimg:///x.png',
      covers: ['covers/x.png'],
      meta: { cover: 'covers/x.png' },
    })

    const images = [
      { url: 'https://civitai.com/1.png' },
      { url: 'https://civitai.com/2.png' },
      { url: 'https://civitai.com/3.png' },
    ]
    const res = await getRegisteredHandler('models:civitaiImportImages')(
      makeEvent(),
      { id, images },
    )

    expect(downloadCivitaiImage).toHaveBeenCalledTimes(3)
    expect(res.added).toBe(2)
    expect(res.failed).toEqual([
      { url: 'https://civitai.com/2.png', error: '网络错误' },
    ])
    expect(saveCoverBuffer).toHaveBeenCalledTimes(2)
    expect(appendCoverMeta).toHaveBeenCalledTimes(2)
    expect(refreshCoverThumbnail).toHaveBeenCalledTimes(1)
    // 响应为封面四键结构（与 covers 域同一约定）
    expect(Object.keys(res)).toEqual(
      expect.arrayContaining([
        'added',
        'failed',
        'cover',
        'coverUrl',
        'covers',
        'meta',
      ]),
    )
  })

  it('全部失败时报首条错误', async () => {
    const id = await touchModel()
    downloadCivitaiImage.mockResolvedValue({ error: '域名不在白名单' })
    const res = await getRegisteredHandler('models:civitaiImportImages')(
      makeEvent(),
      {
        id,
        images: [{ url: 'https://evil.example.com/a.png' }],
      },
    )
    expect(res).toEqual({
      error: '域名不在白名单',
      failed: [
        { url: 'https://evil.example.com/a.png', error: '域名不在白名单' },
      ],
    })
    expect(refreshCoverThumbnail).not.toHaveBeenCalled()
  })

  it('单张下载中止（AbortError）：响应归一为 canceled，已导入部分保留（O8 收尾）', async () => {
    const id = await touchModel()
    downloadCivitaiImage
      .mockResolvedValueOnce({ buf: Buffer.from('img1'), ext: 'png' })
      .mockRejectedValueOnce(
        Object.assign(new Error('已终止'), { name: 'AbortError' }),
      )
    saveCoverBuffer.mockResolvedValue({ cover: 'covers/x.png' })
    appendCoverMeta.mockImplementation((_id, cover) => ({
      meta: { cover, covers: [cover] },
    }))

    const res = await getRegisteredHandler('models:civitaiImportImages')(
      makeEvent(),
      {
        id,
        images: [
          { url: 'https://civitai.com/1.png' },
          { url: 'https://civitai.com/2.png' },
        ],
      },
    )

    expect(downloadCivitaiImage).toHaveBeenCalledTimes(2)
    expect(res.canceled).toBe(true)
    expect(res.added).toBe(1)
    expect(res.failed).toEqual([])
    // 取消收尾不做收尾刷新（无完整封面响应）
    expect(refreshCoverThumbnail).not.toHaveBeenCalled()
  })

  it('取消令牌经 wrapHandler 剥离并透传信号到下载层（O8 收尾）', async () => {
    const id = await touchModel()
    downloadCivitaiImage.mockResolvedValue({
      buf: Buffer.from('x'),
      ext: 'png',
    })
    saveCoverBuffer.mockResolvedValue({ cover: 'covers/x.png' })
    appendCoverMeta.mockImplementation((_id, cover) => ({
      meta: { cover, covers: [cover] },
    }))
    buildCoverResponse.mockReturnValue({
      cover: 'covers/x.png',
      coverUrl: 'mvimg:///x.png',
      covers: ['covers/x.png'],
      meta: { cover: 'covers/x.png' },
    })

    const res = await getRegisteredHandler('models:civitaiImportImages')(
      makeEvent(),
      {
        id,
        images: [{ url: 'https://civitai.com/1.png' }],
        // opId 经 OPT-18 协议剥离出 payload，转为 AbortSignal 传给下载层
        opId: 'op-img-cancel',
      },
    )

    expect(res.canceled).toBeUndefined()
    expect(downloadCivitaiImage).toHaveBeenCalledWith(
      'https://civitai.com/1.png',
      expect.any(AbortSignal),
    )
  })
})

describe('models:warmupHash', () => {
  it('优先级入队即返回，不等待计算', async () => {
    const id = await touchModel()
    const res = await getRegisteredHandler('models:warmupHash')(makeEvent(), {
      id,
    })
    expect(res).toEqual({ ok: true })
    expect(requestHashWarmup).toHaveBeenCalledWith([id], { priority: true })
  })

  it('越界 id 拒绝且不入队', async () => {
    const res = await getRegisteredHandler('models:warmupHash')(makeEvent(), {
      id: 'D:\\outside\\x',
    })
    expect(res).toEqual({ error: '模型不在当前根目录内' })
    expect(requestHashWarmup).not.toHaveBeenCalled()
  })
})

describe('Civitai 隐私开关（civitaiEnabled）', () => {
  it('关闭后四个网络入口均拒绝，本地哈希预热仍可用', async () => {
    const id = await touchModel('LoRA\\off.safetensors')
    setModelMeta(id, { civitaiUrl: 'https://civitai.com/models/123' })
    computeAndCacheHash.mockResolvedValue('h')
    fetchCivitaiVersionByHash.mockResolvedValue({ found: false })
    fetchCivitaiModelType.mockResolvedValue({ found: false })
    downloadCivitaiImage.mockResolvedValue({ error: '不应执行' })

    await updateSettings({ civitaiEnabled: false })
    try {
      const disabled = { error: 'Civitai 功能已关闭' }
      const event = makeEvent()
      expect(
        await getRegisteredHandler('models:civitaiIdentify')(event, { id }),
      ).toEqual(disabled)
      expect(
        await getRegisteredHandler('models:civitaiComplete')(event, { id }),
      ).toEqual(disabled)
      expect(
        await getRegisteredHandler('models:civitaiCategory')(event, { id }),
      ).toEqual(disabled)
      expect(
        await getRegisteredHandler('models:civitaiImportImages')(event, {
          id,
          images: [{ url: 'https://image.civitai.com/a.jpeg' }],
        }),
      ).toEqual(disabled)

      // 关闭开关不得触发哈希/API/图片下载（隐私边界）
      expect(computeAndCacheHash).not.toHaveBeenCalled()
      expect(fetchCivitaiVersionByHash).not.toHaveBeenCalled()
      expect(fetchCivitaiModelType).not.toHaveBeenCalled()
      expect(downloadCivitaiImage).not.toHaveBeenCalled()

      // 纯本地哈希预热不属于 Civitai 网络功能，仍应可用
      expect(
        await getRegisteredHandler('models:warmupHash')(event, { id }),
      ).toEqual({ ok: true })
      expect(requestHashWarmup).toHaveBeenCalledWith([id], { priority: true })
    } finally {
      await updateSettings({ civitaiEnabled: true })
    }
  })
})

describe('预热完成事件合批（O2）', () => {
  /** 注册转发器并取回其内部 listener */
  function setupForwarding(wins) {
    vi.mocked(BrowserWindow.getAllWindows).mockReturnValue(wins)
    setupWarmupProgressForwarding()
    return vi.mocked(setWarmupProgressListener).mock.calls.at(-1)[0]
  }

  it('时间窗内的多个完成事件合并为一次 completions 推送', () => {
    vi.useFakeTimers()
    try {
      const win = makeWindow()
      const listener = setupForwarding([win])

      listener({ active: false, id: 'a', hash: 'h1', done: 1, remaining: 1 })
      listener({ active: false, id: 'b', hash: 'h2', done: 2, remaining: 0 })
      expect(win.webContents.send).not.toHaveBeenCalled()

      vi.advanceTimersByTime(160)
      expect(win.webContents.send).toHaveBeenCalledTimes(1)
      const [channel, payload] = win.webContents.send.mock.calls[0]
      expect(channel).toBe('models:warmupProgress')
      expect(payload).toMatchObject({ active: false, done: 2, remaining: 0 })
      expect(payload.completions).toEqual([
        { id: 'a', hash: 'h1' },
        { id: 'b', hash: 'h2' },
      ])
    } finally {
      vi.useRealTimers()
    }
  })

  it('后续进行中进度到达前先刷新完成批次，状态顺序不倒置', () => {
    const win = makeWindow()
    const listener = setupForwarding([win])

    listener({ active: false, id: 'a', hash: 'h1', done: 1, remaining: 1 })
    listener({ active: true, id: 'b', percent: 10, done: 1, remaining: 1 })

    // 第一次发送 = 完成批次，第二次 = 新的进行中进度
    expect(win.webContents.send).toHaveBeenCalledTimes(2)
    expect(win.webContents.send.mock.calls[0][1].completions).toEqual([
      { id: 'a', hash: 'h1' },
    ])
    expect(win.webContents.send.mock.calls[1][1]).toMatchObject({
      active: true,
      id: 'b',
    })
  })
})
