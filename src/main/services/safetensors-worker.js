import { Worker } from 'node:worker_threads'
import { unrefTimeout } from '../utils'

/**
 * safetensors 头部解析线程（PERF-HEADER）：
 * 大头部的 UTF-8 解码、JSON.parse、元信息提取与张量索引统计整体移入
 * worker_threads，主线程只收发轻量结果。此前这些同步 CPU 工作直接占用
 * Electron 主线程（单头可达 16MB、14 万张量键，实测约 200ms/个），扫描
 * 期间 IPC、窗口交互与进度推送会出现长任务抖动。
 *
 * 设计要点（与 hash-worker-pool / json-serializer 同一范式）：
 * - 内联源码（eval: true）：规避 electron-vite 主进程 bundle 的额外 entry
 *   配置与 vitest ESM 环境下的 worker 文件路径解析问题，dev/打包/测试
 *   三环境行为一致；
 * - 单例 worker 串行处理：头部解析在装饰链中占比低，串行可避免多份 16MB
 *   头部同时驻留（内存峰值与大头部闸门同一约束）；主线程只在派发时做一次
 *   结构化克隆，不参与任何同步解析；
 * - 任务 id 路由 + 超时保护：worker 崩溃/超时/启动失败一律 reject，由调用
 *   方回退主线程解析，语义与旧实现完全一致（解析结果不因线程问题失败）；
 * - 回传结果只含 info + tensorStats 摘要（数 KB），克隆成本可忽略；
 * - unref：常驻线程不阻止应用退出。
 *
 * 内联解析实现必须与 safetensors.js 的纯函数保持一致：worker 内无法直接
 * 复用主进程 bundle 的 ESM 源码。tests/safetensors.test.js 的 worker 路径
 * 对照用例守护两侧结果一致。
 */

/** 单任务解析超时（ms）：16MB 头部在极慢机器上仍远低于该值 */
const TASK_TIMEOUT_MS = 30_000

const WORKER_SOURCE = String.raw`
const { parentPort } = require('node:worker_threads')
const TAG_CANDIDATES_LIMIT = 15
const DTYPE_BYTES = {
  F64: 8,
  I64: 8,
  U64: 8,
  F32: 4,
  I32: 4,
  F16: 2,
  BF16: 2,
  I16: 2,
  I8: 1,
  U8: 1,
  BOOL: 1,
  F8_E4M3: 1,
  F8_E5M2: 1
}
const EMPTY_INFO = Object.freeze({
  title: '',
  author: '',
  baseModel: '',
  networkModule: '',
  networkAlpha: null,
  precision: '',
  resMin: null,
  resMax: null,
  triggerCandidates: []
})

function parseResolution(text) {
  if (typeof text !== 'string') return null
  const m = /(\d+(?:\.\d+)?)\s*[xX×]\s*(\d+(?:\.\d+)?)/.exec(text)
  if (!m) return null
  const w = Math.round(parseFloat(m[1]))
  const h = Math.round(parseFloat(m[2]))
  if (!w || !h) return null
  return { min: Math.min(w, h), max: Math.max(w, h) }
}

function extractTagCandidates(raw, limit = TAG_CANDIDATES_LIMIT) {
  let parsed = raw
  if (typeof raw === 'string') {
    try {
      parsed = JSON.parse(raw)
    } catch {
      return []
    }
  }
  if (!parsed || typeof parsed !== 'object') return []
  const counts = new Map()
  for (const dataset of Object.values(parsed)) {
    if (!dataset || typeof dataset !== 'object') continue
    for (const [tag, n] of Object.entries(dataset)) {
      const t = tag.trim()
      if (!t) continue
      counts.set(t, (counts.get(t) || 0) + (Number.isFinite(n) ? n : 0))
    }
  }
  return [...counts.entries()]
    .sort((a, b) => b[1] - a[1])
    .slice(0, limit)
    .map(([t]) => t)
}

function extractSafetensorsInfo(metadata) {
  if (!metadata || typeof metadata !== 'object') return null
  const str = (v) => (typeof v === 'string' ? v.trim() : '')
  const res = parseResolution(str(metadata.ss_resolution))
  const alpha = parseFloat(str(metadata.ss_network_alpha))
  const triggerCandidates = extractTagCandidates(metadata.ss_tag_frequency)
  return {
    title: str(metadata['modelspec.title']),
    author: str(metadata['modelspec.author']),
    baseModel:
      str(metadata.ss_base_model_version) ||
      str(metadata['modelspec.architecture']),
    networkModule: str(metadata.ss_network_module),
    networkAlpha: Number.isFinite(alpha) ? alpha : null,
    precision: str(metadata.ss_mixed_precision) || str(metadata.ss_precision),
    resMin: res ? res.min : null,
    resMax: res ? res.max : null,
    triggerCandidates
  }
}

function inferArchitecture(keys) {
  let hasCheckpoint = false
  let hasCond2 = false
  let hasCond1 = false
  let hasTextEncoders = false
  let flux = false
  let sd3 = false
  let sdxlLora = false
  let classicLora = false
  for (const key of keys) {
    if (
      key.startsWith('model.diffusion_model.') ||
      key.startsWith('first_stage_model.')
    ) {
      hasCheckpoint = true
    }
    if (key.startsWith('conditioner.embedders.1.')) hasCond2 = true
    else if (key.startsWith('conditioner.embedders.0.')) hasCond1 = true
    if (key.startsWith('text_encoders.')) hasTextEncoders = true
    if (key.includes('double_blocks') || key.includes('single_blocks'))
      flux = true
    else if (key.includes('joint_blocks')) sd3 = true
    if (key.startsWith('lora_te2_')) sdxlLora = true
    if (
      key.startsWith('lora_unet_input_blocks') ||
      key.startsWith('lora_unet_output_blocks') ||
      key.startsWith('lora_unet_down_blocks') ||
      key.startsWith('lora_unet_up_blocks')
    ) {
      classicLora = true
    }
  }
  if (hasCheckpoint) {
    if (hasCond2) return 'SDXL'
    if (hasTextEncoders) return flux ? 'Flux' : sd3 ? 'SD3.5' : ''
    if (hasCond1) return 'SD1.5'
    return ''
  }
  if (flux) return 'Flux'
  if (sd3) return 'SD3.5'
  if (sdxlLora) return 'SDXL'
  if (classicLora) return 'SD1.5'
  return ''
}

function classifyTensorKey(key) {
  if (
    key.startsWith('conditioner.') ||
    key.startsWith('text_encoders.') ||
    key.startsWith('text_model.') ||
    key.startsWith('lora_te') ||
    key.startsWith('lora_te1_') ||
    key.startsWith('lora_te2_')
  ) {
    return 'textEncoder'
  }
  if (key.startsWith('first_stage_model.') || key.startsWith('lora_vae'))
    return 'vae'
  if (
    key.startsWith('model.diffusion_model.') ||
    key.startsWith('diffusion_model.') ||
    key.startsWith('lora_unet') ||
    key.startsWith('transformer.')
  ) {
    return 'unet'
  }
  return ''
}

function analyzeTensorIndex(header) {
  if (!header || typeof header !== 'object') return null
  const dtypeParams = new Map()
  const dtypeTensors = new Map()
  const componentBytes = { textEncoder: 0, unet: 0, vae: 0 }
  let tensorCount = 0
  let paramCount = 0
  let dataRegionEnd = 0
  const keys = []
  for (const [key, entry] of Object.entries(header)) {
    if (key === '__metadata__') continue
    if (!entry || typeof entry !== 'object') continue
    const shape = entry.shape
    if (!Array.isArray(shape) || shape.length === 0) continue
    const dtype = typeof entry.dtype === 'string' ? entry.dtype : ''
    if (!dtype) continue
    let n = 1
    for (const dim of shape) {
      if (!Number.isFinite(dim) || dim < 0) {
        n = 0
        break
      }
      n *= dim
    }
    tensorCount += 1
    paramCount += n
    const bytes = n * (DTYPE_BYTES[dtype] || 0)
    dtypeParams.set(dtype, (dtypeParams.get(dtype) || 0) + n)
    dtypeTensors.set(dtype, (dtypeTensors.get(dtype) || 0) + 1)
    const component = classifyTensorKey(key)
    if (component) componentBytes[component] += bytes
    const offsets = entry.data_offsets
    if (
      Array.isArray(offsets) &&
      Number.isFinite(offsets[1]) &&
      offsets[1] >= 0
    ) {
      if (offsets[1] > dataRegionEnd) dataRegionEnd = offsets[1]
    }
    keys.push(key)
  }
  if (tensorCount === 0) return null
  const classified =
    componentBytes.textEncoder + componentBytes.unet + componentBytes.vae
  const componentRatios = { textEncoder: 0, unet: 0, vae: 0 }
  if (classified > 0) {
    componentRatios.textEncoder = componentBytes.textEncoder / classified
    componentRatios.unet = componentBytes.unet / classified
    componentRatios.vae = componentBytes.vae / classified
  }
  const dtypes = [...dtypeParams.entries()]
    .sort((a, b) => b[1] - a[1])
    .slice(0, 5)
    .map(([dtype, params]) => ({
      dtype,
      params,
      tensors: dtypeTensors.get(dtype) || 0
    }))
  return {
    tensorCount,
    paramCount,
    dtypeMain: dtypes.length > 0 ? dtypes[0].dtype : '',
    dtypes,
    architecture: inferArchitecture(keys),
    componentRatios,
    dataRegionEnd
  }
}

function hasUsefulInfo(info) {
  if (!info) return false
  return Boolean(
    info.title ||
    info.author ||
    info.baseModel ||
    info.networkModule ||
    info.precision ||
    Number.isFinite(info.resMin) ||
    info.triggerCandidates.length > 0
  )
}

function parseHeaderText(text) {
  let header
  try {
    header = JSON.parse(text)
  } catch {
    return null
  }
  if (!header || typeof header !== 'object') return null
  const info = extractSafetensorsInfo(header.__metadata__) || {
    ...EMPTY_INFO,
    triggerCandidates: []
  }
  const tensorStats = analyzeTensorIndex(header)
  if (!hasUsefulInfo(info) && !tensorStats) return null
  return { ...info, tensorStats: tensorStats || null }
}

parentPort.on('message', (msg) => {
  if (!msg || typeof msg.id !== 'number') return
  try {
    const text = new TextDecoder().decode(msg.data)
    if (msg.op === 'validate') {
      // 健康检查只要求头部 JSON 可解析：语法错误是业务结论而非线程故障
      try {
        JSON.parse(text)
        parentPort.postMessage({ id: msg.id, ok: true })
      } catch {
        parentPort.postMessage({ id: msg.id, ok: false })
      }
      return
    }
    parentPort.postMessage({ id: msg.id, result: parseHeaderText(text) })
  } catch (err) {
    parentPort.postMessage({ id: msg.id, error: err.message || String(err) })
  }
})
`

/** 单例 worker（惰性创建；崩溃/超时后置空，下次调用重建） */
/** @type {import('node:worker_threads').Worker|null} */
let worker = null
let nextTaskId = 0
/**
 * 在途任务表（id → 结算句柄）
 * @type {Map<number, {resolve: (value: any) => void,
 *   reject: (err: Error) => void, timer: ReturnType<typeof setTimeout>}>}
 */
const pending = new Map()

/**
 * 终止 worker 并拒绝全部在途任务（调用方随后回退主线程）。
 * @param {import('node:worker_threads').Worker} w 待终止的 worker
 * @param {unknown} cause 失败原因
 */
function failWorker(w, cause) {
  if (worker !== w) return
  worker = null
  try {
    w.terminate().catch(() => {})
  } catch {
    /* 已退出 */
  }
  const err = cause instanceof Error ? cause : new Error(String(cause))
  for (const [id, task] of [...pending]) {
    pending.delete(id)
    clearTimeout(task.timer)
    task.reject(err)
  }
}

/**
 * 惰性创建 worker 并绑定消息路由。
 * @returns {import('node:worker_threads').Worker}
 */
function ensureWorker() {
  if (worker) return worker
  const w = new Worker(WORKER_SOURCE, { eval: true })
  // unref：头部解析是扫描/体检的后台工作，不得阻止应用退出
  w.unref()
  w.on('message', (msg) => {
    if (worker !== w || !msg || typeof msg.id !== 'number') return
    const task = pending.get(msg.id)
    if (!task) return
    pending.delete(msg.id)
    clearTimeout(task.timer)
    if (msg.error) task.reject(new Error(msg.error))
    else task.resolve(msg)
  })
  w.on('error', (err) => failWorker(w, err))
  w.on('exit', (code) => {
    if (worker !== w) return
    failWorker(w, new Error(`safetensors 头部解析线程已退出（code=${code}）`))
  })
  worker = w
  return w
}

/**
 * 向 worker 派发一个头部任务（消息 id 路由 + 超时保护）。
 * @param {'parse'|'validate'} op 任务类型
 * @param {Buffer} headerBuf 头部字节（结构化克隆副本，主线程不转移所有权）
 * @returns {Promise<any>} worker 原始回包
 */
function requestHeaderTask(op, headerBuf) {
  // worker 创建失败直接抛错：调用方（async 函数内）转为 rejected promise 回退
  const w = ensureWorker()
  const id = nextTaskId++
  return new Promise((resolve, reject) => {
    const timer = unrefTimeout(() => {
      failWorker(
        w,
        new Error(`safetensors 头部解析超时（${TASK_TIMEOUT_MS}ms）`),
      )
    }, TASK_TIMEOUT_MS)
    pending.set(id, { resolve, reject, timer })
    try {
      w.postMessage({ id, op, data: headerBuf })
    } catch (err) {
      pending.delete(id)
      clearTimeout(timer)
      reject(err)
    }
  })
}

/**
 * 在 worker 中解析 safetensors 头部缓冲（与主线程 parseHeaderBuffer 等价）。
 * @param {Buffer} headerBuf 头部 JSON 字节（不含 8 字节长度区）
 * @returns {Promise<object|null>} 解析信息；JSON 损坏或无可用内容返回 null
 */
export async function parseHeaderInWorker(headerBuf) {
  const msg = await requestHeaderTask('parse', headerBuf)
  return msg.result === undefined ? null : msg.result
}

/**
 * 在 worker 中校验头部 JSON 可解析（与主线程 JSON.parse 健康检查等价）。
 * @param {Buffer} headerBuf 头部 JSON 字节
 * @returns {Promise<boolean>} JSON 可解析返回 true
 */
export async function validateHeaderInWorker(headerBuf) {
  const msg = await requestHeaderTask('validate', headerBuf)
  return msg.ok === true
}

/**
 * 重置线程状态（仅供单元测试隔离使用；生产代码严禁调用）。
 * @returns {Promise<void>}
 */
export async function resetSafetensorsWorkerForTests() {
  const w = worker
  if (w) failWorker(w, new Error('safetensors 头部解析线程已重置'))
  nextTaskId = 0
  if (w) await w.terminate().catch(() => {})
}
