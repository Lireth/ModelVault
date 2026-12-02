import fs from 'node:fs/promises'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

/**
 * 编译产物体积基线检查（O10）：
 *
 * 便携单文件 EXE 模式下产物体积直接决定首启解压耗时与分发包大小，但体积
 * 回归（误把依赖打进 bundle、资源被整目录复制、chunk 拆分失效）在现有
 * 门禁里只会表现为「构建成功」——没有任何信号。本脚本对 `out/`
 * 三端产物做字节统计并与提交在仓库的体积基线对比，超阈值即非零退出，
 * 可直接作为 CI 门禁。
 *
 * 用法：
 *   node scripts/size-check.mjs            对比基线（CI 门禁）
 *   node scripts/size-check.mjs --write    把当前体积写为基线（体积变化合理时）
 *   node scripts/size-check.mjs --json     以 JSON 输出统计（供二次处理）
 *
 * 判定口径（防止小体量抖动误报，同时兜住大体积膨胀）：
 * - 总量增长 > max(基线 × 5%, 512KB) 判失败；
 * - 任一分组（main/preload/renderer）增长 > 10% 仅告警（分组量级差异大，
 *   绝对阈值无法通用）。
 */

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const OUT_DIR = path.join(root, 'out')
const BASELINE_FILE = path.join(root, 'scripts', 'size-baseline.json')

/** 总量允许增长比例（相对基线） */
const TOTAL_GROWTH_LIMIT_PCT = 5
/** 总量允许增长的最小绝对余量：小体量浮动的噪声不触发失败 */
const TOTAL_GROWTH_SLACK_BYTES = 512 * 1024
/** 单分组增长告警比例 */
const GROUP_WARN_PCT = 10

const writeMode = process.argv.includes('--write')
const jsonMode = process.argv.includes('--json')

/**
 * 递归收集目录内全部文件（相对 out/ 的 POSIX 路径 + 字节数）
 * @param {string} dir 起始目录
 * @returns {Promise<Array<{rel: string, size: number}>>}
 */
async function collectFiles(dir) {
  /** @type {Array<{rel: string, size: number}>} */
  const files = []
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
      } else if (entry.isFile()) {
        const stat = await fs.stat(abs)
        files.push({
          rel: path.relative(OUT_DIR, abs).split(path.sep).join('/'),
          size: stat.size,
        })
      }
    }
  }
  await walk(dir)
  return files
}

/**
 * 按产物区段分组（main / preload / renderer / 其他）
 * @param {Array<{rel: string, size: number}>} files 文件列表
 * @returns {{groups: Record<string, number>, totalBytes: number}}
 */
function summarize(files) {
  /** @type {Record<string, number>} */
  const groups = {}
  let totalBytes = 0
  for (const file of files) {
    const group = ['main', 'preload', 'renderer'].includes(
      file.rel.split('/')[0],
    )
      ? file.rel.split('/')[0]
      : 'other'
    groups[group] = (groups[group] || 0) + file.size
    totalBytes += file.size
  }
  return { groups, totalBytes }
}

/**
 * 人类可读体积文案
 * @param {number} bytes 字节数
 * @returns {string}
 */
function formatBytes(bytes) {
  if (bytes >= 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(2)}MB`
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)}KB`
  return `${bytes}B`
}

/**
 * 读取体积基线（不存在返回 null）
 * @returns {Promise<any|null>}
 */
async function readBaseline() {
  try {
    return JSON.parse(await fs.readFile(BASELINE_FILE, 'utf-8'))
  } catch {
    return null
  }
}

/**
 * 生成并写入基线文件
 * @param {any} summary 统计结果
 * @param {number} fileCount 文件数
 * @returns {Promise<void>}
 */
async function writeBaseline(summary, fileCount) {
  const pkg = JSON.parse(
    await fs.readFile(path.join(root, 'package.json'), 'utf-8'),
  )
  const payload = {
    // 基线随构建产物变化更新：记录生成时间与应用版本，便于追溯
    generatedAt: new Date().toISOString(),
    version: pkg.version,
    totalBytes: summary.totalBytes,
    groups: summary.groups,
    files: fileCount,
  }
  await fs.writeFile(
    BASELINE_FILE,
    `${JSON.stringify(payload, null, 2)}\n`,
    'utf-8',
  )
  console.log(`[size] 体积基线已更新: ${path.relative(root, BASELINE_FILE)}`)
  console.log(
    `[size] 总计 ${formatBytes(payload.totalBytes)}（${fileCount} 个文件）`,
  )
}

async function main() {
  let files
  try {
    files = await collectFiles(OUT_DIR)
  } catch (err) {
    console.error(
      `[size] 未找到编译产物目录 out/（${/** @type {Error} */ (err).message}），请先运行 npm run build`,
    )
    process.exit(1)
  }
  const summary = summarize(files)

  if (writeMode) {
    await writeBaseline(summary, files.length)
    return
  }

  const baseline = await readBaseline()
  if (jsonMode) {
    console.log(
      JSON.stringify(
        { ...summary, baseline: baseline || null, files: files.length },
        null,
        2,
      ),
    )
  } else {
    console.log(`[size] 产物总体积: ${formatBytes(summary.totalBytes)}`)
    for (const [group, bytes] of Object.entries(summary.groups)) {
      console.log(`[size]   ${group}: ${formatBytes(bytes)}`)
    }
  }

  if (!baseline) {
    console.error(
      '[size] 未找到体积基线 scripts/size-baseline.json，请运行 npm run size:baseline 生成并提交',
    )
    process.exit(1)
  }

  // 总量回归判定：绝对余量与小体量噪声解耦，大库仍按 5% 收敛
  const allowedBytes = Math.max(
    TOTAL_GROWTH_SLACK_BYTES,
    Math.round((baseline.totalBytes || 0) * (TOTAL_GROWTH_LIMIT_PCT / 100)),
  )
  const delta = summary.totalBytes - (baseline.totalBytes || 0)
  const groupWarnings = []
  const baselineGroups = baseline.groups || {}
  for (const [group, bytes] of Object.entries(summary.groups)) {
    const before = Number(baselineGroups[group]) || 0
    if (before <= 0) continue
    const growthPct = ((bytes - before) / before) * 100
    if (growthPct > GROUP_WARN_PCT) {
      groupWarnings.push(
        `${group} 增长 ${growthPct.toFixed(1)}%（${formatBytes(before)} → ${formatBytes(bytes)}）`,
      )
    }
  }

  if (!jsonMode) {
    console.log(
      `[size] 相对基线 ${delta >= 0 ? '+' : ''}${formatBytes(delta)}（基线 ${formatBytes(baseline.totalBytes || 0)}，允许 +${formatBytes(allowedBytes)}）`,
    )
    for (const warning of groupWarnings) {
      console.warn(`[size] 告警: ${warning}`)
    }
  }

  if (delta > allowedBytes) {
    console.error(
      `[size] 产物体积回归：增长 ${formatBytes(delta)} 超过允许上限 ${formatBytes(allowedBytes)}。` +
        '请确认是否误将依赖/资源打入 bundle；若增长为预期，请运行 npm run size:baseline 更新基线并提交。',
    )
    process.exit(1)
  }
  console.log('[size] 产物体积基线检查通过')
}

main().catch((err) => {
  console.error(`[size] 检查失败: ${err.message}`)
  process.exit(1)
})
