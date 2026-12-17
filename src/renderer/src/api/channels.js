/**
 * 旧 IPC 通道 ↔ Tauri command 映射（运行时由 Rust `modelvault-ipc` 导出的
 * `ipc-contract.js` 驱动，避免前后端手工维护两份清单产生漂移）。
 *
 * - `INVOKE_COMMANDS`：58 个旧通道的 command 映射；
 * - `CHANNEL_STATUS`：各通道后端迁移状态（implemented / partial / pending）；
 * - `EVENT_CHANNELS`：12 个旧主→渲染事件通道；
 * - `INTERNAL_EVENTS`：兼容层内部事件与 `fs:*` 服务事件。
 */

import { IPC_CONTRACT } from '../../../shared/generated/ipc-contract.js'

/** @typedef {{ channel: string, command: string, status: string, reason: string | null }} ContractChannel */

/** @type {readonly ContractChannel[]} */
const channels = Object.freeze(IPC_CONTRACT.channels)

/** 58 个旧通道名（顺序与 Rust 契约一致）。 */
export const LEGACY_CHANNELS = Object.freeze(
  channels.map((item) => item.channel),
)

/** 旧通道 → Tauri command 名。 */
export const INVOKE_COMMANDS = Object.freeze(
  Object.fromEntries(channels.map((item) => [item.channel, item.command])),
)

/** 旧通道 → 后端迁移状态（implemented / partial / pending）。 */
export const CHANNEL_STATUS = Object.freeze(
  Object.fromEntries(channels.map((item) => [item.channel, item.status])),
)

/** 旧事件通道（12 个，主进程 → 渲染进程）。 */
export const EVENT_CHANNELS = Object.freeze(
  IPC_CONTRACT.events
    .map((item) => item.channel)
    .filter((channel) => !channel.startsWith('fs:')),
)

/** 文件系统服务事件（新增通道）。 */
export const FS_EVENT_CHANNELS = Object.freeze(
  IPC_CONTRACT.events
    .map((item) => item.channel)
    .filter((channel) => channel.startsWith('fs:')),
)

/** 内部事件（仅兼容层/基础环境使用，不进入旧业务事件契约）。 */
export const INTERNAL_EVENTS = Object.freeze([
  'internal:ready',
  'internal:test',
  ...FS_EVENT_CHANNELS,
])

export const EVENT_CHANNEL_SET = new Set([
  ...EVENT_CHANNELS,
  ...INTERNAL_EVENTS,
])
