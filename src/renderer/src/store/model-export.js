import { filteredModels } from './filter'
import { formatParamSummary } from './format'
import {
  state,
  subCategoryInfo,
  typeInfo,
  effectiveFavorite,
  effectiveNsfw,
  effectiveRating,
} from './state'
import { toast } from './toast'
import { errorMessage } from '../../../shared/error-text'

/**
 * 模型清单导出（FN-04）：
 * 把当前筛选/搜索/排序结果导出为 CSV / Markdown / JSON，便于外部整理、
 * 分享与审阅。数据全部来自渲染层已有模型对象，零新增主进程数据源；
 * 文本由本模块生成，主进程仅负责保存对话框与原子落盘（不接受路径入参）。
 */

/** 支持格式（与主进程 IPC 校验保持一致；模块内私有，exportModelList 校验用） */
const EXPORT_FORMATS = ['csv', 'markdown', 'json']

/** 单个导出文本上限（与 schema 的字符上限一致） */
const MAX_CONTENT_CHARS = 16 * 1024 * 1024

/** 换行归一（CSV） */
const CSV_EOL = '\r\n'

/**
 * 导出行的结构化字段（CSV / Markdown / JSON 共用）。
 * @typedef {object} ExportRow
 * @property {string} name
 * @property {string} alias
 * @property {string} type
 * @property {string} typeLabel
 * @property {string} subCategory
 * @property {string} subCategoryLabel
 * @property {string} baseModel
 * @property {number} sizeBytes
 * @property {number} mtimeMs
 * @property {string} mtime
 * @property {number} rating
 * @property {boolean} favorite
 * @property {boolean} nsfw
 * @property {string[]} tags
 * @property {string} triggerWords
 * @property {string} note
 * @property {string} paramsSummary
 * @property {Record<string, any>|null} params
 * @property {string} path
 * @property {string} civitaiUrl
 * @property {number} lastOpenedAt
 * @property {number} openCount
 */

/**
 * 构造导出行的结构化数据（纯函数，便于单测）。
 * @param {any[]} models 模型对象列表
 * @returns {ExportRow[]}
 */
export function buildExportRows(models) {
  return (Array.isArray(models) ? models : []).map((m) => {
    const subLabel = subCategoryInfo(m.subCategory)?.label || ''
    const mtimeMs = Number.isFinite(m.mtimeMs) ? m.mtimeMs : 0
    return {
      name: m.name || '',
      alias: m.alias || '',
      type: m.type || '',
      typeLabel: typeInfo(m.type).label,
      subCategory: m.subCategory || '',
      subCategoryLabel: subLabel,
      baseModel: m.baseModel || m.autoInfo?.baseModel || '',
      sizeBytes: Number.isFinite(m.size) ? m.size : 0,
      mtimeMs,
      mtime: mtimeMs ? new Date(mtimeMs).toISOString() : '',
      rating: effectiveRating(m),
      favorite: effectiveFavorite(m),
      nsfw: effectiveNsfw(m),
      tags: Array.isArray(m.tags) ? m.tags : [],
      triggerWords: m.triggerWords || '',
      note: m.note || '',
      paramsSummary: formatParamSummary(m.params),
      params: m.params || null,
      path: m.id || '',
      civitaiUrl: m.civitaiUrl || '',
      // F3 使用轨迹：仅 JSON 导出保留（CSV/Markdown 列序为既有契约，不扩展）
      lastOpenedAt: Number.isFinite(m.lastOpenedAt) ? m.lastOpenedAt : 0,
      openCount: Number.isInteger(m.openCount) ? m.openCount : 0,
    }
  })
}

/**
 * 公式注入危险起始字符（CSV injection）：= + - @ 以及 Tab/CR。
 * Excel/Sheets 等表格软件会把这类起始内容当公式或 DDE 命令执行，
 * 因此自由文本命中时必须前置单引号使其按文本呈现。
 */
const CSV_FORMULA_PREFIX = /^[=+\-@\t\r]/

/**
 * 合法数值字面量（含正负号、小数与科学计数法）：-1、+5、.5、1.、1e3、
 * -1.25E-3 均命中；空串、'-'、'+'、异常串不命中。数值列命中该规则时
 * 按数值原样输出，避免负数/科学计数法被公式注入中和误伤。
 */
const CSV_NUMERIC = /^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$/

/**
 * 数值列下标（0 基）：5=文件大小(字节)、7=评分。列序是导出契约（表头与
 * 列顺序不得改动），故以固定下标标注；其余列一律按自由文本中和。
 */
const CSV_NUMERIC_COLUMNS = new Set([5, 7])

/**
 * CSV 单元格转义（逗号/引号/换行 + 公式注入中和）。
 * 自由文本命中危险前缀时前置单引号，再按原有规则做引号转义——前缀落在
 * 引号内，不破坏 `""` 转义与 `\r\n` 记录分隔；正常文本逐字节不变。
 * 数值列仅在值为合法数值时原样输出（负数/科学计数法不被误伤），
 * 非数值的异常内容仍按自由文本中和。null/undefined 输出空单元格。
 * @param {any} value 原始值
 * @param {boolean} [numeric] 是否为数值列
 * @returns {string} 转义后的单元格
 */
function csvCell(value, numeric = false) {
  const text = value === null || value === undefined ? '' : String(value)
  const keepNumeric = numeric && text !== '' && CSV_NUMERIC.test(text)
  const safe = !keepNumeric && CSV_FORMULA_PREFIX.test(text) ? `'${text}` : text
  return /[",\r\n]/.test(safe) ? `"${safe.replace(/"/g, '""')}"` : safe
}

/**
 * Markdown 单元格转义（反斜杠/竖线/换行）
 * @param {any} value 原始值
 */
function mdCell(value) {
  const text = value === null || value === undefined ? '' : String(value)
  // CodeQL #12：先转义反斜杠再转义竖线——只转 | 时输入自带的 \ 会
  // 「吞掉」后续转义符（`a\` + `|` → `a\\|` 渲染为字面 \ 加分隔符 |，
  // 造成表格单元格注入）
  return text
    .replace(/\\/g, '\\\\')
    .replace(/\|/g, '\\|')
    .replace(/\r?\n/g, ' ')
}

/**
 * 生成 CSV（Excel 可直接打开；带 BOM 避免中文乱码）。
 * @param {ExportRow[]} rows buildExportRows 的结果
 * @returns {string}
 */
export function buildCsv(rows) {
  const header = [
    '名称',
    '别名',
    '分类',
    '二级分类',
    '基底模型',
    '文件大小(字节)',
    '修改时间',
    '评分',
    '收藏',
    'NSFW',
    '标签',
    '触发词',
    '推荐参数',
    '备注',
    '文件路径',
    'Civitai链接',
  ]
  const lines = [header.map((cell) => csvCell(cell)).join(',')]
  for (const row of rows) {
    lines.push(
      [
        row.name,
        row.alias,
        row.typeLabel,
        row.subCategoryLabel,
        row.baseModel,
        row.sizeBytes,
        row.mtime,
        row.rating,
        row.favorite ? '是' : '否',
        row.nsfw ? '是' : '否',
        row.tags.join(' | '),
        row.triggerWords,
        row.paramsSummary,
        row.note,
        row.path,
        row.civitaiUrl,
      ]
        .map((cell, column) => csvCell(cell, CSV_NUMERIC_COLUMNS.has(column)))
        .join(','),
    )
  }
  return `\uFEFF${lines.join(CSV_EOL)}${CSV_EOL}`
}

/**
 * 生成 Markdown 表格。
 * @param {ExportRow[]} rows
 * @returns {string}
 */
export function buildMarkdown(rows) {
  const header = [
    '名称',
    '别名',
    '分类',
    '基底',
    '大小(字节)',
    '评分',
    '收藏',
    '标签',
    '触发词',
    '推荐参数',
    '备注',
  ]
  const lines = [
    `| ${header.join(' | ')} |`,
    `| ${header.map(() => '---').join(' | ')} |`,
  ]
  for (const row of rows) {
    lines.push(
      `| ${[
        row.name,
        row.alias,
        row.typeLabel,
        row.baseModel,
        row.sizeBytes,
        row.rating,
        row.favorite ? '是' : '否',
        row.tags.join(' / '),
        row.triggerWords,
        row.paramsSummary,
        row.note,
      ]
        .map(mdCell)
        .join(' | ')} |`,
    )
  }
  return `${lines.join('\n')}\n`
}

/**
 * 生成 JSON（保留结构化字段与推荐参数对象）。
 * @param {ExportRow[]} rows
 * @returns {string}
 */
export function buildJson(rows) {
  return `${JSON.stringify(rows, null, 2)}\n`
}

/**
 * 导出当前筛选结果为文件。
 * @param {'csv'|'markdown'|'json'} format 导出格式
 * @returns {Promise<boolean>} 是否成功写出
 */
export async function exportModelList(format) {
  if (!EXPORT_FORMATS.includes(format)) {
    toast('error', '不支持的导出格式')
    return false
  }
  const rows = buildExportRows(filteredModels.value)
  if (rows.length === 0) {
    toast('warn', '当前筛选结果为空，没有可导出的模型')
    return false
  }
  let content
  if (format === 'csv') content = buildCsv(rows)
  else if (format === 'markdown') content = buildMarkdown(rows)
  else content = buildJson(rows)
  if (content.length > MAX_CONTENT_CHARS) {
    toast('error', '导出内容过大，请缩小筛选范围后重试')
    return false
  }
  try {
    const res = await window.api.models.exportModelList({ format, content })
    if (res?.canceled) return false
    if (res?.error) {
      toast('error', res.error)
      return false
    }
    toast('success', `已导出 ${rows.length} 个模型（${format.toUpperCase()}）`)
    return true
  } catch (err) {
    toast('error', `导出模型清单失败: ${errorMessage(err)}`)
    return false
  }
}

/* ---------------- 使用统计导出（O7） ---------------- */

/**
 * 使用轨迹行（O7 统计页导出）：以「打开次数 / 最近打开」为主轴，
 * 供外部留存与清理决策（长期未用模型的取舍依据）。
 * 排序：打开次数降序 → 最近打开时间降序 → 名称，从未打开的自然排在末尾。
 * @param {any[]} models 模型对象列表（统计页口径为全库）
 * @returns {Array<Record<string, any>>}
 */
export function buildUsageRows(models) {
  const rows = (Array.isArray(models) ? models : []).map((m) => {
    const openCount = Number.isInteger(m.openCount) ? m.openCount : 0
    const lastOpenedAt = Number.isFinite(m.lastOpenedAt) ? m.lastOpenedAt : 0
    return {
      name: m.name || '',
      alias: m.alias || '',
      typeLabel: typeInfo(m.type).label,
      sizeBytes: Number.isFinite(m.size) ? m.size : 0,
      rating: effectiveRating(m),
      favorite: effectiveFavorite(m),
      openCount,
      lastOpenedAt,
      lastOpened: lastOpenedAt ? new Date(lastOpenedAt).toISOString() : '',
      neverOpened: lastOpenedAt === 0,
      tags: Array.isArray(m.tags) ? m.tags : [],
      path: m.id || '',
    }
  })
  rows.sort(
    (a, b) =>
      b.openCount - a.openCount ||
      b.lastOpenedAt - a.lastOpenedAt ||
      a.name.localeCompare(b.name),
  )
  return rows
}

/**
 * 生成使用统计 CSV（列序为导出契约；中文 BOM，Excel 可直接打开）
 * @param {Array<Record<string, any>>} rows buildUsageRows 的结果
 * @returns {string}
 */
export function buildUsageCsv(rows) {
  const header = [
    '名称',
    '别名',
    '分类',
    '文件大小(字节)',
    '评分',
    '收藏',
    '打开次数',
    '最近打开',
    '从未打开',
    '标签',
    '文件路径',
  ]
  // 数值列：文件大小(3)、评分(4)、打开次数(6)——避免负数/科学计数法被公式中和
  const numericColumns = new Set([3, 4, 6])
  const lines = [header.map((cell) => csvCell(cell)).join(',')]
  for (const row of rows) {
    lines.push(
      [
        row.name,
        row.alias,
        row.typeLabel,
        row.sizeBytes,
        row.rating,
        row.favorite ? '是' : '否',
        row.openCount,
        row.lastOpened,
        row.neverOpened ? '是' : '否',
        row.tags.join(' | '),
        row.path,
      ]
        .map((cell, column) => csvCell(cell, numericColumns.has(column)))
        .join(','),
    )
  }
  return `\uFEFF${lines.join(CSV_EOL)}${CSV_EOL}`
}

/**
 * 生成使用统计 JSON（保留结构化字段，便于二次分析）
 * @param {Array<Record<string, any>>} rows
 * @returns {string}
 */
export function buildUsageJson(rows) {
  return `${JSON.stringify(rows, null, 2)}\n`
}

/**
 * 导出当前库的使用统计（O7）：统计页全库口径（含隐藏的 NSFW 模型），
 * 与清单导出共用主进程保存对话框通道（kind 区分标题与默认文件名）。
 * @param {'csv'|'json'} format 导出格式
 * @returns {Promise<boolean>} 是否成功写出
 */
export async function exportUsageStats(format) {
  if (format !== 'csv' && format !== 'json') {
    toast('error', '不支持的导出格式')
    return false
  }
  const rows = buildUsageRows(state.models)
  if (rows.length === 0) {
    toast('warn', '当前模型库为空，没有可导出的使用记录')
    return false
  }
  const content = format === 'csv' ? buildUsageCsv(rows) : buildUsageJson(rows)
  if (content.length > MAX_CONTENT_CHARS) {
    toast('error', '导出内容过大，请缩小模型库范围后重试')
    return false
  }
  try {
    const res = await window.api.models.exportModelList({
      format,
      content,
      kind: 'usage',
    })
    if (res?.canceled) return false
    if (res?.error) {
      toast('error', res.error)
      return false
    }
    toast(
      'success',
      `已导出 ${rows.length} 条使用记录（${format.toUpperCase()}）`,
    )
    return true
  } catch (err) {
    toast('error', `导出使用统计失败: ${errorMessage(err)}`)
    return false
  }
}
