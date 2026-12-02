import fs from 'node:fs/promises'
import path from 'node:path'
import logger from '../logger'
import { sidecarFilesFor } from './scanner'
import { getCurrentRoot, toRelKey } from './store-paths'
import {
  isPathRealWithin,
  resolveRealPath,
  sameResolvedPathIgnoreCase,
} from '../utils'
import { getSettings } from './store-settings'
import { errorMessage } from '../../shared/error-text'

/**
 * 发送模型到绘画工具目录（F2）：
 *
 * 目标用户本身就是 WebUI / ComfyUI 使用者，但「把库里这个模型交给绘画工具」
 * 此前只能靠资源管理器手动复制。本服务把这一步收敛为一次操作：
 * - **只复制、绝不移动/删除**：库内副本与标注始终保留（绘画工具目录是
 *   派生物，用户清理工具目录不影响模型库）；
 * - **扁平落点**：工具侧按文件名加载模型，复制到目标目录根（不镜像子目录）；
 * - **同名不覆盖**：目标已存在同名文件计入 skipped（可能是用户手动放进去的
 *   另一份权重，覆盖属破坏性操作）；
 * - **同名 sidecar 一并复制**（.txt / .civitai.info / 预览图，存在才复制），
 *   让工具侧能读到触发词与预览；
 * - **来源校验与跨库传输同口径**：模型必须在当前库内（含 realpath 防 junction
 *   越界），目标目录不得是当前库自身。
 */

/** 单次发送数量上限（详情页单模型；批量入口预留同口径） */
export const MAX_TOOL_SEND_IDS = 200

/**
 * 发送模型（复制）到已配置的绘画工具目录。
 * @param {string[]} ids 当前库内模型绝对路径
 * @returns {Promise<{copied: number, toolDir: string,
 *   skipped: Array<{id: string, reason: string}>,
 *   failed: Array<{id: string, error: string}>} | {error: string}>}
 */
export async function sendModelsToToolDir(ids) {
  const toolDir =
    typeof getSettings().toolDir === 'string'
      ? getSettings().toolDir.trim()
      : ''
  if (!toolDir) return { error: '尚未配置绘画工具目录，请先在设置页选择' }
  const currentRoot = getCurrentRoot()
  if (!currentRoot) return { error: '尚未设置模型文件夹' }
  if (!Array.isArray(ids) || ids.length === 0)
    return { error: '没有可发送的模型' }
  // 工具目录 = 当前库：复制只会制造重复文件，直接拒绝并提示
  if (sameResolvedPathIgnoreCase(toolDir, currentRoot)) {
    return { error: '绘画工具目录就是当前模型库，无需发送' }
  }
  const sourceReal = await resolveRealPath(currentRoot)
  if (!sourceReal) return { error: '当前模型库目录不可访问' }
  try {
    const stat = await fs.stat(toolDir)
    if (!stat.isDirectory()) return { error: '绘画工具目录不是有效文件夹' }
  } catch {
    return { error: '绘画工具目录不存在或不可访问，请在设置页重新选择' }
  }

  /** @type {Array<{id: string, reason: string}>} */
  const skipped = []
  /** @type {Array<{id: string, error: string}>} */
  const failed = []
  let copied = 0
  for (const id of ids) {
    const relKey = toRelKey(id)
    if (
      typeof id !== 'string' ||
      !relKey ||
      !(await isPathRealWithin(id, sourceReal))
    ) {
      failed.push({ id: String(id), error: '模型不在当前库内' })
      continue
    }
    const target = path.join(toolDir, path.basename(id))
    try {
      await fs.access(target)
      skipped.push({ id, reason: '目标目录已存在同名文件' })
      continue
    } catch {
      /* 目标不存在：可复制 */
    }
    try {
      await fs.copyFile(id, target)
    } catch (err) {
      failed.push({ id, error: `复制失败: ${errorMessage(err)}` })
      continue
    }
    copied += 1
    // sidecar 一并复制（存在才复制）：工具侧可读触发词/预览；失败不影响主文件
    for (const sidecar of sidecarFilesFor(id)) {
      try {
        await fs.copyFile(sidecar, path.join(toolDir, path.basename(sidecar)))
      } catch {
        /* 不存在即跳过（sidecarFilesFor 返回候选全集） */
      }
    }
  }
  if (copied > 0) {
    logger.info(`已发送 ${copied} 个模型到绘画工具目录: ${toolDir}`)
  }
  return { copied, toolDir, skipped, failed }
}
