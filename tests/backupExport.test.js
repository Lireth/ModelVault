import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import fs from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import { fakeUserData } from './setup'

/**
 * backup-export.js buildBackupParts 封面目录读取语义测试（#155）：
 * 封面目录读取失败（非 ENOENT，如 EACCES/杀毒软件占用）此前被
 * `.catch(() => [])` 吞成空列表，流程继续并返回成功——统计 covers=0，
 * 而 store.json 仍引用全部封面，用户以为封面已备份。
 * 用例以「covers 是普通文件」稳定构造非 ENOENT 的 readdir 失败（ENOTDIR），
 * 覆盖：显式失败 / ENOENT 合法形态 / metadata 模式不读封面目录。
 * electron 与 store 走真实临时目录，无网络与对话框。
 */

vi.mock('electron', () => ({
  app: {
    getPath: vi.fn(() => fakeUserData),
    isPackaged: true,
    getVersion: vi.fn(() => '0.8.0'),
  },
  dialog: { showSaveDialog: vi.fn() },
}))

import { buildBackupParts } from '../src/main/services/backup-export'
import {
  COVERS_DIR,
  DATA_DIR,
  flushStoreSave,
  loadData,
  loadSettings,
  setDataRoot,
  setModelMeta,
} from '../src/main/services/store'

let root
const roots = []

/** 封面目录路径（当前根） */
function coversPath() {
  return path.join(root, DATA_DIR, COVERS_DIR)
}

/** 把 covers 变成普通文件：readdir 必然以 ENOTDIR（非 ENOENT）失败 */
async function makeCoversUnreadable() {
  await fs.rm(coversPath(), { recursive: true, force: true })
  await fs.writeFile(coversPath(), 'x')
}

beforeEach(async () => {
  vi.clearAllMocks()
  root = await fs.mkdtemp(path.join(os.tmpdir(), 'modelvault-bkexport-'))
  roots.push(root)
  setDataRoot(root)
  await loadData()
  await loadSettings()
  setModelMeta(path.join(root, 'a.safetensors'), { alias: 'A' })
  await flushStoreSave()
})

afterEach(async () => {
  setDataRoot(null)
  for (const dir of roots) {
    await fs.rm(dir, { recursive: true, force: true }).catch(() => {})
  }
})

describe('buildBackupParts 封面目录读取（#155）', () => {
  it('读取失败（非 ENOENT）时显式返回错误，不产出封面数为 0 的「成功」备份', async () => {
    await makeCoversUnreadable()

    const res = await buildBackupParts({ mode: 'full' })

    expect(res.error).toBeTruthy()
    expect(res.error).toContain('读取封面目录失败')
    // 失败路径不返回可写入的部件：调用方无从产出残缺备份
    expect(res.parts).toBeUndefined()
  })

  it('ENOENT 属合法形态（库从未产生过封面）：正常收尾且封面数为 0', async () => {
    await fs.rm(coversPath(), { recursive: true, force: true })

    const res = await buildBackupParts({ mode: 'full' })

    expect(res.error).toBeUndefined()
    expect(res.covers).toBe(0)
    expect(res.parts.manifestText).toContain('"covers": 0')
  })

  it('metadata 模式不携带封面：不读封面目录，不受其读取失败影响', async () => {
    await makeCoversUnreadable()

    const res = await buildBackupParts({ mode: 'metadata' })

    expect(res.error).toBeUndefined()
    expect(res.covers).toBe(0)
  })
})
