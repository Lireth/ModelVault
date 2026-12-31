// @vitest-environment jsdom
import { afterEach, describe, expect, it } from 'vitest'
import { computed } from 'vue'
import {
  DEFAULT_LOCALE,
  SUPPORTED_LOCALES,
  getLocale,
  locale,
  normalizeLocale,
  setLocale,
  t,
  useI18n,
} from '../src/renderer/src/i18n/index.js'
import { ZH_CN } from '../src/renderer/src/i18n/zh-CN.js'
import { EN_US } from '../src/renderer/src/i18n/en-US.js'
import { enumLabel } from '../src/renderer/src/i18n/labels.js'
import {
  DEFAULT_SETTINGS,
  SETTINGS_FORM_FIELDS,
} from '../src/shared/defaults.js'

/**
 * 收集嵌套词典的叶子键（点分隔）与文案。
 * @param {Record<string, any>} dict 词典对象
 * @param {string} [prefix] 键前缀
 * @returns {Record<string, string>} 扁平化键值表
 */
function flatten(dict, prefix = '') {
  /** @type {Record<string, string>} */
  const out = {}
  for (const [key, value] of Object.entries(dict)) {
    const path = prefix ? `${prefix}.${key}` : key
    if (typeof value === 'string') {
      out[path] = value
    } else if (value && typeof value === 'object') {
      Object.assign(out, flatten(value, path))
    }
  }
  return out
}

/**
 * 提取文案中的占位符名称集合（排序后便于比较）。
 * @param {string} text 文案
 * @returns {string[]} 占位符名列表
 */
function placeholders(text) {
  return [...text.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort()
}

afterEach(() => {
  // 每个用例后恢复默认语言，避免跨用例污染全局响应式状态与 <html lang>
  setLocale(DEFAULT_LOCALE)
})

describe('i18n 引擎', () => {
  it('默认语言为简体中文，文案与键路径读取正确', () => {
    expect(getLocale()).toBe('zh-CN')
    expect(locale.value).toBe('zh-CN')
    expect(t('settings.title')).toBe('设置')
    expect(t('sidebar.roots.heading')).toBe('模型库')
  })

  it('切换为 English 后返回英文文案并同步 html lang', () => {
    expect(setLocale('en-US')).toBe('en-US')
    expect(getLocale()).toBe('en-US')
    expect(document.documentElement.lang).toBe('en-US')
    expect(t('settings.title')).toBe('Settings')
    expect(t('toolbar.resultCount', { count: 3 })).toBe('Models: 3')
    setLocale('zh-CN')
    expect(document.documentElement.lang).toBe('zh-CN')
    expect(t('toolbar.resultCount', { count: 3 })).toBe('共 3 个模型')
  })

  it('占位符插值：缺失参数保留原占位符，多余参数忽略', () => {
    expect(t('sidebar.folderStat', { count: 12 })).toBe('12 个模型 · {secs}s')
    expect(t('sidebar.folderStat', { count: 1, secs: '0.3' })).toBe(
      '1 个模型 · 0.3s',
    )
    expect(t('common.save', { unused: 'x' })).toBe('保存')
    expect(t('sidebar.folderStat', { count: 0, secs: null })).toBe(
      '0 个模型 · {secs}s',
    )
  })

  it('未知键与非法语言回退', () => {
    expect(t('missing.key')).toBe('missing.key')
    expect(t('settings')).toBe('settings')
    expect(normalizeLocale('fr-FR')).toBe('zh-CN')
    expect(normalizeLocale(undefined)).toBe('zh-CN')
    expect(normalizeLocale(123)).toBe('zh-CN')
    expect(setLocale('en')).toBe('zh-CN')
    expect(getLocale()).toBe('zh-CN')
  })

  it('t() 读取响应式 locale：切换语言触发 computed 重新求值', () => {
    const title = computed(() => t('settings.title'))
    expect(title.value).toBe('设置')
    setLocale('en-US')
    expect(title.value).toBe('Settings')
    setLocale('zh-CN')
    expect(title.value).toBe('设置')
  })

  it('useI18n 暴露共享 locale 与翻译函数', () => {
    const { locale: loc, t: translate } = useI18n()
    expect(loc).toBe(locale)
    expect(translate('common.cancel')).toBe('取消')
    setLocale('en-US')
    expect(translate('common.cancel')).toBe('Cancel')
  })
})

describe('词典完整性', () => {
  const zh = flatten(ZH_CN)
  const en = flatten(EN_US)

  it('支持语言列表仅含中英两种且顺序稳定', () => {
    expect(SUPPORTED_LOCALES).toEqual(['zh-CN', 'en-US'])
    expect(DEFAULT_LOCALE).toBe('zh-CN')
  })

  it('zh-CN 与 en-US 键集合完全一致且文案非空', () => {
    expect(Object.keys(en).sort()).toEqual(Object.keys(zh).sort())
    for (const [key, text] of Object.entries(zh)) {
      expect(text.trim(), `zh ${key}`).not.toBe('')
    }
    for (const [key, text] of Object.entries(en)) {
      expect(text.trim(), `en ${key}`).not.toBe('')
    }
  })

  it('每个键的中英文占位符集合一致', () => {
    for (const key of Object.keys(zh)) {
      expect(placeholders(zh[key]), `placeholders of ${key}`).toEqual(
        placeholders(en[key]),
      )
    }
  })

  it('en-US 不得残留中文字符（语言名称等专有名词除外）', () => {
    for (const [key, text] of Object.entries(en)) {
      expect(/[\u4e00-\u9fff]/.test(text), `en ${key}: ${text}`).toBe(false)
    }
  })
})

describe('枚举标签翻译', () => {
  it('默认中文与常量原 label 一致，英文返回译文', () => {
    expect(enumLabel('types', 'checkpoint', 'Checkpoint/大模型')).toBe(
      'Checkpoint/大模型',
    )
    expect(enumLabel('sub', 'role', '角色')).toBe('角色')
    expect(enumLabel('sort', 'mtime', '按修改时间')).toBe('按修改时间')
    expect(enumLabel('cardSize', 'normal', '标准')).toBe('标准')
    expect(enumLabel('accent', 'blue', '极光蓝')).toBe('极光蓝')
    setLocale('en-US')
    expect(enumLabel('types', 'checkpoint', 'Checkpoint/大模型')).toBe(
      'Checkpoint',
    )
    expect(enumLabel('sub', 'role', '角色')).toBe('Character')
    expect(enumLabel('sort', 'mtime', '按修改时间')).toBe('Modified time')
    expect(enumLabel('cardSize', 'normal', '标准')).toBe('Standard')
    expect(enumLabel('accent', 'blue', '极光蓝')).toBe('Aurora Blue')
  })

  it('词典缺失时回退常量 label，再回退 key', () => {
    expect(enumLabel('types', 'unknown-key', '原始标签')).toBe('原始标签')
    expect(enumLabel('types', 'unknown-key')).toBe('unknown-key')
    expect(enumLabel('sub', 'anything', '')).toBe('anything')
  })
})

describe('语言设置接线', () => {
  it('默认设置包含 language=zh-CN 且纳入设置表单字段', () => {
    expect(DEFAULT_SETTINGS.language).toBe('zh-CN')
    const field = SETTINGS_FORM_FIELDS.find((f) => f.key === 'language')
    expect(field).toEqual({
      key: 'language',
      kind: 'string',
      fallback: 'zh-CN',
    })
  })
})
