/**
 * 轻量 i18n 引擎（F5）：零第三方依赖，基于 Vue ref 实现响应式语言切换。
 *
 * - 词典：`zh-CN.js` / `en-US.js`，嵌套对象按界面区域组织，叶子节点为文案；
 * - 占位符：`{name}` 形式，经 `params` 插值（缺失值保持原样）；
 * - 回退：当前语言缺失 → 默认语言（zh-CN） → 返回 key 本身；
 * - 切换：`setLocale()` 更新响应式 locale 并同步 `<html lang>`；模板与
 *   计算属性内调用 `t()` 时读取 locale.value，切换语言后自动重渲染。
 */
import { ref } from 'vue'
import { ZH_CN } from './zh-CN'
import { EN_US } from './en-US'

export const SUPPORTED_LOCALES = Object.freeze(['zh-CN', 'en-US'])
export const DEFAULT_LOCALE = 'zh-CN'

/** @type {Record<string, Record<string, any>>} */
const DICTIONARIES = Object.freeze({ 'zh-CN': ZH_CN, 'en-US': EN_US })

/** 当前界面语言（响应式；变更请经 setLocale 以同步 <html lang>） */
export const locale = ref(DEFAULT_LOCALE)

/**
 * 规范化语言代码：仅接受受支持的语言，其余回退默认语言。
 * @param {unknown} raw 原始语言值
 * @returns {string} 规范化后的语言代码
 */
export function normalizeLocale(raw) {
  return typeof raw === 'string' && SUPPORTED_LOCALES.includes(raw)
    ? raw
    : DEFAULT_LOCALE
}

/**
 * 按点路径读取词典条目。
 * @param {Record<string, any>} dictionary 词典对象
 * @param {string} key 点分隔键（如 settings.title）
 * @returns {string | undefined} 命中返回文案，否则 undefined
 */
function lookup(dictionary, key) {
  /** @type {any} */
  let node = dictionary
  for (const part of key.split('.')) {
    if (node == null || typeof node !== 'object') return undefined
    node = node[part]
  }
  return typeof node === 'string' ? node : undefined
}

/**
 * 占位符插值：`{name}` 替换为 params.name，缺失值保持原样。
 * @param {string} template 文案模板
 * @param {Record<string, any> | undefined} params 插值参数
 * @returns {string} 插值结果
 */
function interpolate(template, params) {
  if (!params) return template
  return template.replace(/\{(\w+)\}/g, (match, name) => {
    const value = params[name]
    return value === undefined || value === null ? match : String(value)
  })
}

/**
 * 翻译文案：当前语言缺失时回退默认语言，再缺失返回 key 本身。
 * 在模板/计算属性中调用会读取响应式 locale，切换语言后自动更新。
 * @param {string} key 点分隔的文案键
 * @param {Record<string, any>} [params] 占位符参数
 * @returns {string} 当前语言文案
 */
export function t(key, params) {
  const current = DICTIONARIES[locale.value] ?? {}
  const fallback = DICTIONARIES[DEFAULT_LOCALE] ?? {}
  const message = lookup(current, key) ?? lookup(fallback, key) ?? key
  return interpolate(message, params)
}

/**
 * 切换界面语言（非法值回退默认语言），并同步 `<html lang>`。
 * @param {unknown} next 目标语言代码
 * @returns {string} 实际生效的语言代码
 */
export function setLocale(next) {
  const resolved = normalizeLocale(next)
  locale.value = resolved
  if (typeof document !== 'undefined' && document.documentElement) {
    document.documentElement.lang = resolved
  }
  return resolved
}

/**
 * 当前语言代码（非响应式读取）。
 * @returns {string} 语言代码
 */
export function getLocale() {
  return locale.value
}

/**
 * 组件内组合入口：返回响应式 locale 与翻译函数。
 * @returns {{ locale: import('vue').Ref<string>, t: typeof t }}
 */
export function useI18n() {
  return { locale, t }
}
