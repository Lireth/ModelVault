import { describe, expect, it } from 'vitest'
import {
  CUSTOMIZABLE_SHORTCUT_DEFS,
  checkShortcutAssignment,
  describeShortcutRows,
  MAX_SHORTCUT_TEXT_LEN,
  normalizeShortcutOverrides,
  parseShortcut,
  resolveShortcutBindings,
} from '../src/shared/shortcuts'

/**
 * 全局快捷键注册表测试（F4）：
 * 快捷键会影响每一次按键，解析与规范化必须 fail-closed——非法组合（裸字母、
 * 符号键、重复修饰键、超长）一律不接受，与其它动作重复的组合必须被拒绝或
 * 丢弃（两个动作争同一键会让其中一个永久失效）。
 */

describe('parseShortcut', () => {
  it('默认绑定全部可解析（注册表自身自洽）', () => {
    for (const def of CUSTOMIZABLE_SHORTCUT_DEFS) {
      const parsed = parseShortcut(def.def)
      expect(parsed, `默认绑定 ${def.def} 不可解析`).not.toBeNull()
      expect(parsed?.text).toBe(def.def === 'Delete' ? 'Delete' : parsed?.text)
    }
  })

  it('解析修饰键与主键并规范化展示串', () => {
    expect(parseShortcut('Ctrl+F')).toMatchObject({
      mod: true,
      shift: false,
      alt: false,
      key: 'f',
      text: 'Ctrl+F',
    })
    expect(parseShortcut('ctrl+shift+k')).toMatchObject({
      mod: true,
      shift: true,
      key: 'k',
      text: 'Ctrl+Shift+K',
    })
    expect(parseShortcut('Delete')).toMatchObject({
      mod: false,
      key: 'delete',
      text: 'Delete',
    })
    expect(parseShortcut('Shift+F5')).toMatchObject({
      shift: true,
      key: 'f5',
      text: 'Shift+F5',
    })
    // Cmd/Meta/Control 统一归一化为 Ctrl
    expect(parseShortcut('Meta+K')?.text).toBe('Ctrl+K')
    expect(parseShortcut('Control+K')?.text).toBe('Ctrl+K')
    // 前后空白容忍
    expect(parseShortcut('  Ctrl+K  ')?.text).toBe('Ctrl+K')
  })

  it('拒绝会破坏打字或语义不确定的组合', () => {
    for (const bad of [
      'k', // 裸字母：会劫持输入
      'Shift+K', // 仅 Shift 仍与字符输入重叠
      'Alt+K',
      'Ctrl+', // 缺主键
      'Ctrl+Ctrl+K', // 重复修饰键
      'Escape', // Esc 归属模态栈，不参与自定义
      'Ctrl+Escape',
      'Ctrl+Enter', // 主键白名单外
      'Ctrl+1.5',
      '',
      '   ',
      `Ctrl+${'A'.repeat(MAX_SHORTCUT_TEXT_LEN)}`, // 超长
    ]) {
      expect(parseShortcut(bad), `应拒绝: ${bad}`).toBeNull()
    }
    expect(parseShortcut(null)).toBeNull()
    expect(parseShortcut(42)).toBeNull()
  })
})

describe('resolveShortcutBindings', () => {
  it('无覆盖时返回全部默认绑定', () => {
    const bindings = resolveShortcutBindings(undefined)
    expect(bindings.focusSearch.text).toBe('Ctrl+F')
    expect(bindings.selectAll.text).toBe('Ctrl+A')
    expect(bindings.toggleFavorite.text).toBe('Ctrl+D')
    expect(bindings.deleteSelected.text).toBe('Delete')
  })

  it('合法覆盖生效，非法覆盖回退默认（互不影响）', () => {
    const bindings = resolveShortcutBindings({
      focusSearch: 'Ctrl+K',
      deleteSelected: 'bare-letter', // 非法：该动作回退默认
    })
    expect(bindings.focusSearch.text).toBe('Ctrl+K')
    expect(bindings.deleteSelected.text).toBe('Delete')
  })
})

describe('normalizeShortcutOverrides', () => {
  it('保留合法覆盖、丢弃非法/默认同值/非对象输入', () => {
    expect(normalizeShortcutOverrides({ focusSearch: 'Ctrl+K' })).toEqual({
      focusSearch: 'Ctrl+K',
    })
    // 与默认相同的条目不持久化
    expect(normalizeShortcutOverrides({ focusSearch: 'Ctrl+F' })).toEqual({})
    // 非法输入整体回退空表
    expect(normalizeShortcutOverrides(null)).toEqual({})
    expect(normalizeShortcutOverrides([])).toEqual({})
    expect(normalizeShortcutOverrides({ focusSearch: 42 })).toEqual({})
  })

  it('与其它动作生效绑定重复的覆盖被丢弃（保留默认，避免争同一键）', () => {
    // selectAll 抢 Ctrl+F（focusSearch 的默认绑定）→ 丢弃，selectAll 仍为 Ctrl+A
    const normalized = normalizeShortcutOverrides({ selectAll: 'Ctrl+F' })
    expect(normalized).toEqual({})
    const bindings = resolveShortcutBindings(normalized)
    expect(bindings.selectAll.text).toBe('Ctrl+A')
    expect(bindings.focusSearch.text).toBe('Ctrl+F')
  })

  it('先改写占用者的组合后，原默认组合可被其它动作接管', () => {
    // focusSearch 让出 Ctrl+F 后，selectAll 占用 Ctrl+F 才是合法的
    const normalized = normalizeShortcutOverrides({
      focusSearch: 'Ctrl+K',
      selectAll: 'Ctrl+F',
    })
    expect(normalized).toEqual({ focusSearch: 'Ctrl+K', selectAll: 'Ctrl+F' })
  })
})

describe('checkShortcutAssignment（捕获期校验）', () => {
  it('合法新组合返回解析结果', () => {
    const res = checkShortcutAssignment({}, 'focusSearch', 'Ctrl+K')
    expect('binding' in res && res.binding.text).toBe('Ctrl+K')
  })

  it('与其它动作冲突时返回可读错误', () => {
    const res = checkShortcutAssignment({}, 'selectAll', 'Ctrl+F')
    expect('error' in res && res.error).toContain('聚焦搜索框')
    expect('error' in res && res.error).toContain('Ctrl+F')
  })

  it('非法组合返回格式错误', () => {
    const res = checkShortcutAssignment({}, 'focusSearch', 'k')
    expect('error' in res && res.error).toContain('无效的快捷键')
  })
})

describe('describeShortcutRows', () => {
  it('标记已改动作并给出当前/默认绑定', () => {
    const rows = describeShortcutRows({ deleteSelected: 'Ctrl+Delete' })
    const del = rows.find((row) => row.key === 'deleteSelected')
    expect(del?.binding.text).toBe('Ctrl+Delete')
    expect(del?.isCustom).toBe(true)
    expect(del?.defText).toBe('Delete')
    // 未修改的动作保持默认且不标记
    const focus = rows.find((row) => row.key === 'focusSearch')
    expect(focus?.isCustom).toBe(false)
  })
})
