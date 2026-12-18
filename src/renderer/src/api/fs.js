/**
 * 前端文件系统服务调用入口（新增 `fs:*` 命令，独立于旧 `window.api` 业务面）。
 *
 * - 所有命令经 Rust FileSystemService 执行，路径需位于允许根目录内；
 * - copy/move/walk 支持 `opId` 取消与进度事件（`fs:copyProgress` / `fs:walkProgress`）；
 * - 返回保持 `{ error, code }` 错误形状（由 `invokeInternal` 统一收敛）。
 */

import { subscribe } from './events'
import { invokeInternal } from './invoke'

/**
 * @param {string} command Tauri command 名
 * @param {Record<string, any>} payload 载荷
 * @returns {Promise<any>}
 */
function call(command, payload) {
  return invokeInternal(command, { payload })
}

export const fsApi = {
  /** @param {string} path 路径 */
  stat(path) {
    return call('fs_stat', { path })
  },
  /** @param {string} path 路径 */
  readText(path) {
    return call('fs_read_text', { path })
  },
  /** @param {string} path 路径 */
  readBytes(path) {
    return call('fs_read_bytes', { path })
  },
  /**
   * @param {string} path 目标文件路径
   * @param {string} content 文本内容
   * @param {{ atomic?: boolean, createDirs?: boolean }} [options] 写入选项
   */
  writeText(path, content, options = {}) {
    return call('fs_write_text', { path, content, ...options })
  },
  /**
   * @param {string} path 目录路径
   * @param {{ recursive?: boolean }} [options] 创建选项
   */
  createDir(path, options = {}) {
    return call('fs_create_dir', { path, ...options })
  },
  /**
   * @param {string} path 目标路径
   * @param {{ recursive?: boolean, missingOk?: boolean }} [options] 删除选项
   */
  remove(path, options = {}) {
    return call('fs_remove', { path, ...options })
  },
  /**
   * @param {string} src 源路径
   * @param {string} dst 目标路径
   * @param {{ overwrite?: boolean }} [options] 重命名选项
   */
  rename(src, dst, options = {}) {
    return call('fs_rename', { src, dst, ...options })
  },
  /**
   * @param {string} src 源路径（文件或目录）
   * @param {string} dst 目标路径
   * @param {{ overwrite?: boolean, createDirs?: boolean, chunkSize?: number, opId?: string }} [options] 复制选项
   */
  copy(src, dst, options = {}) {
    return call('fs_copy', { src, dst, ...options })
  },
  /**
   * @param {string} src 源路径（文件或目录）
   * @param {string} dst 目标路径
   * @param {{ overwrite?: boolean, createDirs?: boolean, chunkSize?: number, opId?: string }} [options] 移动选项
   */
  move(src, dst, options = {}) {
    return call('fs_move', { src, dst, ...options })
  },
  /**
   * @param {string} root 遍历根目录
   * @param {{ maxDepth?: number, excludeDirs?: string[], extensions?: string[],
   *   includeHidden?: boolean, followSymlinks?: boolean, concurrency?: number,
   *   opId?: string }} [options] 遍历选项
   */
  walk(root, options = {}) {
    return call('fs_walk', { root, ...options })
  },
  /** @param {string} targetOpId 取消令牌 */
  cancelOp(targetOpId) {
    return call('fs_cancel_op', { targetOpId })
  },
  /** @param {(payload: any) => void} listener 进度回调 */
  onCopyProgress(listener) {
    return subscribe('fs:copyProgress', listener)
  },
  /** @param {(payload: any) => void} listener 进度回调 */
  onWalkProgress(listener) {
    return subscribe('fs:walkProgress', listener)
  },
}

export default fsApi
