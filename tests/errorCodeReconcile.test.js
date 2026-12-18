import { describe, expect, it } from 'vitest'
import fs from 'node:fs/promises'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  EXACT_MESSAGE_CODES,
  IPC_ERROR,
  IPC_ERROR_CODES,
  classifyException,
  codeForMessage,
} from '../src/shared/error-codes'

/**
 * 错误码契约对账（O11）：
 *
 * IPC 失败响应同时携带中文 `error` 与稳定 `code`（渲染层只按 code 分支）。
 * 归类链路有两处「靠约定维持」的薄弱点，本文件把它们变成可执行断言：
 * - 兼容映射表（EXACT_MESSAGE_CODES）按文案精确匹配：产出处改了措辞，
 *   该失败路径会静默退化为 E_BUSINESS（渲染层离线/繁忙/冲突分支失效）。
 *   因此每个映射键必须仍能在源码中找到产出点；
 * - 映射值与渲染层分支比较的 code 字面量必须是枚举成员。
 *
 * 说明：与 tests/ipcSchema.test.js 同一思路（源码扫描对账），避免把
 * 「文案/常量漂移」留给人工 review。
 */

const projectRoot = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  '..',
)
const root = path.join(projectRoot, 'src')

/**
 * 递归读取目录下指定扩展名的源文本（拼接为一个可搜索的大字符串）
 * @param {string} dir 起始目录
 * @param {string[]} [extensions] 参与扫描的文件扩展名
 * @returns {Promise<string>}
 */
async function readSourceTree(dir, extensions = ['.js']) {
  /** @type {string[]} */
  const parts = []
  /**
   * @param {string} current 当前目录
   * @returns {Promise<void>}
   */
  async function walk(current) {
    const entries = await fs.readdir(current, { withFileTypes: true })
    for (const entry of entries) {
      const abs = path.join(current, entry.name)
      if (entry.isDirectory()) {
        await walk(abs)
      } else if (
        entry.isFile() &&
        extensions.some((ext) => entry.name.endsWith(ext))
      ) {
        parts.push(await fs.readFile(abs, 'utf-8'))
      }
    }
  }
  await walk(dir)
  return parts.join('\n')
}

/**
 * 读取全部生产源码（前端 JS + Rust 业务核心与 Tauri 命令层）：
 * Tauri 迁移后错误文案产出点位于 Rust `modelvault-core` / `src-tauri`。
 * @returns {Promise<string>}
 */
async function readProductionSource() {
  const parts = await Promise.all([
    readSourceTree(root, ['.js']),
    readSourceTree(path.join(projectRoot, 'src-tauri', 'src'), ['.rs']),
    readSourceTree(path.join(projectRoot, 'crates'), ['.rs']),
  ])
  return parts.join('\n')
}

describe('错误码枚举契约', () => {
  it('枚举值唯一、格式统一（E_ 前缀 + 大写词段）', () => {
    const values = Object.values(IPC_ERROR)
    expect(new Set(values).size).toBe(values.length)
    for (const code of values) {
      expect(code).toMatch(/^E_[A-Z]+(_[A-Z]+)*$/)
      expect(IPC_ERROR_CODES.has(code)).toBe(true)
    }
  })

  it('IPC_ERROR_CODES 与枚举值集合完全一致（不多不少）', () => {
    expect([...IPC_ERROR_CODES].sort()).toEqual(Object.values(IPC_ERROR).sort())
  })
})

describe('文案 → 错误码兼容映射对账', () => {
  it('每个映射值都是合法枚举成员', () => {
    for (const [message, code] of Object.entries(EXACT_MESSAGE_CODES)) {
      expect(
        IPC_ERROR_CODES.has(code),
        `映射「${message}」的码 ${code} 非法`,
      ).toBe(true)
    }
  })

  it('每个映射键仍能在源码中找到产出点（文案改名即失败）', async () => {
    const source = await readProductionSource()
    /** @type {string[]} */
    const stale = []
    for (const message of Object.keys(EXACT_MESSAGE_CODES)) {
      // 长文案在源码中可能被换行切断，按前 12 个字符做稳健命中判定
      const probe = message.slice(0, Math.min(12, message.length))
      if (!source.includes(probe)) stale.push(message)
    }
    expect(
      stale,
      `以下映射文案在源码中已不存在（需同步更新映射）: ${stale.join(' / ')}`,
    ).toEqual([])
  })
})

describe('codeForMessage 归类口径', () => {
  it('已知文案精确命中', () => {
    expect(codeForMessage('模型不在当前根目录内')).toBe(IPC_ERROR.NOT_IN_ROOT)
    expect(codeForMessage('凭证不存在')).toBe(IPC_ERROR.NOT_FOUND)
    expect(codeForMessage('目标文件名已存在')).toBe(IPC_ERROR.CONFLICT)
    expect(codeForMessage('Civitai 功能已关闭')).toBe(IPC_ERROR.DISABLED)
  })

  it('schema 门禁文案归入 VALIDATION（不误报为业务拒绝）', () => {
    expect(codeForMessage('id 须为字符串')).toBe(IPC_ERROR.VALIDATION)
    expect(codeForMessage('ids 数量超限（≤5000）')).toBe(IPC_ERROR.VALIDATION)
    expect(codeForMessage('参数无效: 未知字段 foo')).toBe(IPC_ERROR.VALIDATION)
  })

  it('未知业务文案保守归入 BUSINESS，空文案同样归入 BUSINESS', () => {
    expect(codeForMessage('该模型缺少配套元数据')).toBe(IPC_ERROR.BUSINESS)
    expect(codeForMessage('')).toBe(IPC_ERROR.BUSINESS)
    expect(codeForMessage(/** @type {any} */ (null))).toBe(IPC_ERROR.BUSINESS)
  })
})

describe('classifyException 异常归类', () => {
  /**
   * 构造带 code 的异常
   * @param {string} code Node 错误码
   */
  function errWithCode(code) {
    const err = new Error(code)
    // @ts-expect-error 动态挂载 Node 错误码
    err.code = code
    return err
  }

  it('权限 / 磁盘 IO / 离线类错误码分类稳定', () => {
    expect(classifyException(errWithCode('EACCES'))).toBe(IPC_ERROR.PERMISSION)
    expect(classifyException(errWithCode('EPERM'))).toBe(IPC_ERROR.PERMISSION)
    expect(classifyException(errWithCode('ENOSPC'))).toBe(IPC_ERROR.IO)
    expect(classifyException(errWithCode('EDQUOT'))).toBe(IPC_ERROR.IO)
    expect(classifyException(errWithCode('ENOENT'))).toBe(IPC_ERROR.NOT_FOUND)
    expect(classifyException(errWithCode('EBUSY'))).toBe(IPC_ERROR.BUSY)
    expect(classifyException(errWithCode('ECONNRESET'))).toBe(IPC_ERROR.NETWORK)
  })

  it('取消 / 超时 / 未知异常分类稳定', () => {
    const abort = new Error('aborted')
    abort.name = 'AbortError'
    expect(classifyException(abort)).toBe(IPC_ERROR.CANCELED)
    const timeout = new Error('timeout')
    timeout.name = 'TimeoutError'
    expect(classifyException(timeout)).toBe(IPC_ERROR.NETWORK)
    expect(classifyException(new Error('boom'))).toBe(IPC_ERROR.INTERNAL)
    expect(classifyException(null)).toBe(IPC_ERROR.INTERNAL)
  })
})

describe('渲染层 code 分支字面量', () => {
  it('渲染层比较的 code 字面量均为已知枚举成员', async () => {
    const source = await readSourceTree(root)
    // 渲染层习惯写 res.code === 'E_OFFLINE'（不导入常量时）；此处收集全部
    // E_ 字面量并逐一核对，拦截拼写错误导致的「分支永不命中」
    const literals = new Set(source.match(/'E_[A-Z_]+'/g) || [])
    /** @type {string[]} */
    const unknown = []
    for (const literal of literals) {
      const code = literal.slice(1, -1)
      if (!IPC_ERROR_CODES.has(code)) unknown.push(code)
    }
    expect(
      unknown,
      `源码中出现未知错误码字面量: ${unknown.join(', ')}`,
    ).toEqual([])
  })
})
