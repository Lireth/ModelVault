import { MODEL_EXTENSION_SET } from '../../shared/model-extensions'
import {
  AUTO_WARMUP_CONCURRENCY,
  CARD_SIZE_KEYS,
  HASH_WARMUP_KEYS,
  MAX_LIBRARY_PATH_LENGTH,
  MAX_PROXY_URL_LEN,
  MAX_SAVED_VIEW_NAME,
  MAX_SAVED_VIEWS,
  MAX_TAG_LEN,
  MAX_VIEW_TAG_FILTERS,
  MAX_WARMUP_CONCURRENCY,
  NSFW_BLUR_KEYS,
  PROXY_MODE_KEYS,
  SORT_BY_KEYS,
  VIEW_MODE_KEYS,
} from '../../shared/app-enums'
import { DEFAULT_SETTINGS, LIBRARY_SETTING_KEYS } from '../../shared/defaults'
import { normalizeShortcutOverrides } from '../../shared/shortcuts'

/**
 * 应用设置的纯规范化层（自 store-settings.js 拆出，无模块状态）：
 * 默认值构造、旧版字段迁移、类型/枚举/长度收口。主进程加载/保存与备份
 * 恢复均经此入口，保证磁盘、内存与导入数据遵循同一套规则。
 */

/** 应用设置允许的主题取值（system 由渲染层解析为有效亮/暗后应用） */
const VALID_THEMES = new Set(['dark', 'light', 'system'])

/** 强调色取值：预设 key（短字符串，渲染层解析未知值回退默认）或 #rrggbb 自定义色 */
const ACCENT_COLOR_RE = /^#[0-9a-fA-F]{6}$/

/**
 * 手动代理地址（O6）：仅接受带协议的绝对地址（http/https/socks5），
 * 不做可达性探测——代理服务可能稍后才启动，连不上由请求失败路径兜底。
 */
const PROXY_URL_RE = /^(https?|socks5):\/\/\S+$/

/**
 * 规范化强调色：预设 key（≤20 字符）或自定义 hex，其余回退默认
 * @param {unknown} raw 设置原文
 */
function normalizeAccentColor(raw) {
  if (typeof raw !== 'string') return DEFAULT_SETTINGS.accentColor
  const v = raw.trim()
  if (ACCENT_COLOR_RE.test(v)) return v.toLowerCase()
  if (v && v.length <= 20 && !v.includes('#')) return v
  return DEFAULT_SETTINGS.accentColor
}

/** 默认应用设置（A-12 单一来源：src/shared/defaults.js；返回可变副本） */
function defaultSettings() {
  return {
    ...DEFAULT_SETTINGS,
    scanExtensions: [...DEFAULT_SETTINGS.scanExtensions],
    savedViews: [...DEFAULT_SETTINGS.savedViews],
  }
}

/** 默认引导设置（O6 起含机器级网络代理配置；F2 起含绘画工具目录） */
export function defaultBootstrapSettings() {
  return {
    modelsFolder: '',
    modelsFolders: [],
    proxyMode: DEFAULT_SETTINGS.proxyMode,
    proxyUrl: DEFAULT_SETTINGS.proxyUrl,
    toolDir: DEFAULT_SETTINGS.toolDir,
  }
}

/**
 * 默认库设置（默认设置剔除引导字段，数组字段取独立副本）：
 * 字段清单来自 shared/defaults.LIBRARY_SETTING_KEYS，新增设置项无需在此
 * 复制一份，避免「DEFAULT_SETTINGS 加了、库层默认值漏加」的静默丢失。
 */
export function defaultLibrarySettings() {
  const base = defaultSettings()
  /** @type {Record<string, any>} */
  const out = {}
  for (const key of LIBRARY_SETTING_KEYS) {
    const value = /** @type {Record<string, any>} */ (base)[key]
    out[key] = Array.isArray(value) ? [...value] : value
  }
  return out
}

/**
 * 规范化扩展名列表：仅接受已知扩展名并去重；为空时回退到全部
 * @param {unknown} raw 原始扩展名数组
 */
function normalizeExtensions(raw) {
  const list = Array.isArray(raw)
    ? raw
        .filter((e) => typeof e === 'string')
        .map((e) => e.trim().toLowerCase())
        .filter((e) => MODEL_EXTENSION_SET.has(e))
    : []
  const unique = [...new Set(list)]
  return unique.length > 0 ? unique : [...MODEL_EXTENSION_SET]
}

/**
 * 规范化哈希预热并发数（OPT-3/OP-B）：合法全集 = {0 自动} ∪ [1, MAX]，
 * 有限整数收口到该区间（负数/小数向下取整进自动档或手动档），非有限值
 * 回退基准值。并发收益受磁盘随机读限制，更高并发只放大内存与句柄占用。
 * @param {unknown} raw 设置原文
 * @param {number} fallback 非法时的回退值（默认设置或旧值）
 * @returns {number} 自动档哨兵或合法手动档整数
 */
function normalizeHashConcurrency(raw, fallback) {
  const n = Number(raw)
  if (!Number.isFinite(n)) return fallback
  return Math.min(
    MAX_WARMUP_CONCURRENCY,
    Math.max(AUTO_WARMUP_CONCURRENCY, Math.floor(n)),
  )
}

/**
 * 规范化视图标签筛选（FEAT-01）：
 * - 新数据为 tagFilters 数组；旧数据可能是单个 tagFilter 字符串；
 * - 逐项 trim/截断/去重，最多 MAX_VIEW_TAG_FILTERS 个。
 * @param {unknown} raw tagFilters 数组或旧 tagFilter 字符串
 * @returns {string[]}
 */
function normalizeViewTagFilters(raw) {
  const list = Array.isArray(raw)
    ? raw
    : typeof raw === 'string' && raw
      ? [raw]
      : []
  /** @type {string[]} */
  const out = []
  for (const item of list) {
    if (typeof item !== 'string') continue
    const tag = item.trim().slice(0, MAX_TAG_LEN)
    if (!tag || out.includes(tag)) continue
    out.push(tag)
    if (out.length >= MAX_VIEW_TAG_FILTERS) break
  }
  return out
}

/**
 * 规范化智能视图列表（组合筛选收藏）：
 * 逐字段类型/长度校验（typeFilter/subFilter 不做枚举校验——非法值在渲染层
 * 仅表现为空筛选结果，无害；枚举单一来源在渲染层侧），id 去重，上限
 * MAX_SAVED_VIEWS 个。
 * @param {unknown} raw 原始视图数组
 * @returns {object[]}
 */
function normalizeSavedViews(raw) {
  if (!Array.isArray(raw)) return []
  const seen = new Set()
  const out = []
  for (const v of raw) {
    if (!v || typeof v !== 'object') continue
    const id = typeof v.id === 'string' ? v.id.trim() : ''
    const name = typeof v.name === 'string' ? v.name.trim() : ''
    if (
      !id ||
      id.length > 40 ||
      !name ||
      name.length > MAX_SAVED_VIEW_NAME ||
      seen.has(id)
    )
      continue
    seen.add(id)
    out.push({
      id,
      name,
      search: typeof v.search === 'string' ? v.search.slice(0, 100) : '',
      typeFilter:
        typeof v.typeFilter === 'string' ? v.typeFilter.slice(0, 20) : 'all',
      subFilter:
        typeof v.subFilter === 'string' ? v.subFilter.slice(0, 50) : '',
      // 基底模型家族筛选（F-2）：旧视图缺省时为 ''（全部）
      baseFilter:
        typeof v.baseFilter === 'string' ? v.baseFilter.slice(0, 20) : '',
      // 自由标签筛选（F-5/FEAT-01）：新字段为数组；旧视图单字符串迁移
      tagFilters: normalizeViewTagFilters(v.tagFilters ?? v.tagFilter),
      showFavoritesOnly: v.showFavoritesOnly === true,
      // 重复模型筛选（FEAT-1）：旧视图缺省该字段时为 false
      showDuplicatesOnly: v.showDuplicatesOnly === true,
      // 疑似损坏筛选（FEAT-01）：旧视图缺省该字段时为 false
      showSuspectOnly: v.showSuspectOnly === true,
      sortBy: SORT_BY_KEYS.has(v.sortBy) ? v.sortBy : 'name',
      sortAsc: typeof v.sortAsc === 'boolean' ? v.sortAsc : true,
    })
    if (out.length >= MAX_SAVED_VIEWS) break
  }
  return out
}

/**
 * 规范化 NSFW 模糊样式（off/blur/heavy）：
 * - 旧版布尔值迁移：true → blur（原「开启模糊」），false → off（原「关闭」）；
 * - 枚举字符串校验，非法值回退基准值（默认「模糊」）。
 * @param {unknown} raw 设置原文
 * @param {string} fallback 非法时的回退值（默认设置或旧值）
 * @returns {string} off / blur / heavy
 */
function normalizeNsfwBlur(raw, fallback) {
  if (raw === true) return 'blur'
  if (raw === false) return 'off'
  return typeof raw === 'string' && NSFW_BLUR_KEYS.has(raw) ? raw : fallback
}

/**
 * 规范化多根目录库列表（E7）：当前激活根（modelsFolder）恒保留在首位，
 * 其余条目按传入顺序追加；大小写不敏感去重；非法条目（非字符串/超长/空）剔除。
 * @param {unknown} rawFolders 原始库列表
 * @param {unknown} modelsFolder 激活库
 * @returns {string[]}
 */
function normalizeModelsFolders(rawFolders, modelsFolder) {
  const primary = typeof modelsFolder === 'string' ? modelsFolder.trim() : ''
  // 长度上限与 settings:update 的 payload schema 同源（MAX_LIBRARY_PATH_LENGTH，
  // #165）：此前过滤 500 而 schema 放行 1000，深层库路径保存后从白名单
  // 静默消失，后续其扫描/局部扫描被 isRegisteredLibrary 拒绝
  const list = Array.isArray(rawFolders)
    ? rawFolders.filter(
        (f) =>
          typeof f === 'string' &&
          f.trim() &&
          f.trim().length <= MAX_LIBRARY_PATH_LENGTH,
      )
    : []
  const result = []
  const seen = new Set()
  for (const f of [primary, ...list]) {
    const trimmed = typeof f === 'string' ? f.trim() : ''
    if (!trimmed) continue
    const key = trimmed.toLowerCase()
    if (seen.has(key)) continue
    seen.add(key)
    result.push(trimmed)
    if (result.length >= 20) break
  }
  return result
}

/**
 * 规范化手动代理地址（O6）：空串表示未配置（合法形态）；非 http(s)/socks5
 * 协议、超长或含空白的值一律回退空串（避免把非法规则交给 setProxy）。
 * @param {unknown} raw 设置原文
 * @returns {string} 合法代理地址或空串
 */
function normalizeProxyUrl(raw) {
  if (typeof raw !== 'string') return DEFAULT_SETTINGS.proxyUrl
  const value = raw.trim()
  if (!value) return ''
  if (value.length > MAX_PROXY_URL_LEN) return ''
  return PROXY_URL_RE.test(value) ? value : ''
}

/**
 * 规范化引导字段：modelsFolder / modelsFolders + 机器级网络代理（O6）
 * @param {any} raw 原始设置对象（不可信输入）
 */
export function normalizeBootstrapSettings(raw) {
  return {
    // trim 与长度上限（#165）：settings:update 候选与库列表比对均用 trim
    // 后值——原样保留时 `"D:\\models "` 可写入，但小写全等匹配失败，
    // 激活库自身被排除在白名单外；超长输入与 modelsFolders 过滤同口径丢弃
    modelsFolder:
      typeof raw?.modelsFolder === 'string' &&
      raw.modelsFolder.trim() &&
      raw.modelsFolder.trim().length <= MAX_LIBRARY_PATH_LENGTH
        ? raw.modelsFolder.trim()
        : '',
    // 多根目录库列表（E7）：与 modelsFolder 取并集（当前根恒在列，防误删激活库），
    // Windows 大小写不敏感去重，上限 20 个
    modelsFolders: normalizeModelsFolders(
      raw?.modelsFolders,
      raw?.modelsFolder,
    ),
    // O6：代理模式枚举收口（非法值回退跟随系统），地址仅在 manual 下有意义
    //（其余模式保留原值，便于用户切回 manual 时不必重填）
    proxyMode: PROXY_MODE_KEYS.has(raw?.proxyMode)
      ? raw.proxyMode
      : DEFAULT_SETTINGS.proxyMode,
    proxyUrl: normalizeProxyUrl(raw?.proxyUrl),
    // F2：绘画工具目录只做 trim + 长度收口（不校验存在性——工具目录可能
    // 暂时离线/在移动硬盘上，发送时会给出明确错误）
    toolDir:
      typeof raw?.toolDir === 'string' &&
      raw.toolDir.trim().length <= MAX_LIBRARY_PATH_LENGTH
        ? raw.toolDir.trim()
        : '',
  }
}

/**
 * 规范化库字段：仅接受已知字段并校验类型（引导字段一律剔除，恢复/导入安全）
 * @param {any} raw 原始设置对象（不可信输入）
 */
export function normalizeLibrarySettings(raw) {
  const base = defaultLibrarySettings()
  if (!raw || typeof raw !== 'object') return base
  const excludeDirs = Array.isArray(raw.excludeDirs)
    ? [
        ...new Set(
          /** @type {any[]} */ (raw.excludeDirs)
            .filter((d) => typeof d === 'string')
            // 统一小写：scanner 以小写目录名匹配（Windows 不区分大小写），去重亦随之不区分大小写
            .map((d) => d.trim().toLowerCase())
            .filter((d) => d && d.length <= 100),
        ),
      ].slice(0, 100)
    : base.excludeDirs
  return {
    autoScan: typeof raw.autoScan === 'boolean' ? raw.autoScan : base.autoScan,
    excludeDirs,
    theme: VALID_THEMES.has(raw.theme) ? raw.theme : base.theme,
    accentColor: normalizeAccentColor(raw.accentColor),
    cardSize: CARD_SIZE_KEYS.has(raw.cardSize) ? raw.cardSize : base.cardSize,
    viewMode: VIEW_MODE_KEYS.has(raw.viewMode) ? raw.viewMode : base.viewMode,
    sortBy: SORT_BY_KEYS.has(raw.sortBy) ? raw.sortBy : base.sortBy,
    sortAsc: typeof raw.sortAsc === 'boolean' ? raw.sortAsc : base.sortAsc,
    scanExtensions: normalizeExtensions(raw.scanExtensions),
    showSize: typeof raw.showSize === 'boolean' ? raw.showSize : base.showSize,
    showMtime:
      typeof raw.showMtime === 'boolean' ? raw.showMtime : base.showMtime,
    showParams:
      typeof raw.showParams === 'boolean' ? raw.showParams : base.showParams,
    civitaiEnabled: raw.civitaiEnabled !== false,
    // NSFW 模糊样式（off/blur/heavy）：旧版为布尔值（true=模糊/false=关闭），
    // 读到布尔时迁移为对应样式；非法值回退默认「模糊」
    nsfwBlur: normalizeNsfwBlur(raw.nsfwBlur, base.nsfwBlur),
    // 隐藏 NSFW 模型开关：缺省视为关闭
    hideNsfwModels: raw.hideNsfwModels === true,
    autoRescan: raw.autoRescan === true,
    // 启动自动检查更新（O-3）：缺省视为开启（与 civitaiEnabled 同款默认真语义）
    autoCheckUpdate: raw.autoCheckUpdate !== false,
    hashWarmup: HASH_WARMUP_KEYS.has(raw.hashWarmup)
      ? raw.hashWarmup
      : base.hashWarmup,
    // 哈希预热并发数（OPT-3）：非法/越界回退基准值（默认 1，串行）
    hashWarmupConcurrency: normalizeHashConcurrency(
      raw.hashWarmupConcurrency,
      base.hashWarmupConcurrency,
    ),
    // 自动定期元数据备份（OPT-07）：缺省视为开启（默认真语义）
    autoBackup: raw.autoBackup !== false,
    savedViews: normalizeSavedViews(raw.savedViews),
    // 自定义快捷键（F4）：格式/冲突在 shared/shortcuts 收口，非法条目回退默认
    shortcutOverrides: normalizeShortcutOverrides(raw.shortcutOverrides),
  }
}

/**
 * 规范化合并设置（内存统一入口）：库字段 + 引导字段
 * @param {any} raw 原始设置对象（不可信输入）
 */
export function normalizeSettings(raw) {
  return {
    ...normalizeLibrarySettings(raw),
    ...normalizeBootstrapSettings(raw),
  }
}
