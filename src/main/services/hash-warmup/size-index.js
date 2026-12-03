import fs from 'node:fs/promises'
import logger from '../../logger'
import { getModelMeta, setModelMeta } from '../store'
import { computeQuickFingerprint } from '../quick-fingerprint'
import { errorMessage } from '../../../shared/error-text'
import { warmup } from './state'
import { isHashFailSuppressed } from './failures'
import { pushQueue } from './queue'

/**
 * 体积索引与候选预筛域（O1/OP-C，O8 自 hash-warmup.js 拆出）：
 * 已知体积表/体积反查索引的维护、缓存有效性判定、快指纹获取
 * （两阶段查重的阶段一）与碰撞同伴补入队。
 */

/**
 * 规范化请求项：字符串或 {id, size, mtimeMs} 对象（扫描装饰结果可直接传入）
 * @param {Array<string|{id?: string, size?: number|null, mtimeMs?: number|null}>} items
 * @returns {Array<{id: string, size: number|null, mtimeMs: number|null}>}
 */
export function normalizeRequestItems(items) {
  /** @type {Array<{id: string, size: number|null, mtimeMs: number|null}>} */
  const out = []
  for (const item of Array.isArray(items) ? items : []) {
    if (typeof item === 'string' && item) {
      out.push({ id: item, size: null, mtimeMs: null })
    } else if (
      item &&
      typeof item === 'object' &&
      typeof item.id === 'string' &&
      item.id
    ) {
      out.push({
        id: item.id,
        // isFinite 判定为真时必为有限数（类型 cast，运行时零改动）
        size: Number.isFinite(item.size)
          ? /** @type {number} */ (item.size)
          : null,
        mtimeMs: Number.isFinite(item.mtimeMs)
          ? /** @type {number} */ (item.mtimeMs)
          : null,
      })
    }
  }
  return out
}

/**
 * 从体积反查索引中移除某 id（更新体积前调用）
 * @param {string} id 模型绝对路径
 */
function removeFromSizeIndex(id) {
  const info = warmup.knownInfo.get(id)
  if (!info || !Number.isFinite(info.size)) return
  const set = warmup.sizeIndex.get(info.size)
  if (!set) return
  set.delete(id)
  if (set.size === 0) warmup.sizeIndex.delete(info.size)
}

/**
 * 记录/更新模型的体积与 mtime（体积未知时保留旧值，避免降级为无信息）。
 * @param {string} id 模型绝对路径
 * @param {number|null} size 文件字节数
 * @param {number|null} mtimeMs 文件修改时间
 */
export function rememberInfo(id, size, mtimeMs) {
  const prev = warmup.knownInfo.get(id)
  if (prev) removeFromSizeIndex(id)
  const next = {
    size: Number.isFinite(size)
      ? size
      : prev && Number.isFinite(prev.size)
        ? prev.size
        : null,
    mtimeMs: Number.isFinite(mtimeMs)
      ? mtimeMs
      : prev && Number.isFinite(prev.mtimeMs)
        ? prev.mtimeMs
        : null,
  }
  warmup.knownInfo.set(id, next)
  if (Number.isFinite(next.size)) {
    let set = warmup.sizeIndex.get(next.size)
    if (!set) {
      set = new Set()
      warmup.sizeIndex.set(next.size, set)
    }
    set.add(id)
  }
}

/**
 * 缓存是否确定有效（哈希存在且 mtime 与已知值一致；mtime 未知时保守返回 false）
 * @param {string} id 模型绝对路径
 * @returns {boolean}
 */
export function hasValidCachedHash(id) {
  const info = warmup.knownInfo.get(id)
  const meta = getModelMeta(id)
  return Boolean(
    meta?.hash &&
    info &&
    Number.isFinite(info.mtimeMs) &&
    meta.hashMtime === info.mtimeMs,
  )
}

/**
 * 获取模型快指纹（OP-C 两阶段查重的阶段一，meta 缓存 + 按需计算）：
 * quickHash 且 quickHashMtime 与当前 stat 一致 → 缓存命中零读盘；否则计算
 * （头尾各 1MB，成本与文件体积无关）并写回元数据——写盘前重读最新元数据，
 * 与 computeAndCacheHash 同一约定。
 * 文件缺失/不可读/计算失败返回 null（调用方保守回退全量判定；指纹成本仅
 * 2MB 读盘，失败不入负缓存——下轮重试代价可忽略）。
 * @param {string} id 模型绝对路径
 * @param {import('node:fs').Stats} [knownStat] 调用方已获取的 stat（省一次 stat）
 * @returns {Promise<string|null>} 64 位十六进制快指纹
 */
export async function ensureQuickFingerprint(id, knownStat) {
  let stat = knownStat
  if (!stat) {
    try {
      stat = await fs.stat(id)
      if (!stat.isFile()) return null
    } catch {
      return null
    }
  } else if (!stat.isFile()) {
    return null
  }
  const meta = getModelMeta(id)
  if (meta?.quickHash && meta.quickHashMtime === stat.mtimeMs) {
    return meta.quickHash
  }
  try {
    const fp = await computeQuickFingerprint(id, stat.size)
    // 写盘前重读最新元数据：指纹计算期间用户可能已并发保存其他字段
    const latest = getModelMeta(id) || {}
    setModelMeta(id, { ...latest, quickHash: fp, quickHashMtime: stat.mtimeMs })
    return fp
  } catch (err) {
    logger.warn(
      `快指纹计算失败（该模型保守回退全量判定）: ${id} ${errorMessage(err)}`,
    )
    return null
  }
}

/**
 * 尺寸组快指纹分组（PERF-CANDIDATE）：
 * `group` 为评估时的组集合引用（身份校验），`members` 为评估时的成员快照，
 * `fps` 为 id → 快指纹（null = 不可读），`buckets` 为指纹 → 成员列表
 * （仅含非空指纹；长度 ≥2 才是真实碰撞候选）。
 * @typedef {object} GroupSweep
 * @property {Set<string>} group 评估时的同尺寸 id 集合
 * @property {string[]} members 评估时的成员快照
 * @property {Map<string, string|null>} fps id → 快指纹
 * @property {Map<string, string[]>} buckets 指纹 → 成员列表
 */

/**
 * 已完成的组指纹分组缓存（size → GroupSweep）。
 * 每个尺寸组在当前库快照内只做一次全组指纹评估：旧实现在候选模式下对
 * 每个出队组员遍历整组并逐个 await ensureQuickFingerprint（每次先 stat），
 * n 个同尺寸文件产生 O(n²) 次磁盘探测；缓存后每组员出队直接查表。
 * 成员集合变化（sizeIndex 增删，members 长度与 group.size 不一致）即重建；
 * 全量快照（requestHashWarmup full）与测试复位时整体清空。
 * @type {Map<number, GroupSweep>}
 */
const groupSweeps = new Map()

/**
 * 在途评估（并发 lane 对同一尺寸组只触发一次全组扫描）。
 * @type {Map<number, {group: Set<string>, members: number,
 *   promise: Promise<GroupSweep>}>}
 */
const groupSweepsInflight = new Map()

/** 组指纹分组累计构建次数（测试观测用：同组成员未变时应只增一次） */
let groupSweepBuilds = 0

/**
 * 构建一次全组指纹分组（调用方保证同一时刻每组只构建一次）。
 * 成员快照同步取得，后续逐个 ensureQuickFingerprint（每个成员一次 stat，
 * 已缓存指纹则零读盘）。
 * @param {Set<string>} group 同尺寸 id 集合
 * @returns {Promise<GroupSweep>} 分组结果
 */
async function buildGroupSweep(group) {
  groupSweepBuilds += 1
  const members = [...group]
  /** @type {Map<string, string|null>} */
  const fps = new Map()
  /** @type {Map<string, string[]>} */
  const buckets = new Map()
  for (const memberId of members) {
    const fp = await ensureQuickFingerprint(memberId)
    fps.set(memberId, fp)
    if (!fp) continue
    let bucket = buckets.get(fp)
    if (!bucket) {
      bucket = []
      buckets.set(fp, bucket)
    }
    bucket.push(memberId)
  }
  return { group, members, fps, buckets }
}

/**
 * 取尺寸组的快指纹分组（每个组在成员集合未变时只评估一次）。
 * 校验只比较组集合身份与成员数：成员增删（sizeIndex 变化）即重建；
 * 成员替换但数量不变的极端情形由出队项的 `refreshGroupSweepMember` 刷新
 * 自身指纹（残留的已移除同伴最多造成一次多余的全量确认，不影响正确性）。
 * @param {number} size 文件字节数
 * @param {Set<string>} group 同尺寸 id 集合（warmup.sizeIndex 的值）
 * @returns {Promise<GroupSweep>} 分组结果
 */
export async function ensureGroupSweep(size, group) {
  const cached = groupSweeps.get(size)
  if (
    cached &&
    cached.group === group &&
    cached.members.length === group.size
  ) {
    return cached
  }
  const inflight = groupSweepsInflight.get(size)
  if (inflight && inflight.group === group && inflight.members === group.size) {
    return inflight.promise
  }
  const promise = buildGroupSweep(group)
    .then((sweep) => {
      groupSweeps.set(size, sweep)
      return sweep
    })
    .finally(() => {
      const current = groupSweepsInflight.get(size)
      if (current && current.promise === promise) {
        groupSweepsInflight.delete(size)
      }
    })
  groupSweepsInflight.set(size, { group, members: group.size, promise })
  return promise
}

/**
 * 以最新 stat 复核并刷新组内某成员的快指纹（文件可能在分组后被改写）：
 * 命中缓存零读盘；指纹变化时就地更新 fps 与分桶，避免整组重新评估。
 * @param {GroupSweep} sweep 组分组
 * @param {string} id 成员 id
 * @param {import('node:fs').Stats} stat 调用方已获取的最新 stat
 * @returns {Promise<string|null>} 最新快指纹（不可读为 null）
 */
export async function refreshGroupSweepMember(sweep, id, stat) {
  const prev = sweep.fps.get(id)
  const fp = await ensureQuickFingerprint(id, stat)
  if (fp === prev) return fp
  if (prev) {
    const bucket = sweep.buckets.get(prev)
    if (bucket) {
      const index = bucket.indexOf(id)
      if (index >= 0) bucket.splice(index, 1)
      if (bucket.length === 0) sweep.buckets.delete(prev)
    }
  }
  sweep.fps.set(id, fp)
  if (fp) {
    let bucket = sweep.buckets.get(fp)
    if (!bucket) {
      bucket = []
      sweep.buckets.set(fp, bucket)
    }
    if (!bucket.includes(id)) bucket.push(id)
  }
  return fp
}

/** 清空尺寸组指纹分组缓存（全量快照重建体积索引/测试复位时调用） */
export function clearGroupSweeps() {
  groupSweeps.clear()
  groupSweepsInflight.clear()
  groupSweepBuilds = 0
}

/**
 * 组指纹分组的累计构建次数（仅供单元测试观测；生产代码严禁依赖）。
 * @returns {number}
 */
export function getGroupSweepBuildsForTests() {
  return groupSweepBuilds
}

/**
 * 某体积分组出现 ≥2 个文件时，把组内尚未计算/缓存无效的模型一并入队。
 * 候选预筛的关键闭环：先前因体积唯一而跳过的模型，在后续扫描/局部扫描
 * 发现同尺寸文件时必须被补算，否则重复检测会漏掉「先出现的那一份」。
 * @param {number} size 文件字节数
 * @param {string|undefined} excludeId 当前正在处理的 id（避免重复入队自身）
 * @returns {boolean} 是否有新任务入队
 */
export function enqueueCollisionPeers(size, excludeId = undefined) {
  const ids = warmup.sizeIndex.get(size)
  if (!ids || ids.size < 2) return false
  let added = false
  for (const id of ids) {
    if (id === excludeId) continue
    if (warmup.queued.has(id) || warmup.inflight.has(id)) continue
    if (hasValidCachedHash(id)) continue
    // OPT-6：同版本近期失败的模型不重复入队（drain 侧实时 stat 复核兜底）
    if (isHashFailSuppressed(id, warmup.knownInfo.get(id)?.mtimeMs ?? null))
      continue
    if (pushQueue(id, false, 'candidates')) added = true
  }
  return added
}
