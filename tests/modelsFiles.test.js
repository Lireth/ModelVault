import { describe, it, expect, vi, beforeEach, afterAll } from 'vitest'
import fs from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import { fakeUserData } from './setup'

/**
 * models:organizeByTags 一键移动文件测试：
 * - planOrganizeMoves 纯函数：目标路径计算、非法标签/已在目标位置跳过
 * - handler 集成：7 个标签文件夹创建、文件移动、元数据键迁移、sidecar
 *   同移、同名冲突反馈；空 moves 拒绝
 */
vi.mock('electron', () => ({
  app: { getPath: vi.fn(() => fakeUserData), isPackaged: true },
  BrowserWindow: { fromWebContents: vi.fn() },
  ipcMain: { handle: vi.fn() },
  Menu: { buildFromTemplate: vi.fn() },
  shell: { showItemInFolder: vi.fn() },
  dialog: { showOpenDialog: vi.fn(), showMessageBox: vi.fn() },
  clipboard: { readImage: vi.fn() },
  net: { fetch: vi.fn() },
  nativeImage: { createFromPath: vi.fn() },
  protocol: { registerSchemesAsPrivileged: vi.fn(), handle: vi.fn() },
}))

import {
  isImportableModelFile,
  planImportTarget,
  planOrganizeMoves,
  registerFilesHandlers,
  splitModelFileName,
} from '../src/main/ipc/models/files'
import { registerMiscHandlers } from '../src/main/ipc/models/misc'
import logger from '../src/main/logger'
import {
  getRegisteredHandler,
  makeEvent,
  makeWindow,
} from './helpers/modelsIpc'
import { BrowserWindow } from 'electron'
import {
  getModelMeta,
  loadData,
  setDataRoot,
  setModelMeta,
} from '../src/main/services/store'
import { sidecarFilesFor } from '../src/main/services/scanner'
import {
  releaseMaintenance,
  tryAcquireMaintenance,
} from '../src/main/services/maintenance-lock'
import { dialog } from 'electron'

/** 本文件创建的全部临时目录（afterAll 只清理这些，不动系统临时目录） */
const roots = []

describe('planOrganizeMoves', () => {
  const root = path.join(os.tmpdir(), 'plan-root')

  it('按标签 label 生成「根目录/LoRA/标签文件夹/原文件名」目标路径', () => {
    const { planned, skipped } = planOrganizeMoves(
      [{ id: path.join(root, 'lora', 'a.safetensors'), subCategory: 'role' }],
      root,
    )
    expect(planned).toEqual([
      {
        id: path.join(root, 'lora', 'a.safetensors'),
        newPath: path.join(root, 'LoRA', '角色', 'a.safetensors'),
      },
    ])
    expect(skipped).toEqual([])
  })

  it('未标注模型（subCategory 为空）目标为 LoRA 根目录', () => {
    const { planned, skipped } = planOrganizeMoves(
      [{ id: path.join(root, 'misc', 'c.safetensors'), subCategory: '' }],
      root,
    )
    expect(planned).toEqual([
      {
        id: path.join(root, 'misc', 'c.safetensors'),
        newPath: path.join(root, 'LoRA', 'c.safetensors'),
      },
    ])
    expect(skipped).toEqual([])
  })

  it('非法标签与已在目标位置的模型分别跳过', () => {
    const inPlace = path.join(root, 'LoRA', '角色', 'b.safetensors')
    const { planned, skipped } = planOrganizeMoves(
      [
        { id: path.join(root, 'x.safetensors'), subCategory: 'embedding' },
        { id: inPlace, subCategory: 'role' },
        { id: path.join(root, 'y.safetensors'), subCategory: 'base' },
      ],
      root,
    )
    expect(planned).toEqual([])
    expect(skipped.map((s) => s.reason)).toEqual([
      'invalid-tag',
      'same-dir',
      'invalid-tag',
    ])
  })

  it('moves 为空时返回空计划', () => {
    expect(planOrganizeMoves([], root)).toEqual({ planned: [], skipped: [] })
    expect(planOrganizeMoves(null, root)).toEqual({ planned: [], skipped: [] })
  })
})

describe('models:organizeByTags handler', () => {
  let root
  let handler

  beforeEach(async () => {
    root = await fs.mkdtemp(path.join(os.tmpdir(), 'modelvault-organize-'))
    roots.push(root)
    setDataRoot(root)
    await loadData()
    registerFilesHandlers()
    // models:cancelOp 属 misc 域：正向取消用例经通道端到端发出中止
    registerMiscHandlers()
    handler = getRegisteredHandler('models:organizeByTags')
  })

  afterAll(async () => {
    for (const dir of roots) {
      await fs.rm(dir, { recursive: true, force: true }).catch(() => {})
    }
  })

  /** 在 root 下创建一个模型文件与元数据，返回其绝对路径 */
  async function makeModel(rel, subCategory) {
    const abs = path.join(root, rel)
    await fs.mkdir(path.dirname(abs), { recursive: true })
    await fs.writeFile(abs, 'model-data')
    if (subCategory) await setModelMeta(abs, { subCategory, note: '标注' })
    return abs
  }

  it('创建 LoRA 及 7 个标签子文件夹并把已标注模型移入对应子文件夹，元数据键随迁', async () => {
    const id = await makeModel(path.join('lora', 'a.safetensors'), 'role')

    const res = await handler(makeEvent(), {
      moves: [{ id, subCategory: 'role' }],
    })
    expect(res.error).toBeUndefined()
    expect(res.moved).toBe(1)
    expect(res.failed).toEqual([])
    expect(res.skipped).toEqual([])

    // LoRA 目录及其下 7 个标签子文件夹全部创建
    for (const folder of [
      '角色',
      '风格',
      '概念',
      '服饰',
      '背景',
      '姿势',
      '工具',
    ]) {
      const stat = await fs.stat(path.join(root, 'LoRA', folder))
      expect(stat.isDirectory()).toBe(true)
    }
    // 文件已移动，原位置不存在
    const newPath = path.join(root, 'LoRA', '角色', 'a.safetensors')
    await expect(fs.readFile(newPath, 'utf-8')).resolves.toBe('model-data')
    await expect(fs.access(id)).rejects.toThrow()
    // 元数据键迁移：标注与封面等用户数据完整保留
    expect(getModelMeta(newPath)).toMatchObject({
      subCategory: 'role',
      note: '标注',
    })
    expect(getModelMeta(id)).toBeNull()
  })

  it('未标注模型移入 LoRA 根目录', async () => {
    const id = await makeModel(path.join('misc', 'e.safetensors'), '')
    const res = await handler(makeEvent(), { moves: [{ id, subCategory: '' }] })
    expect(res.error).toBeUndefined()
    expect(res.moved).toBe(1)
    const newPath = path.join(root, 'LoRA', 'e.safetensors')
    await expect(fs.access(newPath)).resolves.toBeUndefined()
    await expect(fs.access(id)).rejects.toThrow()
  })

  it('同名 sidecar 一并移动', async () => {
    const id = await makeModel('b.safetensors', 'style')
    await fs.writeFile(path.join(root, 'b.txt'), '说明文本')
    await fs.writeFile(path.join(root, 'b.preview.png'), 'png')

    const res = await handler(makeEvent(), {
      moves: [{ id, subCategory: 'style' }],
    })
    expect(res.moved).toBe(1)
    const newPath = path.join(root, 'LoRA', '风格', 'b.safetensors')
    await expect(
      fs.readFile(path.join(root, 'LoRA', '风格', 'b.txt'), 'utf-8'),
    ).resolves.toBe('说明文本')
    await expect(
      fs.readFile(path.join(root, 'LoRA', '风格', 'b.preview.png'), 'utf-8'),
    ).resolves.toBe('png')
    await expect(fs.access(newPath)).resolves.toBeUndefined()
    expect(res.sidecarWarnings).toEqual([])
  })

  it('目标同名 sidecar 跳过不覆盖并回传警告', async () => {
    const id = await makeModel('c.safetensors', 'style')
    await fs.writeFile(path.join(root, 'c.txt'), '新说明')
    await fs.mkdir(path.join(root, 'LoRA', '风格'), { recursive: true })
    await fs.writeFile(path.join(root, 'LoRA', '风格', 'c.txt'), '旧说明')

    const res = await handler(makeEvent(), {
      moves: [{ id, subCategory: 'style' }],
    })
    expect(res.error).toBeUndefined()
    expect(res.moved).toBe(1)
    expect(res.sidecarWarnings).toEqual(['c.txt 的目标已存在，已跳过'])
    // 目标同名 sidecar 内容不被覆盖，源 sidecar 保留
    await expect(
      fs.readFile(path.join(root, 'LoRA', '风格', 'c.txt'), 'utf-8'),
    ).resolves.toBe('旧说明')
    await expect(fs.readFile(path.join(root, 'c.txt'), 'utf-8')).resolves.toBe(
      '新说明',
    )
  })

  it('sidecar 移动失败回传警告而非静默吞掉', async () => {
    const id = await makeModel('d.safetensors', 'concept')
    await fs.writeFile(path.join(root, 'd.txt'), '说明文本')
    const origRename = fs.rename.bind(fs)
    const renameSpy = vi
      .spyOn(fs, 'rename')
      .mockImplementation((src, dest, opts) => {
        if (String(src).endsWith('.txt')) {
          return Promise.reject(
            Object.assign(new Error('EPERM: operation not permitted'), {
              code: 'EPERM',
            }),
          )
        }
        return origRename(src, dest, opts)
      })
    try {
      const res = await handler(makeEvent(), {
        moves: [{ id, subCategory: 'concept' }],
      })
      expect(res.error).toBeUndefined()
      expect(res.moved).toBe(1)
      expect(res.sidecarWarnings).toHaveLength(1)
      expect(res.sidecarWarnings[0]).toContain('d.txt')
      // 失败可见：源 sidecar 未被移动
      await expect(
        fs.readFile(path.join(root, 'd.txt'), 'utf-8'),
      ).resolves.toBe('说明文本')
    } finally {
      renameSpy.mockRestore()
    }
  })

  it('目标位置同名冲突计入 failed，其余模型不受影响', async () => {
    const a = await makeModel('a.safetensors', 'concept')
    const b = await makeModel(path.join('sub', 'c.safetensors'), 'concept')
    // 预占目标位置（与 a 同名）
    await fs.mkdir(path.join(root, 'LoRA', '概念'), { recursive: true })
    await fs.writeFile(
      path.join(root, 'LoRA', '概念', 'a.safetensors'),
      'occupied',
    )

    const res = await handler(makeEvent(), {
      moves: [
        { id: a, subCategory: 'concept' },
        { id: b, subCategory: 'concept' },
      ],
    })
    expect(res.error).toBeUndefined()
    expect(res.moved).toBe(1)
    expect(res.failed).toEqual([{ id: a, error: '目标位置已存在同名文件' }])
    await expect(fs.access(a)).resolves.toBeUndefined()
    await expect(
      fs.access(path.join(root, 'LoRA', '概念', 'c.safetensors')),
    ).resolves.toBeUndefined()
  })

  it('已在目标位置的模型跳过', async () => {
    const id = await makeModel(
      path.join('LoRA', '背景', 'd.safetensors'),
      'background',
    )
    const res = await handler(makeEvent(), {
      moves: [{ id, subCategory: 'background' }],
    })
    expect(res.moved).toBe(0)
    expect(res.skipped).toEqual([{ id, reason: 'same-dir' }])
    await expect(fs.access(id)).resolves.toBeUndefined()
  })

  it('空 moves 拒绝执行', async () => {
    expect(await handler(makeEvent(), {})).toEqual({
      error: '没有需要移动的模型',
    })
    expect(await handler(makeEvent(), { moves: [] })).toEqual({
      error: '没有需要移动的模型',
    })
  })

  it('payload 附带 opId 时正常完成（取消令牌经 wrapHandler 剥离，OPT-18）', async () => {
    // opId 不在通道 schema 内：剥离失败则结构门禁直接拒绝——本用例锁定
    // 「剥离先于校验」的约定，渲染层取消协议对 schema 透明
    const id = await makeModel(path.join('lora', 'a.safetensors'), 'role')
    const res = await handler(makeEvent(), {
      moves: [{ id, subCategory: 'role' }],
      opId: 'op-aaaa-bbbb',
    })
    expect(res.error).toBeUndefined()
    expect(res.moved).toBe(1)
    expect(res.canceled).toBeUndefined()
    // 元数据键随迁（opId 未污染载荷语义）
    expect(
      getModelMeta(path.join(root, 'LoRA', '角色', 'a.safetensors')),
    ).toMatchObject({ subCategory: 'role', note: '标注' })
  })

  it('发起后经 cancelOp 中止：条目间隙收尾并返回 canceled（OPT-18）', async () => {
    // 50 个待移动项：wrapper 同步前缀完成 opId 登记后，首个 realpath await
    // 期间即可发出中止——校验/移动循环在间隙检查处提前收尾
    const moves = []
    for (let i = 0; i < 50; i++) {
      moves.push({
        id: await makeModel(path.join('lora', `m${i}.safetensors`), 'role'),
        subCategory: 'role',
      })
    }
    const p = handler(makeEvent(), {
      moves,
      opId: 'op-cancel-me',
    })
    // 经 models:cancelOp 通道取消（端到端）：载荷令牌字段为 targetOpId，
    // 与 wrapHandler 剥离约定区分；命中在途注册返回 ok:true 并发出中止
    const cancelRes = await getRegisteredHandler('models:cancelOp')(
      makeEvent(),
      { targetOpId: 'op-cancel-me' },
    )
    expect(cancelRes).toEqual({ ok: true })
    const res = await p
    expect(res.canceled).toBe(true)
    // 已完成部分保留：中止落在规划/移动前段，移动数必然小于总数
    expect(res.moved).toBeLessThan(50)
    // handler settle 即移除注册（wrapHandler finally）：同一令牌不再命中
    const lateCancel = await getRegisteredHandler('models:cancelOp')(
      makeEvent(),
      { targetOpId: 'op-cancel-me' },
    )
    expect(lateCancel).toEqual({ ok: false })
  })
})

describe('F2 模型导入（复制/移动入台）', () => {
  let root
  let srcDir
  let handler

  beforeEach(async () => {
    root = await fs.mkdtemp(path.join(os.tmpdir(), 'modelvault-import-root-'))
    srcDir = await fs.mkdtemp(path.join(os.tmpdir(), 'modelvault-import-src-'))
    roots.push(root, srcDir)
    setDataRoot(root)
    await loadData()
    registerFilesHandlers()
    handler = getRegisteredHandler('models:importModels')
    vi.mocked(dialog.showOpenDialog).mockReset()
    vi.mocked(dialog.showMessageBox).mockReset()
    vi.mocked(BrowserWindow.fromWebContents).mockReset()
  })

  async function makeSource(name = 'a.safetensors', content = 'model-data') {
    const file = path.join(srcDir, name)
    await fs.writeFile(file, content)
    return file
  }

  function mockDialogs(files, targetDir) {
    vi.mocked(dialog.showOpenDialog)
      .mockResolvedValueOnce({ canceled: false, filePaths: files })
      .mockResolvedValueOnce({ canceled: false, filePaths: [targetDir] })
  }

  it('复制导入：模型与 .txt/.civitai.info/预览图 sidecar 一并复制，源文件保留', async () => {
    const source = await makeSource()
    await fs.writeFile(path.join(srcDir, 'a.txt'), 'note')
    await fs.writeFile(
      path.join(srcDir, 'a.civitai.info'),
      '{"trainedWords":["x"]}',
    )
    await fs.writeFile(path.join(srcDir, 'a.preview.png'), 'png')
    const target = path.join(root, 'lora')
    await fs.mkdir(target, { recursive: true })
    mockDialogs([source], target)

    const res = await handler(makeEvent(), { mode: 'copy' })

    expect(res.error).toBeUndefined()
    expect(res.imported).toBe(1)
    expect(res.targetRelDir).toBe('lora')
    await expect(
      fs.readFile(path.join(target, 'a.safetensors'), 'utf-8'),
    ).resolves.toBe('model-data')
    await expect(
      fs.readFile(path.join(target, 'a.txt'), 'utf-8'),
    ).resolves.toBe('note')
    await expect(
      fs.readFile(path.join(target, 'a.civitai.info'), 'utf-8'),
    ).resolves.toContain('trainedWords')
    await expect(
      fs.readFile(path.join(target, 'a.preview.png'), 'utf-8'),
    ).resolves.toBe('png')
    await expect(fs.access(source)).resolves.toBeUndefined()
  })

  it('导入进度事件：推送 done/total/字节与最终快照（OPT-02）', async () => {
    const win = makeWindow()
    vi.mocked(BrowserWindow.fromWebContents).mockReturnValue(win)
    const source = await makeSource('progress.safetensors', 'model-data')
    const target = path.join(root, 'lora')
    await fs.mkdir(target, { recursive: true })
    mockDialogs([source], target)

    const res = await handler(makeEvent(win), { mode: 'copy' })

    expect(res.imported).toBe(1)
    const events = win.webContents.send.mock.calls
      .filter((call) => call[0] === 'models:importProgress')
      .map((call) => call[1])
    expect(events.length).toBeGreaterThan(0)
    expect(events.at(-1)).toMatchObject({
      done: 1,
      total: 1,
      fileName: '',
      canceled: false,
    })
    expect(events.at(-1).bytes).toBeGreaterThan(0)
    expect(events.at(-1).totalBytes).toBeGreaterThan(0)
  })

  it('磁盘预检：目标卷空间不足时拒绝且不写目标文件（OPT-02）', async () => {
    const source = await makeSource('disk-full.safetensors', 'x'.repeat(64))
    const target = path.join(root, 'lora')
    await fs.mkdir(target, { recursive: true })
    mockDialogs([source], target)
    const statfsSpy = vi
      .spyOn(fs, 'statfs')
      .mockResolvedValue({ bsize: 1, bavail: 1 })

    try {
      const res = await handler(makeEvent(), { mode: 'copy' })
      expect(res.error).toContain('目标磁盘空间不足')
      expect(res.neededBytes).toBe(64)
      expect(res.freeBytes).toBe(1)
      await expect(
        fs.access(path.join(target, 'disk-full.safetensors')),
      ).rejects.toThrow()
    } finally {
      statfsSpy.mockRestore()
    }
  })

  it('取消导入：opId 经 cancelOp 中止，返回 canceled 且不写目标文件（OPT-02）', async () => {
    registerMiscHandlers()
    const win = makeWindow()
    vi.mocked(BrowserWindow.fromWebContents).mockReturnValue(win)
    const source = await makeSource(
      'cancel-import.safetensors',
      Buffer.alloc(1024 * 1024),
    )
    const target = path.join(root, 'lora')
    await fs.mkdir(target, { recursive: true })
    mockDialogs([source], target)

    const pending = handler(makeEvent(win), {
      mode: 'copy',
      opId: 'import-cancel-token',
    })
    const cancelRes = await getRegisteredHandler('models:cancelOp')(
      makeEvent(),
      { targetOpId: 'import-cancel-token' },
    )
    expect(cancelRes).toEqual({ ok: true })

    const res = await pending
    expect(res.canceled).toBe(true)
    await expect(
      fs.access(path.join(target, 'cancel-import.safetensors')),
    ).rejects.toThrow()
  })

  it('移动导入：源模型与 sidecar 移走，源位置不存在', async () => {
    const source = await makeSource('b.safetensors')
    await fs.writeFile(path.join(srcDir, 'b.txt'), 'note')
    const target = path.join(root, 'checkpoints')
    await fs.mkdir(target, { recursive: true })
    mockDialogs([source], target)

    const res = await handler(makeEvent(), { mode: 'move' })

    expect(res.imported).toBe(1)
    await expect(fs.access(source)).rejects.toThrow()
    await expect(fs.access(path.join(srcDir, 'b.txt'))).rejects.toThrow()
    await expect(
      fs.access(path.join(target, 'b.safetensors')),
    ).resolves.toBeUndefined()
    await expect(fs.access(path.join(target, 'b.txt'))).resolves.toBeUndefined()
  })

  it('跨卷移动：源删除失败记日志并进 warnings，不静默吞掉（#60）', async () => {
    const source = await makeSource('mv-left.safetensors')
    const target = path.join(root, 'checkpoints')
    await fs.mkdir(target, { recursive: true })
    mockDialogs([source], target)
    // link 报 EXDEV 模拟跨卷：move 退化为复制后删除源
    const linkSpy = vi.spyOn(fs, 'link').mockRejectedValue(
      Object.assign(new Error('EXDEV: cross-device link not permitted'), {
        code: 'EXDEV',
      }),
    )
    const origUnlink = fs.unlink.bind(fs)
    const unlinkSpy = vi.spyOn(fs, 'unlink').mockImplementation((p) => {
      if (String(p) === source) {
        return Promise.reject(
          Object.assign(new Error('EPERM: operation not permitted'), {
            code: 'EPERM',
          }),
        )
      }
      return origUnlink(p)
    })
    const warnSpy = vi.spyOn(logger, 'warn')
    try {
      const res = await handler(makeEvent(), { mode: 'move' })

      expect(res.imported).toBe(1)
      expect(res.warnings).toHaveLength(1)
      expect(res.warnings[0]).toContain('mv-left.safetensors')
      expect(res.warnings[0]).toContain('删除源文件失败')
      expect(warnSpy).toHaveBeenCalledTimes(1)
      expect(String(warnSpy.mock.calls[0][0])).toContain('删除源文件失败')
      // 失败可见：源文件仍在（源与目标各留一份），目标内容完整
      await expect(fs.readFile(source, 'utf-8')).resolves.toBe('model-data')
      await expect(
        fs.readFile(path.join(target, 'mv-left.safetensors'), 'utf-8'),
      ).resolves.toBe('model-data')
    } finally {
      linkSpy.mockRestore()
      unlinkSpy.mockRestore()
      warnSpy.mockRestore()
    }
  })

  it('移动导入：目标在规划后被外部创建时不覆盖且该文件导入失败（#60）', async () => {
    const source = await makeSource('race.safetensors', 'moved-data')
    const target = path.join(root, 'checkpoints')
    await fs.mkdir(target, { recursive: true })
    mockDialogs([source], target)
    const dst = path.join(target, 'race.safetensors')
    const origLink = fs.link.bind(fs)
    const linkSpy = vi
      .spyOn(fs, 'link')
      .mockImplementation(async (src, dest) => {
        // 模拟 planImportTarget 与搬运之间的事件循环间隙内被外部创建
        await fs.writeFile(dst, 'external')
        return origLink(src, dest)
      })
    try {
      const res = await handler(makeEvent(), { mode: 'move' })

      expect(res.imported).toBe(0)
      expect(res.failed[0].error).toContain('EEXIST')
      // 外部创建的目标内容不被覆盖，源文件保持原位
      await expect(fs.readFile(dst, 'utf-8')).resolves.toBe('external')
      await expect(fs.readFile(source, 'utf-8')).resolves.toBe('moved-data')
    } finally {
      linkSpy.mockRestore()
    }
  })

  it('同名冲突自动追加编号，不覆盖库内已有文件', async () => {
    const source = await makeSource()
    const target = path.join(root, 'lora')
    await fs.mkdir(target, { recursive: true })
    await fs.writeFile(path.join(target, 'a.safetensors'), 'existing')
    mockDialogs([source], target)

    const res = await handler(makeEvent(), { mode: 'copy' })

    expect(res.imported).toBe(1)
    expect(res.renamed).toBe(1)
    await expect(
      fs.readFile(path.join(target, 'a.safetensors'), 'utf-8'),
    ).resolves.toBe('existing')
    await expect(
      fs.readFile(path.join(target, 'a (1).safetensors'), 'utf-8'),
    ).resolves.toBe('model-data')
  })

  it('源文件已在库内 / 扩展名不支持 / 目标目录越界时拒绝', async () => {
    const inside = path.join(root, 'inside.safetensors')
    await fs.writeFile(inside, 'x')
    const target = path.join(root, 'lora')
    await fs.mkdir(target, { recursive: true })
    mockDialogs([inside], target)
    const insideRes = await handler(makeEvent(), { mode: 'copy' })
    expect(insideRes.failed[0].error).toContain('已在当前模型库内')

    const bad = path.join(srcDir, 'bad.txt')
    await fs.writeFile(bad, 'x')
    mockDialogs([bad], target)
    const badRes = await handler(makeEvent(), { mode: 'copy' })
    expect(badRes.failed[0].error).toContain('不支持')

    const outsideTarget = await fs.mkdtemp(
      path.join(os.tmpdir(), 'modelvault-import-out-'),
    )
    roots.push(outsideTarget)
    const good = await makeSource('c.safetensors')
    mockDialogs([good], outsideTarget)
    const outRes = await handler(makeEvent(), { mode: 'copy' })
    expect(outRes.error).toBe('目标文件夹不在当前模型库内')

    const storeTarget = path.join(root, '.modelvault')
    await fs.mkdir(storeTarget, { recursive: true })
    mockDialogs([good], storeTarget)
    const storeRes = await handler(makeEvent(), { mode: 'copy' })
    expect(storeRes.error).toBe('不能导入到关联存储目录')
  })

  it('纯函数：.disabled 拆分、扩展名白名单与重名规划', async () => {
    expect(splitModelFileName('a.safetensors.disabled')).toEqual({
      base: 'a',
      ext: '.safetensors',
      disabled: true,
    })
    expect(isImportableModelFile('a.safetensors')).toBe(true)
    expect(isImportableModelFile('a.safetensors.disabled')).toBe(true)
    expect(isImportableModelFile('a.txt')).toBe(false)

    const dir = path.join(root, 'plan')
    await fs.mkdir(dir, { recursive: true })
    await fs.writeFile(path.join(dir, 'm.safetensors'), 'x')
    const plan = await planImportTarget(dir, 'm.safetensors')
    expect(plan.fileName).toBe('m (1).safetensors')
  })

  it('禁用模型导入的 sidecar 命名与 scanner 侧查找集合一致（.disabled 基名回归）', async () => {
    const dir = path.join(root, 'sidecar-agree')
    await fs.mkdir(dir, { recursive: true })
    const plan = await planImportTarget(dir, 'hero.safetensors.disabled')
    expect(plan.base).toBe('hero')
    // 导入链路搬运的 sidecar 目标名（`${plan.base}${suffix}` = hero.txt）必须
    // 落在扫描/展示/清理侧 sidecarFilesFor 的候选集合内——修复前 scanner 侧
    // 基名为 hero.safetensors，导入的 hero.txt 既不展示也清不掉
    const scannerSidecars = sidecarFilesFor(path.join(dir, plan.fileName))
    for (const suffix of ['.txt', '.civitai.info', '.png', '.preview.png']) {
      expect(scannerSidecars).toContain(path.join(dir, `${plan.base}${suffix}`))
    }
  })

  it('取消任一对话框返回 canceled 且不写文件', async () => {
    vi.mocked(dialog.showOpenDialog).mockResolvedValueOnce({
      canceled: true,
      filePaths: [],
    })
    expect(await handler(makeEvent(), { mode: 'copy' })).toEqual({
      canceled: true,
    })
    expect(await handler(makeEvent(), { mode: 'bad' })).toEqual({
      error: '无效的导入方式',
    })
  })

  it('F-4 拖拽导入：payload paths 跳过来源选择框，仅弹目标目录', async () => {
    const source = await makeSource('drag.safetensors', 'drag-data')
    const target = path.join(root, 'lora')
    await fs.mkdir(target, { recursive: true })
    vi.mocked(dialog.showOpenDialog).mockResolvedValueOnce({
      canceled: false,
      filePaths: [target],
    })

    const res = await handler(makeEvent(), {
      mode: 'copy',
      paths: [source],
    })

    expect(res.imported).toBe(1)
    // 来源选择框被跳过：唯一的对话框调用是目标目录选择
    expect(dialog.showOpenDialog).toHaveBeenCalledTimes(1)
    expect(vi.mocked(dialog.showOpenDialog).mock.calls[0][1].title).toContain(
      '目标文件夹',
    )
    await expect(
      fs.readFile(path.join(target, 'drag.safetensors'), 'utf-8'),
    ).resolves.toBe('drag-data')
  })

  it('F-4 空路径 / 非绝对路径：不弹任何对话框并返回错误', async () => {
    expect(await handler(makeEvent(), { mode: 'copy', paths: [] })).toEqual({
      error: '未选择模型文件',
    })
    expect(dialog.showOpenDialog).not.toHaveBeenCalled()

    expect(
      await handler(makeEvent(), {
        mode: 'copy',
        paths: ['relative.safetensors'],
      }),
    ).toEqual({ error: '未选择有效的模型文件' })
    expect(dialog.showOpenDialog).not.toHaveBeenCalled()
  })

  it('move 拖拽导入：原生确认框列出来源，确认后删除源文件（#198）', async () => {
    const source = await makeSource('move-drag.safetensors', 'move-data')
    const target = path.join(root, 'lora')
    await fs.mkdir(target, { recursive: true })
    vi.mocked(dialog.showOpenDialog).mockResolvedValueOnce({
      canceled: false,
      filePaths: [target],
    })
    vi.mocked(dialog.showMessageBox).mockResolvedValueOnce({ response: 0 })

    const res = await handler(makeEvent(), {
      mode: 'move',
      paths: [source],
    })

    // 来源确认框必须出现：删除是破坏性原语，渲染层确认不作数
    expect(dialog.showMessageBox).toHaveBeenCalledTimes(1)
    const box = vi.mocked(dialog.showMessageBox).mock.calls[0][1]
    expect(box.buttons).toEqual(['移动', '取消'])
    // 默认焦点落在「取消」：误触 Enter 不会触发删除
    expect(box.defaultId).toBe(1)
    expect(box.detail).toContain('move-drag.safetensors')
    expect(res.imported).toBe(1)
    // move：确认后源文件已删除
    await expect(fs.access(source)).rejects.toThrow()
  })

  it('move 拖拽导入：确认框取消时不删源文件也不写目标（#198）', async () => {
    const source = await makeSource('move-cancel.safetensors', 'keep-me')
    vi.mocked(dialog.showMessageBox).mockResolvedValueOnce({ response: 1 })

    const res = await handler(makeEvent(), {
      mode: 'move',
      paths: [source],
    })

    expect(res).toEqual({ canceled: true })
    // 取消即不进入目标选择（来源确认先于目标对话框）
    expect(dialog.showOpenDialog).not.toHaveBeenCalled()
    await expect(fs.readFile(source, 'utf-8')).resolves.toBe('keep-me')
  })

  it('copy 拖拽导入与对话框选源的 move：均不弹来源确认框', async () => {
    const source = await makeSource('copy-nobox.safetensors')
    const target = path.join(root, 'lora')
    await fs.mkdir(target, { recursive: true })

    // copy 经拖拽：不动源文件，维持零打断体验
    vi.mocked(dialog.showOpenDialog).mockResolvedValueOnce({
      canceled: false,
      filePaths: [target],
    })
    const res = await handler(makeEvent(), { mode: 'copy', paths: [source] })
    expect(res.imported).toBe(1)
    expect(dialog.showMessageBox).not.toHaveBeenCalled()

    // 对话框选源的 move：原生选择框本身就是来源确认，不再二次弹窗
    const source2 = await makeSource('move-dialog.safetensors')
    vi.mocked(dialog.showOpenDialog)
      .mockReset()
      .mockResolvedValueOnce({ canceled: false, filePaths: [source2] })
      .mockResolvedValueOnce({ canceled: false, filePaths: [target] })
    const res2 = await handler(makeEvent(), { mode: 'move' })
    expect(res2.imported).toBe(1)
    expect(dialog.showMessageBox).not.toHaveBeenCalled()
  })
})

describe('破坏性文件操作的 realpath 归属（O6）', () => {
  let root

  beforeEach(async () => {
    root = await fs.mkdtemp(path.join(os.tmpdir(), 'modelvault-realpath-'))
    roots.push(root)
    setDataRoot(root)
    await loadData()
    registerFilesHandlers()
  })

  afterAll(async () => {
    for (const dir of roots) {
      await fs.rm(dir, { recursive: true, force: true }).catch(() => {})
    }
  })

  /** 在库内创建指向库外的 junction，返回 { outsideDir, link, outsideFile } */
  async function makeOutsideLink(ctx, fileName = 'secret.safetensors') {
    const outsideDir = await fs.mkdtemp(
      path.join(os.tmpdir(), 'modelvault-outside-'),
    )
    roots.push(outsideDir)
    const outsideFile = path.join(outsideDir, fileName)
    await fs.writeFile(outsideFile, 'outside-data')
    const link = path.join(root, 'link')
    try {
      await fs.symlink(outsideDir, link, 'junction')
    } catch {
      ctx.skip()
    }
    return { outsideDir, link, outsideFile }
  }

  it('禁用改名：库内 junction 指向库外时拒绝且不改动外部文件', async (ctx) => {
    const { link, outsideFile } = await makeOutsideLink(ctx)
    const id = path.join(link, 'secret.safetensors')

    const res = await getRegisteredHandler('models:toggleDisabled')(
      makeEvent(),
      {
        id,
        disabled: true,
      },
    )

    expect(res.error).toBe('模型不在当前根目录内')
    await expect(fs.readFile(outsideFile, 'utf8')).resolves.toBe('outside-data')
    await expect(fs.access(`${outsideFile}.disabled`)).rejects.toThrow()
  })

  it('库内移动：目标目录为指向库外的 junction 时拒绝', async (ctx) => {
    const source = path.join(root, 'm.safetensors')
    await fs.writeFile(source, 'model-data')
    const { link } = await makeOutsideLink(ctx)
    vi.mocked(dialog.showOpenDialog).mockResolvedValue({
      canceled: false,
      filePaths: [link],
    })

    const res = await getRegisteredHandler('models:moveModelTo')(makeEvent(), {
      id: source,
    })

    expect(res.error).toBe('目标文件夹真实路径不在当前模型库内')
    await expect(fs.readFile(source, 'utf-8')).resolves.toBe('model-data')
  })

  it('库内移动成功返回 targetRelDir（OPT-03 局部扫描子树）；目标为库根时映射空串', async () => {
    const source = path.join(root, 'mv.safetensors')
    await fs.writeFile(source, 'model-data')
    const sub = path.join(root, 'sub')
    await fs.mkdir(sub, { recursive: true })
    vi.mocked(dialog.showOpenDialog).mockResolvedValue({
      canceled: false,
      filePaths: [sub],
    })

    const res = await getRegisteredHandler('models:moveModelTo')(makeEvent(), {
      id: source,
    })

    expect(res.error).toBeUndefined()
    expect(res.path).toBe(path.join(sub, 'mv.safetensors'))
    expect(res.targetRelDir).toBe('sub')

    // 目标为库根本身：newPath === id 走幂等分支，toRelKey(根) 为 null → ''
    const source2 = path.join(root, 'mv2.safetensors')
    await fs.writeFile(source2, 'model-data')
    vi.mocked(dialog.showOpenDialog).mockResolvedValue({
      canceled: false,
      filePaths: [root],
    })
    const res2 = await getRegisteredHandler('models:moveModelTo')(makeEvent(), {
      id: source2,
    })
    expect(res2.path).toBe(source2)
    expect(res2.targetRelDir).toBe('')
  })

  it('库内移动：目标为 .modelvault 关联存储目录及其子目录时拒绝', async () => {
    const source = path.join(root, 'mv.safetensors')
    await fs.writeFile(source, 'model-data')
    const storeDir = path.join(root, '.modelvault')
    await fs.mkdir(storeDir, { recursive: true })
    vi.mocked(dialog.showOpenDialog).mockResolvedValue({
      canceled: false,
      filePaths: [storeDir],
    })

    const res = await getRegisteredHandler('models:moveModelTo')(makeEvent(), {
      id: source,
    })
    expect(res.error).toBe('不能移动到关联存储目录')
    await expect(fs.readFile(source, 'utf-8')).resolves.toBe('model-data')

    // 子目录（如 covers）同样拒绝
    const covers = path.join(storeDir, 'covers')
    await fs.mkdir(covers, { recursive: true })
    vi.mocked(dialog.showOpenDialog).mockResolvedValue({
      canceled: false,
      filePaths: [covers],
    })
    const res2 = await getRegisteredHandler('models:moveModelTo')(makeEvent(), {
      id: source,
    })
    expect(res2.error).toBe('不能移动到关联存储目录')
    await expect(fs.readFile(source, 'utf-8')).resolves.toBe('model-data')
  })

  it('库内移动：目标同名 sidecar 跳过不覆盖并回传警告', async () => {
    const source = path.join(root, 'mv.safetensors')
    await fs.writeFile(source, 'model-data')
    await fs.writeFile(path.join(root, 'mv.txt'), '新说明')
    const sub = path.join(root, 'sub')
    await fs.mkdir(sub, { recursive: true })
    await fs.writeFile(path.join(sub, 'mv.txt'), '旧说明')
    vi.mocked(dialog.showOpenDialog).mockResolvedValue({
      canceled: false,
      filePaths: [sub],
    })

    const res = await getRegisteredHandler('models:moveModelTo')(makeEvent(), {
      id: source,
    })

    expect(res.error).toBeUndefined()
    expect(res.path).toBe(path.join(sub, 'mv.safetensors'))
    expect(res.sidecarWarnings).toEqual(['mv.txt 的目标已存在，已跳过'])
    await expect(fs.readFile(path.join(sub, 'mv.txt'), 'utf-8')).resolves.toBe(
      '旧说明',
    )
    await expect(fs.readFile(path.join(root, 'mv.txt'), 'utf-8')).resolves.toBe(
      '新说明',
    )
  })

  it('库内移动：sidecar 移动失败回传警告而非静默吞掉', async () => {
    const source = path.join(root, 'mv2.safetensors')
    await fs.writeFile(source, 'model-data')
    await fs.writeFile(path.join(root, 'mv2.txt'), '说明文本')
    const sub = path.join(root, 'sub2')
    await fs.mkdir(sub, { recursive: true })
    vi.mocked(dialog.showOpenDialog).mockResolvedValue({
      canceled: false,
      filePaths: [sub],
    })
    const origRename = fs.rename.bind(fs)
    const renameSpy = vi
      .spyOn(fs, 'rename')
      .mockImplementation((src, dest, opts) => {
        if (String(src).endsWith('.txt')) {
          return Promise.reject(
            Object.assign(new Error('EPERM: operation not permitted'), {
              code: 'EPERM',
            }),
          )
        }
        return origRename(src, dest, opts)
      })
    try {
      const res = await getRegisteredHandler('models:moveModelTo')(
        makeEvent(),
        { id: source },
      )
      expect(res.error).toBeUndefined()
      expect(res.sidecarWarnings).toHaveLength(1)
      expect(res.sidecarWarnings[0]).toContain('mv2.txt')
      await expect(
        fs.readFile(path.join(root, 'mv2.txt'), 'utf-8'),
      ).resolves.toBe('说明文本')
      await expect(
        fs.readFile(path.join(sub, 'mv2.safetensors'), 'utf-8'),
      ).resolves.toBe('model-data')
    } finally {
      renameSpy.mockRestore()
    }
  })

  it('一键整理：源模型通过库内 junction 指向库外时跳过', async (ctx) => {
    const { link, outsideFile } = await makeOutsideLink(ctx)
    const id = path.join(link, 'secret.safetensors')

    const res = await getRegisteredHandler('models:organizeByTags')(
      makeEvent(),
      {
        moves: [{ id, subCategory: 'role' }],
      },
    )

    expect(res.moved).toBe(0)
    expect(res.skipped).toContainEqual({ id, reason: 'out-of-root' })
    await expect(fs.readFile(outsideFile, 'utf8')).resolves.toBe('outside-data')
  })

  it('大维护操作持锁期间一键移动被拒（OPT-14 互斥）', async () => {
    const token = tryAcquireMaintenance('restore', root)
    try {
      const res = await getRegisteredHandler('models:organizeByTags')(
        makeEvent(),
        {
          moves: [
            { id: path.join(root, 'a.safetensors'), subCategory: 'role' },
          ],
        },
      )
      expect(res).toEqual({ error: '正在恢复备份，请稍候' })
    } finally {
      releaseMaintenance(token)
    }
  })
})

describe('models:toggleDisabled 禁用/启用改名链路（files-rename）', () => {
  let root

  beforeEach(async () => {
    root = await fs.mkdtemp(path.join(os.tmpdir(), 'modelvault-rename-'))
    roots.push(root)
    setDataRoot(root)
    await loadData()
    registerFilesHandlers()
  })

  afterAll(async () => {
    for (const dir of roots) {
      await fs.rm(dir, { recursive: true, force: true }).catch(() => {})
    }
  })

  it('禁用：文件加 .disabled 后缀且元数据键即时迁移', async () => {
    const abs = path.join(root, 'style-a.safetensors')
    await fs.writeFile(abs, 'x')
    setModelMeta(abs, { alias: '测试标注', favorite: true })

    const handler = getRegisteredHandler('models:toggleDisabled')
    const res = await handler(makeEvent(), { id: abs, disabled: true })
    const disabledPath = `${abs}.disabled`
    expect(res).toEqual({ path: disabledPath })
    await expect(fs.access(disabledPath)).resolves.toBeUndefined()
    await expect(fs.access(abs)).rejects.toThrow()
    // 标注随改名即时迁移：新键可读、旧键不复存在
    expect(getModelMeta(disabledPath)?.alias).toBe('测试标注')
    expect(getModelMeta(abs)).toBeNull()
  })

  it('启用：去除 .disabled 后缀，元数据键随迁回原名', async () => {
    const disabledPath = path.join(root, 'style-b.safetensors.disabled')
    await fs.writeFile(disabledPath, 'x')
    setModelMeta(disabledPath, { note: '禁用中的备注' })

    const handler = getRegisteredHandler('models:toggleDisabled')
    const res = await handler(makeEvent(), {
      id: disabledPath,
      disabled: false,
    })
    const abs = path.join(root, 'style-b.safetensors')
    expect(res).toEqual({ path: abs })
    await expect(fs.access(abs)).resolves.toBeUndefined()
    expect(getModelMeta(abs)?.note).toBe('禁用中的备注')
    expect(getModelMeta(disabledPath)).toBeNull()
  })

  it('幂等：状态未变化时直接返回原路径，不触碰磁盘', async () => {
    const abs = path.join(root, 'style-c.safetensors')
    await fs.writeFile(abs, 'x')
    const handler = getRegisteredHandler('models:toggleDisabled')
    expect(await handler(makeEvent(), { id: abs, disabled: false })).toEqual({
      path: abs,
    })
    const disabledPath = path.join(root, 'style-d.safetensors.disabled')
    await fs.writeFile(disabledPath, 'x')
    expect(
      await handler(makeEvent(), { id: disabledPath, disabled: true }),
    ).toEqual({ path: disabledPath })
    await expect(fs.access(abs)).resolves.toBeUndefined()
  })

  it('无效参数拒绝：空标识走 handler 语义文案，非法 disabled 类型被 schema 前置拦截', async () => {
    const handler = getRegisteredHandler('models:toggleDisabled')
    expect(await handler(makeEvent(), { id: '', disabled: true })).toEqual({
      error: '无效的模型标识',
    })
    // disabled 非布尔在 schema 层即拒绝（handler 内语义校验为纵深防御）
    const abs = path.join(root, 'style-e.safetensors')
    await fs.writeFile(abs, 'x')
    const res = await handler(makeEvent(), { id: abs, disabled: 'yes' })
    expect(typeof res.error).toBe('string')
    expect(res.error).not.toBe('无效的禁用状态')
    await expect(fs.access(abs)).resolves.toBeUndefined()
    await expect(fs.access(`${abs}.disabled`)).rejects.toThrow()
  })

  it('目标名已存在时拒绝（含 .disabled 占位目录），原文件不受扰动', async () => {
    const abs = path.join(root, 'style-f.safetensors')
    await fs.writeFile(abs, 'x')
    await fs.mkdir(`${abs}.disabled`)
    const handler = getRegisteredHandler('models:toggleDisabled')
    const res = await handler(makeEvent(), { id: abs, disabled: true })
    expect(res).toEqual({ error: '目标文件名已存在' })
    await expect(fs.access(abs)).resolves.toBeUndefined()
  })

  it('磁盘改名失败时返回错误且不迁移元数据', async () => {
    const abs = path.join(root, 'style-g.safetensors')
    await fs.writeFile(abs, 'x')
    setModelMeta(abs, { alias: '保留' })
    const handler = getRegisteredHandler('models:toggleDisabled')
    const warnSpy = vi.spyOn(logger, 'warn').mockImplementation(() => {})
    const renameSpy = vi
      .spyOn(fs, 'rename')
      .mockRejectedValue(
        Object.assign(new Error('EBUSY: resource busy'), { code: 'EBUSY' }),
      )
    try {
      const res = await handler(makeEvent(), { id: abs, disabled: true })
      expect(res.error).toBe('改名失败: EBUSY: resource busy')
      // 改名未成功：元数据仍挂在原键下，等待用户重试
      expect(getModelMeta(abs)?.alias).toBe('保留')
      expect(warnSpy).toHaveBeenCalledWith(
        expect.stringContaining('禁用/启用改名失败'),
      )
    } finally {
      renameSpy.mockRestore()
      warnSpy.mockRestore()
    }
  })

  it('大维护操作持锁期间禁用被拒（OPT-14 互斥）', async () => {
    const abs = path.join(root, 'style-h.safetensors')
    await fs.writeFile(abs, 'x')
    const token = tryAcquireMaintenance('scan', root)
    try {
      const handler = getRegisteredHandler('models:toggleDisabled')
      const res = await handler(makeEvent(), { id: abs, disabled: true })
      expect(res).toEqual({ error: '正在扫描中，请稍候' })
      await expect(fs.access(abs)).resolves.toBeUndefined()
      await expect(fs.access(`${abs}.disabled`)).rejects.toThrow()
    } finally {
      releaseMaintenance(token)
    }
  })
})
