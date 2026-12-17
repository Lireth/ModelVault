/**
 * Tauri invoke 适配：统一 payload 包装、结果归一与错误收敛。
 *
 * 旧 preload 的 `invokeValidated(channel, payload)` 语义在此保持：
 * - 未知通道直接拒绝（fail-closed，兼容层行为）；
 * - 返回结果形状与主进程响应一致；异常被收敛为 `{ error, code }`，
 *   避免调用方出现未处理的 invoke rejection。
 */

import { invoke } from '@tauri-apps/api/core'

import { INVOKE_COMMANDS } from './channels'

/**
 * 归一化任意异常为可读文案。
 * @param {unknown} err 捕获值
 * @returns {string}
 */
function errorMessage(err) {
  if (err instanceof Error) return err.message || String(err)
  if (err && typeof err === 'object') {
    const maybe = /** @type {{ message?: unknown, error?: unknown }} */ (err)
    if (typeof maybe.error === 'string' && maybe.error) return maybe.error
    if (typeof maybe.message === 'string' && maybe.message) return maybe.message
  }
  return String(err)
}

/**
 * 与旧 preload 边界 `attachIpcErrorCode` 保持一致的兜底补码：
 * 只处理 `{ error }` / `{ canceled: true }` 且缺 code 的响应。
 * @param {any} result 命令返回值
 * @returns {any}
 */
function normalizeResult(result) {
  if (!result || typeof result !== 'object' || Array.isArray(result)) {
    return result
  }
  if (typeof result.code === 'string' && result.code) return result
  if (typeof result.error === 'string') {
    return { ...result, code: 'E_BUSINESS' }
  }
  if (result.folderMissing === true) {
    return { ...result, code: 'E_OFFLINE' }
  }
  if (result.canceled === true) {
    return { ...result, code: 'E_CANCELED' }
  }
  return result
}

/**
 * 调用旧逻辑通道对应的 Tauri command。
 * @param {string} channel 旧 IPC 通道名
 * @param {any} [payload] 载荷
 * @returns {Promise<any>}
 */
export async function invokeChannel(channel, payload) {
  const command = INVOKE_COMMANDS[channel]
  if (!command) {
    return {
      error: `不允许的 IPC 通道: ${channel}`,
      code: 'E_VALIDATION',
    }
  }
  try {
    // 统一封装：所有旧通道均以 { payload } 形式调用已注册 Tauri command；
    // 无参通道传 null（Option<Value> 反序列化为 None），由 Rust 统一 wrapper
    // 完成来源校验、schema 校验、opId 取消与错误结构收敛。
    const args = { payload: payload === undefined ? null : payload }
    const result = await invoke(command, args)
    return normalizeResult(result)
  } catch (err) {
    return { error: errorMessage(err), code: 'E_INTERNAL' }
  }
}

/**
 * 调用内部命令（非旧业务契约），直接透传参数对象。
 * @param {string} command Tauri command 名
 * @param {Record<string, any>} [args] 参数
 * @returns {Promise<any>}
 */
export async function invokeInternal(command, args = {}) {
  try {
    return await invoke(command, args)
  } catch (err) {
    return { error: errorMessage(err), code: 'E_INTERNAL' }
  }
}
