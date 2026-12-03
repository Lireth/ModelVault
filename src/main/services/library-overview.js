import fs from 'node:fs/promises'
import path from 'node:path'
import logger from '../logger'
import { relativeWithin } from '../utils'
import { getLibraryIndexSignature, readLibraryIndex } from './library-index'
import { getCurrentRoot, getDataFilePath } from './store-paths'
import { parseJsonOffThread } from './json-serializer'
import { getSettings } from './store-settings'
import { errorCode, errorMessage } from '../../shared/error-text'

/**
 * 跨库存储总览（FN-01）：
 *
 * 重复检测（FEAT-1）只在当前激活库内计算，多库用户无法发现同一模型散落在
 * 不同库中的副本。本模块以**只读**方式汇总各库的本地索引（`.modelvault/
 * index.json`，含 size/mtime/hash）或元数据（`store.json`，仅 hash），
 * 按 SHA256 聚合并输出：
 * - 每个库的模型数/已知容量/哈希覆盖；
 * - 跨库重复组（成员来自 ≥2 个库）与可释放空间；
 * - 库内重复组数量（指引到现有「重复」筛选清理）。
 *
 * 安全与一致性约束：
 * - 不获取维护锁、不切换当前根目录、不修改任何文件——可在任意时刻发起；
 * - 索引只是展示缓存，报告明确标注来源与更新时间；执行清理仍须回到对应库，
 *   由现有扫描/删除链路重新校验文件存在性；
 * - 索引缺失时回退 store.json，此时容量未知（size=0），仅统计副本数量。
 */

/** 索引/元数据文件读取上限（防损坏文件一次性占满内存） */
const MAX_SOURCE_BYTES = 64 * 1024 * 1024

/** 索引超过该时长视为较旧，报告中给出提示（毫秒） */
const STALE_INDEX_MS = 7 * 24 * 60 * 60 * 1000

/**
 * 路径归一化键（Windows 大小写不敏感）
 * @param {string} root 模型库根目录
 * @returns {string}
 */
function rootKeyOf(root) {
  return path.resolve(root).toLowerCase()
}

/**
 * 库显示名：目录名；盘符根（D:\）回退完整路径
 * @param {string} root 模型库根目录
 * @returns {string}
 */
function libraryName(root) {
  const base = path.basename(root)
  return base || root
}

/**
 * 归一化并去重库根目录（保持原顺序，Windows 大小写不敏感）。
 * @param {string[]} roots
 * @returns {string[]}
 */
export function normalizeLibraryRoots(roots) {
  const seen = new Set()
  const result = []
  for (const root of roots || []) {
    if (typeof root !== 'string' || !root.trim()) continue
    const key = rootKeyOf(root)
    if (seen.has(key)) continue
    seen.add(key)
    result.push(root)
  }
  return result
}

/**
 * 绝对模型路径 → 库内相对路径（POSIX；不在库内时回退文件名）
 * @param {string} root 模型库根目录
 * @param {string} absPath 模型绝对路径
 * @param {string} [fallbackName] 回退文件名（缺省用 absPath 的 basename）
 * @returns {string}
 */
function relativePathOf(root, absPath, fallbackName) {
  const rel = relativeWithin(absPath, root)
  if (rel) return rel.split(path.sep).join('/')
  return fallbackName || path.basename(absPath)
}

/**
 * 索引记录 → 聚合条目（只保留统计所需字段，控制内存）
 * @param {string} root 模型库根目录
 * @param {any} record 本地索引中的模型记录
 * @returns {OverviewEntry}
 */
function indexEntry(root, record) {
  const name = typeof record.name === 'string' ? record.name : ''
  return {
    absPath: record.id,
    relPath: relativePathOf(root, record.id, name),
    name,
    size: Number.isFinite(record.size) ? record.size : 0,
    hash: typeof record.hash === 'string' ? record.hash : '',
  }
}

/**
 * 元数据键 → 聚合条目（store.json 不含 size，容量按未知处理）
 * @param {string} root 模型库根目录
 * @param {string} relKey 元数据相对键
 * @param {any} meta 元数据条目
 * @returns {OverviewEntry}
 */
function storeEntry(root, relKey, meta) {
  const normalizedKey = String(relKey).split('\\').join('/')
  return {
    absPath: path.join(root, normalizedKey),
    relPath: normalizedKey,
    name: path.basename(normalizedKey),
    size: 0,
    hash: typeof meta?.hash === 'string' ? meta.hash : '',
  }
}

/**
 * 库聚合条目（索引/元数据 → 只保留统计所需字段）
 * @typedef {object} OverviewEntry
 * @property {string} absPath 模型绝对路径
 * @property {string} relPath 库内相对路径（POSIX）
 * @property {string} name 文件名
 * @property {number} size 文件字节数（store.json 来源为 0，容量未知）
 * @property {string} hash SHA256（未知为 ''）
 */

/**
 * 跨库总览报告（buildLibraryOverview 输出 / collectLibraryOverview 返回的 overview）
 * @typedef {object} LibraryOverview
 * @property {number} generatedAt 报告生成时刻
 * @property {{libraries: number, availableLibraries: number, models: number,
 *   knownBytes: number, hashedModels: number, crossGroups: number,
 *   redundantCopies: number, wastedBytes: number, unknownSizeGroups: number}} totals 全局统计
 * @property {Array<{root: string, name: string, exists: boolean, source: string,
 *   savedAt: number, staleIndex: boolean, models: number, sizeKnownModels: number,
 *   totalBytes: number, hashedModels: number, localDuplicateGroups: number}>} libraries 每库统计
 * @property {Array<{hash: string, sizeBytes: number, sizeKnown: boolean, copies: number,
 *   libraries: number, redundantCopies: number, wastedBytes: number,
 *   members: Array<{root: string, rootKey: string, library: string, absPath: string,
 *   relPath: string, name: string, size: number}>}>} crossLibraryGroups 跨库重复组（成员来自 ≥2 库）
 */

/**
 * 重复组成员（库根 + 模型绝对路径 + 库内相对路径 + 大小）
 * absPath 即渲染层模型 id（索引来源为条目 id，元数据来源为库根拼相对键），
 * 供「在库中定位 / 到该库处理」按 id 复核存在性（F16）。
 * @typedef {{root: string, rootKey: string, library: string, absPath: string,
 *   relPath: string, name: string, size: number}} DuplicateMember
 */

/**
 * 读取某库的 store.json（索引缺失时的回退）。
 * @param {string} root 模型库根目录
 * @returns {Promise<{entries: OverviewEntry[], savedAt: number} | null>} 不可读返回 null
 */
async function readStoreEntries(root) {
  const file = getDataFilePath(root)
  try {
    const stat = await fs.stat(file)
    if (!stat.isFile() || stat.size > MAX_SOURCE_BYTES) return null
    const parsed = await parseJsonOffThread(await fs.readFile(file, 'utf-8'))
    const models = parsed?.models
    if (!models || typeof models !== 'object' || Array.isArray(models))
      return null
    const rootLower = rootKeyOf(root)
    // 盘符根（D:\）已自带分隔符，拼接前缀时避免出现双分隔符导致全部误判为越界
    const rootPrefix = rootLower.endsWith(path.sep)
      ? rootLower
      : `${rootLower}${path.sep}`
    const entries = []
    for (const [relKey, meta] of Object.entries(models)) {
      if (!relKey || path.isAbsolute(relKey)) continue
      const abs = path.join(root, relKey)
      const absLower = path.resolve(abs).toLowerCase()
      // 防止畸形/恶意键逃逸到库外（仅展示用途，仍按最小信任处理）
      if (absLower !== rootLower && !absLower.startsWith(rootPrefix)) continue
      entries.push(storeEntry(root, relKey, meta))
    }
    return { entries, savedAt: stat.mtimeMs }
  } catch (err) {
    if (errorCode(err) !== 'ENOENT')
      logger.warn(`跨库总览读取元数据失败（${root}）: ${errorMessage(err)}`)
    return null
  }
}

/**
 * 聚合并输出跨库总览（纯函数，便于单测）。
 * @param {Array<{root: string, name?: string, exists?: boolean, source: string,
 *   savedAt?: number, models: OverviewEntry[]}>} libraries
 * @param {number} [now] 当前时间（测试注入）
 * @returns {LibraryOverview}
 */
export function buildLibraryOverview(libraries, now = Date.now()) {
  const libs = (libraries || []).map((lib) => ({
    root: lib.root,
    key: rootKeyOf(lib.root),
    name: lib.name || libraryName(lib.root),
    exists: lib.exists !== false,
    source: lib.source || 'none',
    savedAt:
      typeof lib.savedAt === 'number' && Number.isFinite(lib.savedAt)
        ? lib.savedAt
        : 0,
    models: Array.isArray(lib.models) ? lib.models.filter(Boolean) : [],
  }))

  // 全库按 hash 聚合；同一库内同一绝对路径只计一次（索引异常时防御）
  /** @type {Map<string, {hash: string, members: DuplicateMember[]}>} */
  const byHash = new Map()
  for (const lib of libs) {
    const seen = new Set()
    for (const model of lib.models) {
      if (!model.hash) continue
      if (seen.has(model.absPath)) continue
      seen.add(model.absPath)
      let group = byHash.get(model.hash)
      if (!group) {
        group = { hash: model.hash, members: [] }
        byHash.set(model.hash, group)
      }
      group.members.push({
        root: lib.root,
        rootKey: lib.key,
        library: lib.name,
        absPath: model.absPath,
        relPath: model.relPath,
        name: model.name,
        size: model.size,
      })
    }
  }

  const groups = []
  for (const group of byHash.values()) {
    if (group.members.length < 2) continue
    const roots = new Set(group.members.map((m) => m.rootKey))
    const size = group.members.find((m) => m.size > 0)?.size || 0
    groups.push({
      hash: group.hash,
      sizeBytes: size,
      sizeKnown: size > 0,
      copies: group.members.length,
      libraries: roots.size,
      redundantCopies: group.members.length - 1,
      wastedBytes: size * (group.members.length - 1),
      members: group.members,
    })
  }

  // 库内重复组（现有「重复」筛选可处理）：按库统计
  const localGroupCount = new Map()
  for (const group of groups) {
    const counts = new Map()
    for (const member of group.members) {
      counts.set(member.rootKey, (counts.get(member.rootKey) || 0) + 1)
    }
    for (const [key, count] of counts) {
      if (count > 1)
        localGroupCount.set(key, (localGroupCount.get(key) || 0) + 1)
    }
  }

  const perLibrary = libs.map((lib) => {
    const models = lib.models.length
    let totalBytes = 0
    let sizeKnownModels = 0
    let hashedModels = 0
    for (const model of lib.models) {
      if (model.size > 0) {
        totalBytes += model.size
        sizeKnownModels += 1
      }
      if (model.hash) hashedModels += 1
    }
    return {
      root: lib.root,
      name: lib.name,
      exists: lib.exists,
      source: lib.source,
      savedAt: lib.savedAt,
      staleIndex:
        lib.source === 'index' &&
        lib.savedAt > 0 &&
        now - lib.savedAt > STALE_INDEX_MS,
      models,
      sizeKnownModels,
      totalBytes,
      hashedModels,
      localDuplicateGroups: localGroupCount.get(lib.key) || 0,
    }
  })
  perLibrary.sort((a, b) => a.name.localeCompare(b.name, 'zh-CN'))

  const crossGroups = groups
    .filter((group) => group.libraries > 1)
    .sort(
      (a, b) =>
        b.wastedBytes - a.wastedBytes ||
        b.copies - a.copies ||
        a.hash.localeCompare(b.hash),
    )

  const redundantCopies = crossGroups.reduce(
    (sum, group) => sum + group.redundantCopies,
    0,
  )
  const wastedBytes = crossGroups.reduce(
    (sum, group) => sum + group.wastedBytes,
    0,
  )
  const unknownSizeGroups = crossGroups.filter(
    (group) => !group.sizeKnown,
  ).length

  return {
    generatedAt: now,
    totals: {
      libraries: perLibrary.length,
      availableLibraries: perLibrary.filter((lib) => lib.source !== 'none')
        .length,
      models: perLibrary.reduce((sum, lib) => sum + lib.models, 0),
      knownBytes: perLibrary.reduce((sum, lib) => sum + lib.totalBytes, 0),
      hashedModels: perLibrary.reduce((sum, lib) => sum + lib.hashedModels, 0),
      crossGroups: crossGroups.length,
      redundantCopies,
      wastedBytes,
      unknownSizeGroups,
    },
    libraries: perLibrary,
    crossLibraryGroups: crossGroups,
  }
}

/**
 * 概览条目缓存（PERF）：跨库总览每次打开都要读各库索引——单库索引可达
 * 数十 MB，逐库整份解析是打开等待的主要成本。这里按「库根 + 来源 + 数据源
 * 签名」缓存投影后的精简条目（只含统计所需字段），签名未变时直接复用，
 * 重复打开不再重复读盘与解析。
 *
 * 失效判据：索引来源用 index.json 的 mtime+size 与增量日志最大批次名
 * （O9 追加日志不改 mtime，必须一并纳入）；元数据来源用 store.json 的
 * mtime+size。缓存对象只读复用（消费方不改写条目）。
 *
 * 容量：按「库根 + 来源」LRU 保留最多 8 组，且总量不超过 6 万条模型条目，
 * 避免多库大索引长期驻留占满内存（条目为精简结构，单条约百余字节）。
 */
const OVERVIEW_CACHE_MAX_SOURCES = 8
const OVERVIEW_CACHE_MAX_MODELS = 60000

/** @type {Map<string, {sig: string, entries: OverviewEntry[], savedAt: number}>} */
const overviewEntryCache = new Map()
/** 缓存内模型条目总数（与 Map 同步维护，用于总量裁剪） */
let overviewCacheModels = 0

/** 缓存键：库根（小写）+ 来源（index/store）
 * @param {string} root 模型库根目录
 * @param {'index'|'store'} source 数据来源
 * @returns {string}
 */
function overviewCacheKey(root, source) {
  return `${String(root).toLowerCase()}\u0000${source}`
}

/**
 * 读取缓存条目（签名一致才命中，命中时刷新 LRU 位置）。
 * @param {string} root 模型库根目录
 * @param {'index'|'store'} source 数据来源
 * @param {string} sig 数据源签名（空串表示不可缓存）
 * @returns {{entries: OverviewEntry[], savedAt: number}|null}
 */
function readOverviewCache(root, source, sig) {
  if (!sig) return null
  const key = overviewCacheKey(root, source)
  const cached = overviewEntryCache.get(key)
  if (!cached || cached.sig !== sig) return null
  overviewEntryCache.delete(key)
  overviewEntryCache.set(key, cached)
  return cached
}

/**
 * 写入缓存条目并按「来源数 + 模型条目总量」双上限淘汰最久未用。
 * @param {string} root 模型库根目录
 * @param {'index'|'store'} source 数据来源
 * @param {string} sig 数据源签名（空串表示不缓存）
 * @param {OverviewEntry[]} entries 精简条目
 * @param {number} savedAt 数据源保存时间
 */
function writeOverviewCache(root, source, sig, entries, savedAt) {
  if (!sig) return
  const key = overviewCacheKey(root, source)
  const existing = overviewEntryCache.get(key)
  if (existing) overviewCacheModels -= existing.entries.length
  overviewEntryCache.delete(key)
  overviewEntryCache.set(key, { sig, entries, savedAt })
  overviewCacheModels += entries.length
  while (
    overviewEntryCache.size > 0 &&
    (overviewEntryCache.size > OVERVIEW_CACHE_MAX_SOURCES ||
      overviewCacheModels > OVERVIEW_CACHE_MAX_MODELS)
  ) {
    const oldestKey = overviewEntryCache.keys().next().value
    const oldest = overviewEntryCache.get(/** @type {string} */ (oldestKey))
    if (oldest) overviewCacheModels -= oldest.entries.length
    overviewEntryCache.delete(/** @type {string} */ (oldestKey))
  }
}

/** 清空概览条目缓存（仅供单元测试隔离使用；生产代码严禁调用） */
export function resetLibraryOverviewCacheForTests() {
  overviewEntryCache.clear()
  overviewCacheModels = 0
}

/** 当前缓存规模（仅供单元测试使用） */
export function getLibraryOverviewCacheStatsForTests() {
  return { sources: overviewEntryCache.size, models: overviewCacheModels }
}

/** store.json 的数据源签名（缺失/不是文件时为空串，表示不缓存）
 * @param {string} root 模型库根目录
 * @returns {Promise<string>}
 */
async function storeSourceSignature(root) {
  try {
    const stat = await fs.stat(getDataFilePath(root))
    return stat.isFile() ? `${stat.mtimeMs}:${stat.size}` : ''
  } catch {
    return ''
  }
}

/**
 * 读取全部库并生成总览报告（IPC 入口）。
 * @returns {Promise<{overview: object, warnings: string[]}>}
 */
export async function collectLibraryOverview() {
  const settings = getSettings()
  const activeRoot = getCurrentRoot()
  const roots = normalizeLibraryRoots([
    ...(Array.isArray(settings.modelsFolders) ? settings.modelsFolders : []),
    ...(activeRoot ? [activeRoot] : []),
  ])
  const warnings = []
  const libraries = []

  // 顺序读取：单个索引可达数十 MB，并行读取会让内存峰值随库数量线性放大。
  // 重复打开的整份解析成本由 overviewEntryCache 承担：签名未变时零读盘复用
  for (const root of roots) {
    const exists = await fs
      .stat(root)
      .then((s) => s.isDirectory())
      .catch(() => false)
    /** @type {OverviewEntry[]} */
    let models = []
    let source = 'none'
    let savedAt = 0

    if (!exists) {
      warnings.push(`库目录不可访问，已跳过统计：${root}`)
    } else {
      const indexSig = await getLibraryIndexSignature(root)
      const indexKey = indexSig
        ? `${indexSig.fileSig.mtimeMs}:${indexSig.fileSig.size}:${indexSig.journal}`
        : ''
      const cachedIndex = readOverviewCache(root, 'index', indexKey)
      if (cachedIndex) {
        models = cachedIndex.entries
        source = 'index'
        savedAt = cachedIndex.savedAt
      } else {
        const index = await readLibraryIndex(root)
        if (index) {
          models = index.models.map((record) => indexEntry(root, record))
          source = 'index'
          savedAt = index.savedAt
          writeOverviewCache(root, 'index', indexKey, models, savedAt)
        } else {
          // 索引缺失：回退元数据（容量未知），同样按 store.json 签名缓存
          const storeSig = await storeSourceSignature(root)
          const cachedStore = readOverviewCache(root, 'store', storeSig)
          if (cachedStore) {
            models = cachedStore.entries
            source = 'store'
            savedAt = cachedStore.savedAt
          } else {
            const store = await readStoreEntries(root)
            if (store) {
              models = store.entries
              source = 'store'
              savedAt = store.savedAt
              writeOverviewCache(root, 'store', storeSig, models, savedAt)
            }
          }
          if (source === 'store') {
            warnings.push(
              `未找到本地索引，已使用元数据统计（容量未知）：${root}`,
            )
          } else {
            warnings.push(`库内缺少本地索引与元数据，无法统计：${root}`)
          }
        }
      }
    }

    libraries.push({
      root,
      name: libraryName(root),
      exists,
      source,
      savedAt,
      models,
    })
  }

  const overview = buildLibraryOverview(libraries)
  const stale = overview.libraries.filter((lib) => lib.staleIndex)
  if (stale.length > 0) {
    warnings.push(
      `以下库的本地索引超过 7 天未更新，结果可能滞后：${stale.map((lib) => lib.name).join('、')}`,
    )
  }
  if (overview.totals.unknownSizeGroups > 0) {
    warnings.push(
      '部分跨库重复组的容量未知（元数据来源不含文件大小），仅统计副本数量',
    )
  }
  if (overview.totals.crossGroups === 0 && roots.length > 0) {
    warnings.push('未发现跨库重复模型；库内重复请使用当前库的「重复」筛选')
  }

  return { overview, warnings }
}
