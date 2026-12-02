import { describe, it, expect } from 'vitest'

/**
 * src/shared 双端共享常量契约（A-12）：
 * 这些纯数据模块同时被主进程（校验/默认值）与渲染层（展示选项/初始 state）
 * 导入，本测试锁定其内部一致性，并验证主进程扫描器确实引用同一份扩展名集合，
 * 防止未来「改了一处忘改另一处」。
 */
import {
  MODEL_EXTENSIONS,
  MODEL_EXTENSION_NAMES,
  MODEL_EXTENSION_SET,
} from '../src/shared/model-extensions'
import {
  SUB_CATEGORY_DEFS,
  LORA_TAG_DEFS,
  CHECKPOINT_TAG_DEFS,
  ALL_CATEGORY_KEYS,
  BASE_FAMILIES,
  normalizeBaseModel,
  isBaseFamilyKey,
} from '../src/shared/model-categories'
import {
  SORT_OPTION_DEFS,
  SORT_BY_KEYS,
  CARD_SIZE_DEFS,
  CARD_SIZE_KEYS,
  VIEW_MODE_DEFS,
  VIEW_MODE_KEYS,
  NSFW_BLUR_DEFS,
  NSFW_BLUR_KEYS,
} from '../src/shared/app-enums'
import {
  BOOTSTRAP_SETTING_KEYS,
  DEFAULT_SETTINGS,
  LIBRARY_SETTING_KEYS,
  SETTINGS_FORM_FIELDS,
} from '../src/shared/defaults'
import { isRelDirInScope, isRelKeyInScope } from '../src/shared/scan-dirs'
// scanner 不依赖 electron（仅 node 内置 + shared），可直接在 node 环境导入
import { MODEL_EXTENSIONS as SCANNER_EXTS } from '../src/main/services/scanner'

describe('shared/model-extensions', () => {
  it('扩展名非空、带点小写、无重复', () => {
    expect(MODEL_EXTENSIONS.length).toBeGreaterThan(0)
    for (const item of MODEL_EXTENSIONS) {
      expect(item.ext).toMatch(/^\.[a-z0-9]+$/)
      expect(typeof item.label).toBe('string')
      expect(item.label.length).toBeGreaterThan(0)
    }
    expect(new Set(MODEL_EXTENSION_NAMES).size).toBe(
      MODEL_EXTENSION_NAMES.length,
    )
  })

  it('names/set 与定义数组一致', () => {
    expect([...MODEL_EXTENSION_SET]).toEqual(MODEL_EXTENSION_NAMES)
  })

  it('主进程扫描器使用同一份扩展名集合（双端同源）', () => {
    expect(SCANNER_EXTS).toBe(MODEL_EXTENSION_SET)
  })
})

describe('shared/model-categories', () => {
  it('三类标签 key 全局唯一且都进入合法集合', () => {
    const all = [...SUB_CATEGORY_DEFS, ...LORA_TAG_DEFS, ...CHECKPOINT_TAG_DEFS]
    const keys = all.map((d) => d.key)
    expect(new Set(keys).size).toBe(keys.length)
    expect([...ALL_CATEGORY_KEYS].sort()).toEqual([...keys].sort())
    for (const d of all) {
      expect(typeof d.label).toBe('string')
      expect(d.color).toMatch(/^#[0-9a-fA-F]{6}$/)
    }
  })

  it('必备标签 key 存在（主进程/渲染层既有行为依赖）', () => {
    for (const key of [
      'embedding',
      'controlnet',
      'upscale',
      'hypernetwork',
      'other',
      'role',
      'style',
      'concept',
      'outfit',
      'background',
      'pose',
      'tool',
      'base',
    ]) {
      expect(ALL_CATEGORY_KEYS.has(key)).toBe(true)
    }
  })
})

describe('shared/model-categories 基底模型家族（F-2）', () => {
  it('家族 key 唯一，normalizeBaseModel 输出恒在家族集合内', () => {
    const keys = BASE_FAMILIES.map((d) => d.key)
    expect(new Set(keys).size).toBe(keys.length)
    for (const sample of [
      'SDXL 1.0',
      'Pony V6',
      'sd_v1-5',
      'Flux.1 D',
      ' неизвестно',
      '',
    ]) {
      const key = normalizeBaseModel(sample)
      if (key) expect(keys).toContain(key)
    }
  })

  it('常见基底写法归一化命中正确家族', () => {
    expect(normalizeBaseModel('SDXL 1.0')).toBe('sdxl')
    expect(normalizeBaseModel('sdxl')).toBe('sdxl')
    expect(normalizeBaseModel('Pony Diffusion V6 XL')).toBe('pony')
    expect(normalizeBaseModel('Illustrious-XL v0.1')).toBe('illustrious')
    expect(normalizeBaseModel('NoobAI XLNAI')).toBe('noobai')
    expect(normalizeBaseModel('Flux.1 Dev')).toBe('flux')
    expect(normalizeBaseModel('SD 3.5')).toBe('sd3')
    expect(normalizeBaseModel('SD 1.5')).toBe('sd15')
    expect(normalizeBaseModel('sd1.5')).toBe('sd15')
    // kohya 风格的版本串（ss_sd_model_name 常见值）
    expect(normalizeBaseModel('sd_v1-5-pruned-emaonly')).toBe('sd15')
  })

  it('空/非字符串返回空串（未知不参与筛选命中），非空未命中归 other', () => {
    expect(normalizeBaseModel('')).toBe('')
    expect(normalizeBaseModel(null)).toBe('')
    expect(normalizeBaseModel(undefined)).toBe('')
    expect(normalizeBaseModel(42)).toBe('')
    expect(normalizeBaseModel('Playground v2')).toBe('other')
    expect(normalizeBaseModel('  ')).toBe('')
  })

  it('isBaseFamilyKey 校验持久化值（智能视图 baseFilter）', () => {
    expect(isBaseFamilyKey('sdxl')).toBe(true)
    expect(isBaseFamilyKey('')).toBe(false)
    expect(isBaseFamilyKey('unknown-family')).toBe(false)
    expect(isBaseFamilyKey(null)).toBe(false)
  })
})

describe('shared/app-enums', () => {
  it('排序 key 集合与展示定义一致，固定语义项标记 directional=false', () => {
    expect([...SORT_BY_KEYS].sort()).toEqual(
      SORT_OPTION_DEFS.map((d) => d.key).sort(),
    )
    const fixed = SORT_OPTION_DEFS.filter((d) => d.directional === false).map(
      (d) => d.key,
    )
    expect(fixed.sort()).toEqual(['favorite', 'rating'])
  })

  it('卡片尺寸 key 集合与展示定义一致', () => {
    expect([...CARD_SIZE_KEYS].sort()).toEqual(
      CARD_SIZE_DEFS.map((d) => d.key).sort(),
    )
  })

  it('视图模式 key 集合与展示定义一致（grid/list）', () => {
    expect([...VIEW_MODE_KEYS].sort()).toEqual(
      VIEW_MODE_DEFS.map((d) => d.key).sort(),
    )
    expect([...VIEW_MODE_KEYS].sort()).toEqual(['grid', 'list'])
  })
})

describe('shared/scan-dirs 子树归属（OP-09）', () => {
  it('空串仅命中根直属，不递归子目录', () => {
    expect(isRelDirInScope('', [''])).toBe(true)
    expect(isRelDirInScope('LoRA', [''])).toBe(false)
  })

  it('非空子树命中自身与后代，边界不误伤同名前缀', () => {
    expect(isRelDirInScope('LoRA', ['LoRA'])).toBe(true)
    expect(isRelDirInScope('LoRA/角色', ['LoRA'])).toBe(true)
    expect(isRelDirInScope('LoRA2', ['LoRA'])).toBe(false)
    expect(isRelDirInScope('', ['LoRA'])).toBe(false)
  })

  it('相对路径键按所在目录判定；dirs 非数组按全覆盖（全量语义）', () => {
    expect(isRelKeyInScope('LoRA/a.safetensors', ['LoRA'])).toBe(true)
    expect(isRelKeyInScope('Other/a.safetensors', ['LoRA'])).toBe(false)
    expect(isRelKeyInScope('a.safetensors', [''])).toBe(true)
    expect(isRelKeyInScope('LoRA/a.safetensors', null)).toBe(true)
  })
})

describe('shared/defaults', () => {
  it('默认设置引用共享扩展名集合的副本，且含全部既有字段', () => {
    expect(DEFAULT_SETTINGS.scanExtensions).toEqual(MODEL_EXTENSION_NAMES)
    const expectedKeys = [
      'modelsFolder',
      'modelsFolders',
      'autoScan',
      'excludeDirs',
      'theme',
      'accentColor',
      'cardSize',
      'viewMode',
      'sortBy',
      'sortAsc',
      'scanExtensions',
      'showSize',
      'showMtime',
      'showParams',
      'civitaiEnabled',
      'nsfwBlur',
      'hideNsfwModels',
      'autoRescan',
      'autoCheckUpdate',
      'hashWarmup',
      'hashWarmupConcurrency',
      'autoBackup',
      'savedViews',
      // F4：自定义全局快捷键（库层，随库设置保存）
      'shortcutOverrides',
      // O6：网络代理（机器级，引导层）
      'proxyMode',
      'proxyUrl',
      // F2：绘画工具目录（机器级，引导层）
      'toolDir',
    ].sort()
    expect(Object.keys(DEFAULT_SETTINGS).sort()).toEqual(expectedKeys)
  })

  it('默认值本身合法（枚举值在共享集合内）', () => {
    expect(SORT_BY_KEYS.has(DEFAULT_SETTINGS.sortBy)).toBe(true)
    expect(CARD_SIZE_KEYS.has(DEFAULT_SETTINGS.cardSize)).toBe(true)
    expect(NSFW_BLUR_KEYS.has(DEFAULT_SETTINGS.nsfwBlur)).toBe(true)
  })

  it('NSFW 模糊样式定义与 key 集合一致（off/blur/heavy）', () => {
    expect(NSFW_BLUR_DEFS.map((d) => d.key)).toEqual(['off', 'blur', 'heavy'])
    expect([...NSFW_BLUR_KEYS].sort()).toEqual(['blur', 'heavy', 'off'])
  })

  it('DEFAULT_SETTINGS 被冻结（防止双端运行期意外改写共享默认值）', () => {
    expect(Object.isFrozen(DEFAULT_SETTINGS)).toBe(true)
  })

  it('库设置键清单 = 默认设置剔除引导字段（新增字段自动纳入）', () => {
    // O6：引导层除库列表外还承载机器级网络代理（不随库迁移）；F2 另含工具目录
    expect([...BOOTSTRAP_SETTING_KEYS].sort()).toEqual([
      'modelsFolder',
      'modelsFolders',
      'proxyMode',
      'proxyUrl',
      'toolDir',
    ])
    const expected = Object.keys(DEFAULT_SETTINGS)
      .filter((key) => !BOOTSTRAP_SETTING_KEYS.includes(key))
      .sort()
    expect([...LIBRARY_SETTING_KEYS].sort()).toEqual(expected)
  })

  it('设置页表单字段均来自可持久化设置键且无重复', () => {
    // 表单可编辑「库层 + 引导层」两类字段：主进程 updateSettings 按
    // BOOTSTRAP_SETTING_KEYS 分层落盘，故两者都属可持久化集合；
    // 未登记的键会「改了但保存不生效」，此断言即拦截该类漂移
    const allowed = new Set([
      ...LIBRARY_SETTING_KEYS,
      ...BOOTSTRAP_SETTING_KEYS,
    ])
    const keys = SETTINGS_FORM_FIELDS.map((field) => field.key)
    expect(new Set(keys).size).toBe(keys.length)
    for (const field of SETTINGS_FORM_FIELDS) {
      expect(allowed.has(field.source || field.key)).toBe(true)
    }
  })

  it('设置页表单覆盖所有「库层布尔/文本/数组/数字」字段（白名单除外）', () => {
    // 这些库字段由其它入口维护，不属于设置页表单
    const excluded = new Set([
      'viewMode',
      'sortAsc',
      'autoCheckUpdate',
      'savedViews',
      // F4：快捷键为对象型设置，由设置页「快捷键」面板的捕获控件维护
      //（点按即保存，不经过表单的批量保存与脏数据保护）
      'shortcutOverrides',
    ])
    const formSources = new Set(
      SETTINGS_FORM_FIELDS.map((field) => field.source || field.key),
    )
    const missing = LIBRARY_SETTING_KEYS.filter(
      (key) => !excluded.has(key) && !formSources.has(key),
    )
    expect(missing).toEqual([])
  })
})
