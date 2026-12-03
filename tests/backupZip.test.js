import { describe, expect, it } from 'vitest'
import fs from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import { zipSync } from 'fflate'
import { streamBackupZip } from '../src/main/services/backup-zip'

/**
 * backup-zip 流式解压的时间片实现（PERF-UNZIP）回归：
 * 高压缩比/大条目改为按条目压缩比分片喂入 + 异步拼装后，内容必须逐字节完整，
 * 且逐条上限、封面写盘分流等既有语义不变。
 */

async function writeZip(dir, files, level) {
  const file = path.join(dir, 'backup.zip')
  await fs.writeFile(file, zipSync(files, { level }))
  return file
}

async function withTempDir(run) {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'mv-backup-zip-'))
  try {
    return await run(dir)
  } finally {
    await fs.rm(dir, { recursive: true, force: true }).catch(() => {})
  }
}

describe('streamBackupZip 分片解压（PERF-UNZIP）', () => {
  it('高压缩比大封面与元数据分片解压后逐字节完整', async () => {
    await withTempDir(async (dir) => {
      // 8MB 全零：压缩比极高，验证按压缩比切分后边界与内容不丢字节
      const cover = new Uint8Array(8 * 1024 * 1024)
      cover[0] = 0x11
      cover[cover.length - 1] = 0x22
      const storeText = JSON.stringify({
        version: 1,
        models: {
          'a.safetensors': { note: 'x'.repeat(1000) },
        },
      })
      const file = await writeZip(
        dir,
        {
          'manifest.json': new TextEncoder().encode(
            '{"app":"modelvault-backup"}',
          ),
          'library/store.json': new TextEncoder().encode(storeText),
          'library/covers/big.jpg': cover,
        },
        6,
      )

      /** @type {Array<{name: string, data: Uint8Array}>} */
      const written = []
      const entries = await streamBackupZip(file, {
        coverWriter: async (name, data) => {
          written.push({ name, data })
        },
      })

      expect(written).toHaveLength(1)
      const first = /** @type {{name: string, data: Uint8Array}} */ (written[0])
      expect(first.name).toBe('big.jpg')
      expect(first.data.length).toBe(cover.length)
      expect(first.data[0]).toBe(0x11)
      expect(first.data[cover.length - 1]).toBe(0x22)
      expect(new TextDecoder().decode(entries['library/store.json'])).toBe(
        storeText,
      )
      expect(new TextDecoder().decode(entries['manifest.json'])).toContain(
        'modelvault-backup',
      )
    })
  })

  it('stored（未压缩）大封面走最大分片仍逐字节完整', async () => {
    await withTempDir(async (dir) => {
      // stored 条目无膨胀：按最大分片喂入，验证跨分片拼装无错位
      const cover = new Uint8Array(4 * 1024 * 1024)
      for (let i = 0; i < cover.length; i += 1) {
        cover[i] = (i * 131 + 17) & 0xff
      }
      const file = await writeZip(
        dir,
        {
          'library/covers/stored.jpg': cover,
        },
        0,
      )

      /** @type {Uint8Array|null} */
      let received = null
      await streamBackupZip(file, {
        coverWriter: async (name, data) => {
          expect(name).toBe('stored.jpg')
          received = data
        },
      })

      expect(received).not.toBeNull()
      const data = /** @type {Uint8Array} */ (received)
      expect(Buffer.from(data).equals(Buffer.from(cover))).toBe(true)
    })
  })
})
