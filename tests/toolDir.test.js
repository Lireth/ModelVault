import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import fs from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import { fakeUserData } from './setup'

vi.mock('electron', () => ({
  app: { getPath: vi.fn(() => fakeUserData), isPackaged: true },
}))

import { sendModelsToToolDir } from '../src/main/services/tool-dir'
import {
  flushSettingsSave,
  loadData,
  loadSettings,
  setDataRoot,
  updateSettings,
} from '../src/main/services/store'

/**
 * 发送到绘画工具目录（F2）测试：
 * 该链路的承诺是「只复制、不覆盖、可解释」——库内副本与标注必须始终保留，
 * 目标同名文件绝不被覆盖，失败项逐条回传原因。本文件逐条锁定这些边界。
 */

const roots = []
let libRoot
let toolRoot

/** 在库内创建模型（可带同名 .txt sidecar） */
async function makeModel(name, { sidecar = false, dirRel = '' } = {}) {
  const dir = path.join(libRoot, dirRel)
  await fs.mkdir(dir, { recursive: true })
  const file = path.join(dir, name)
  await fs.writeFile(file, 'model-bytes')
  if (sidecar) {
    await fs.writeFile(
      path.join(dir, `${name.replace(/\.[^.]+$/, '')}.txt`),
      'trigger-words',
    )
  }
  return file
}

beforeEach(async () => {
  libRoot = await fs.mkdtemp(path.join(os.tmpdir(), 'modelvault-tool-lib-'))
  toolRoot = await fs.mkdtemp(path.join(os.tmpdir(), 'modelvault-tool-dir-'))
  roots.push(libRoot, toolRoot)
  setDataRoot(libRoot)
  await loadSettings()
  await updateSettings({ modelsFolder: libRoot, modelsFolders: [libRoot] })
  await loadData()
})

afterEach(async () => {
  await flushSettingsSave().catch(() => {})
  for (const dir of roots.splice(0)) {
    await fs.rm(dir, { recursive: true, force: true }).catch(() => {})
  }
})

describe('sendModelsToToolDir', () => {
  it('未配置工具目录时拒绝并提示去设置页', async () => {
    const file = await makeModel('m.safetensors')
    const res = await sendModelsToToolDir([file])
    expect(res.error).toContain('尚未配置绘画工具目录')
  })

  it('工具目录等于当前模型库时拒绝（避免自我复制出重复文件）', async () => {
    const file = await makeModel('m.safetensors')
    await updateSettings({ toolDir: libRoot })
    const res = await sendModelsToToolDir([file])
    expect(res.error).toContain('就是当前模型库')
  })

  it('工具目录不存在或不是目录时给出明确错误', async () => {
    const file = await makeModel('m.safetensors')
    await updateSettings({ toolDir: path.join(toolRoot, 'missing') })
    expect((await sendModelsToToolDir([file])).error).toContain(
      '不存在或不可访问',
    )

    const asFile = path.join(toolRoot, 'not-a-dir')
    await fs.writeFile(asFile, 'x')
    await updateSettings({ toolDir: asFile })
    expect((await sendModelsToToolDir([file])).error).toContain(
      '不是有效文件夹',
    )
  })

  it('复制模型与同名 sidecar：源保留、目标到位', async () => {
    const file = await makeModel('lora_a.safetensors', { sidecar: true })
    await updateSettings({ toolDir: toolRoot })

    const res = await sendModelsToToolDir([file])

    expect(res.error).toBeUndefined()
    expect(res.copied).toBe(1)
    expect(res.skipped).toEqual([])
    expect(res.failed).toEqual([])
    // 目标扁平落点：文件名一致
    expect(
      await fs.readFile(path.join(toolRoot, 'lora_a.safetensors'), 'utf-8'),
    ).toBe('model-bytes')
    expect(await fs.readFile(path.join(toolRoot, 'lora_a.txt'), 'utf-8')).toBe(
      'trigger-words',
    )
    // 源文件仍在（只复制不移动）
    expect(await fs.readFile(file, 'utf-8')).toBe('model-bytes')
  })

  it('子目录模型同样扁平复制到工具目录根', async () => {
    const file = await makeModel('nested.safetensors', { dirRel: '角色/风格' })
    await updateSettings({ toolDir: toolRoot })

    const res = await sendModelsToToolDir([file])

    expect(res.copied).toBe(1)
    await expect(
      fs.access(path.join(toolRoot, 'nested.safetensors')),
    ).resolves.toBeUndefined()
    // 不镜像子目录
    await expect(
      fs.access(path.join(toolRoot, '角色', '风格', 'nested.safetensors')),
    ).rejects.toThrow()
  })

  it('目标已存在同名文件时跳过且不覆盖', async () => {
    const file = await makeModel('dup.safetensors')
    await updateSettings({ toolDir: toolRoot })
    await fs.writeFile(path.join(toolRoot, 'dup.safetensors'), 'existing')

    const res = await sendModelsToToolDir([file])

    expect(res.copied).toBe(0)
    expect(res.skipped).toHaveLength(1)
    expect(res.skipped[0].reason).toContain('同名文件')
    expect(
      await fs.readFile(path.join(toolRoot, 'dup.safetensors'), 'utf-8'),
    ).toBe('existing')
  })

  it('库外路径计入 failed（不触碰目标目录）', async () => {
    await updateSettings({ toolDir: toolRoot })
    const outside = path.join(os.tmpdir(), 'outside-tool.safetensors')
    await fs.writeFile(outside, 'x')
    roots.push(outside)

    const res = await sendModelsToToolDir([outside])

    expect(res.copied).toBe(0)
    expect(res.failed).toHaveLength(1)
    expect(res.failed[0].error).toContain('不在当前库内')
  })
})
