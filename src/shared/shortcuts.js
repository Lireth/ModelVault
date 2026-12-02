/**
 * 可自定义全局快捷键（F4，主/渲染单一来源）：
 *
 * 快捷键此前散落在 useGlobalShortcuts 的键位字面量里，用户无法调整（与浏览器
 * 扩展、输入法或既有习惯冲突时只能适应）。本模块把「动作 → 绑定」抽成注册表：
 * - 渲染层按解析后的绑定派发（useGlobalShortcuts），不再比较字面量键位；
 * - 设置页的按键捕获与主进程规范化共用同一套解析/校验（不接受会破坏打字的
 *   组合，例如裸字母）；
 * - 覆盖项随库设置保存（shortcutOverrides），非法/与其它动作冲突的条目在
 *   规范化阶段被丢弃并回退默认——磁盘上的不可信输入不会让快捷键失效或重叠。
 *
 * 解析结果统一为 {mod, shift, alt, key, text}：
 * - mod 表示 Ctrl 或 Meta（跨平台同义，与派发侧 ctx.mod 一致）；
 * - key 为小写主键（delete/home/end/pageup/pagedown/insert/f1-f12/a-z/0-9）；
 * - text 为规范化展示串（如 `Ctrl+Shift+K`、`Delete`），也是持久化取值。
 */

/**
 * 可自定义动作清单（键为设置存储键）。
 * Esc 不在此列：它是模态栈的逐层退出协议（useEscStack），必须保持全局唯一语义。
 */
export const CUSTOMIZABLE_SHORTCUT_DEFS = Object.freeze([
  {
    key: 'focusSearch',
    label: '聚焦搜索框',
    desc: '在列表或详情中直接跳到搜索框（输入框内同样生效）',
    def: 'Ctrl+F',
  },
  {
    key: 'selectAll',
    label: '全选当前筛选',
    desc: '进入多选并选中当前筛选结果的全部模型',
    def: 'Ctrl+A',
  },
  {
    key: 'toggleFavorite',
    label: '收藏 / 批量收藏',
    desc: '详情打开时收藏当前模型；多选时对选中项批量收藏',
    def: 'Ctrl+D',
  },
  {
    key: 'deleteSelected',
    label: '删除选中',
    desc: '多选时把选中模型移入系统回收站（弹确认层）',
    def: 'Delete',
  },
])

/** 合法主键：字母/数字/F1-F12/编辑与导航键（避免绑定到纯文字符号键） */
const MAIN_KEY_RE =
  /^(?:[a-z0-9]|f(?:[1-9]|1[0-2])|delete|insert|home|end|pageup|pagedown)$/

/** 修饰键别名 → 规范化修饰键名（mod 统一表示 Ctrl/Meta） */
const MODIFIER_ALIASES = /** @type {Record<string, 'mod'|'shift'|'alt'>} */ ({
  ctrl: 'mod',
  control: 'mod',
  cmd: 'mod',
  command: 'mod',
  meta: 'mod',
  shift: 'shift',
  alt: 'alt',
  option: 'alt',
})

/** 展示用键名（单字母/数字由调用方大写，F 系键由规则统一大写） */
const KEY_LABELS = /** @type {Record<string, string>} */ ({
  delete: 'Delete',
  insert: 'Insert',
  home: 'Home',
  end: 'End',
  pageup: 'PageUp',
  pagedown: 'PageDown',
})

/** 单个绑定文本长度上限（与 settings schema 的 max 一致） */
export const MAX_SHORTCUT_TEXT_LEN = 24

/** 键位快照（解析结果） */
/**
 * @typedef {object} ShortcutBinding
 * @property {boolean} mod 是否按住 Ctrl/Meta
 * @property {boolean} shift 是否按住 Shift
 * @property {boolean} alt 是否按住 Alt
 * @property {string} key 小写主键
 * @property {string} text 规范化展示串（持久化取值）
 */

/**
 * 主键展示名：`delete` → `Delete`、`f5` → `F5`、`b` → `B`
 * @param {string} key 小写主键
 * @returns {string}
 */
function keyLabel(key) {
  if (KEY_LABELS[key]) return KEY_LABELS[key]
  return key.toUpperCase()
}

/**
 * 解析绑定文本（不合法返回 null）。
 * 安全约束：裸字母/数字会劫持正常打字，必须带 Ctrl/Meta；
 * 主键限定为字母/数字/功能键/编辑导航键，避免绑定到 `+`、`-` 等符号键。
 * @param {unknown} text 绑定文本（如 `Ctrl+Shift+K`、`Delete`）
 * @returns {ShortcutBinding|null}
 */
export function parseShortcut(text) {
  if (typeof text !== 'string') return null
  const raw = text.trim()
  if (!raw || raw.length > MAX_SHORTCUT_TEXT_LEN) return null
  const parts = raw.split('+').map((part) => part.trim().toLowerCase())
  if (parts.length === 0 || parts.length > 4) return null
  const mainKey = parts.pop() || ''
  if (!MAIN_KEY_RE.test(mainKey)) return null
  let mod = false
  let shift = false
  let alt = false
  for (const part of parts) {
    if (!part) return null
    const normalized = MODIFIER_ALIASES[part]
    if (!normalized) return null
    if (normalized === 'mod') {
      if (mod) return null // 重复修饰键（Ctrl+Control+…）视为非法
      mod = true
    } else if (normalized === 'shift') {
      if (shift) return null
      shift = true
    } else {
      if (alt) return null
      alt = true
    }
  }
  // 裸字母/数字必须带 Ctrl/Meta：Shift/Alt 与字符输入高度重叠，不足以区分
  if (/^[a-z0-9]$/.test(mainKey) && !mod) return null
  const label = keyLabel(mainKey)
  const display = [mod ? 'Ctrl' : '', shift ? 'Shift' : '', alt ? 'Alt' : '']
    .filter(Boolean)
    .concat(label)
    .join('+')
  return { mod, shift, alt, key: mainKey, text: display }
}

/**
 * 读取必中的绑定（actionKey 恒来自本模块的动作常量，索引必存在；
 * 该 cast 仅用于满足 noUncheckedIndexedAccess，运行时零改动）
 * @param {Record<string, ShortcutBinding>} map 绑定表
 * @param {string} actionKey 动作键
 * @returns {ShortcutBinding}
 */
function bindingOf(map, actionKey) {
  return /** @type {ShortcutBinding} */ (map[actionKey])
}

/**
 * 单个动作的默认绑定（解析失败属实现错误，回退空对象不可达）
 * @param {string} actionKey 动作键
 * @returns {ShortcutBinding}
 */
function defaultBinding(actionKey) {
  const def = CUSTOMIZABLE_SHORTCUT_DEFS.find((item) => item.key === actionKey)
  const parsed = parseShortcut(def?.def)
  // def 来自本模块常量，恒可解析；此处兜底只为类型收窄
  return parsed || { mod: false, shift: false, alt: false, key: '', text: '' }
}

/**
 * 解析生效绑定（默认值 + 覆盖项）：用于渲染层派发与设置页展示。
 * 覆盖项非法/与默认冲突的清理由 normalizeShortcutOverrides 负责，本函数只做
 * 解析——单条覆盖非法时该动作回退默认，不影响其它动作。
 * @param {unknown} overrides 覆盖表（settings.shortcutOverrides）
 * @returns {Record<string, ShortcutBinding>}
 */
export function resolveShortcutBindings(overrides) {
  /** @type {Record<string, any>} */
  const raw =
    overrides && typeof overrides === 'object' && !Array.isArray(overrides)
      ? /** @type {Record<string, any>} */ (overrides)
      : {}
  /** @type {Record<string, ShortcutBinding>} */
  const result = {}
  for (const def of CUSTOMIZABLE_SHORTCUT_DEFS) {
    result[def.key] = parseShortcut(raw[def.key]) || defaultBinding(def.key)
  }
  return result
}

/**
 * 规范化覆盖表（不可信输入收口，主进程设置规范化与渲染层共用）：
 * - 非对象/数组视为空；
 * - 单条非法（格式错误、裸字母、超长）丢弃；
 * - 与「其它动作的生效绑定」重复的覆盖丢弃（保留默认，避免两个动作争同一键）；
 * - 与默认相同的条目不持久化（保持配置文件干净）。
 * @param {unknown} raw 原始覆盖表
 * @returns {Record<string, string>} 合法覆盖表（可直接持久化）
 */
export function normalizeShortcutOverrides(raw) {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return {}
  const source = /** @type {Record<string, any>} */ (raw)
  const defaults = resolveShortcutBindings({})
  /** 组合文本 → 占用它的动作键 */
  const used = new Map()
  for (const def of CUSTOMIZABLE_SHORTCUT_DEFS) {
    used.set(bindingOf(defaults, def.key).text, def.key)
  }
  /** @type {Record<string, string>} */
  const out = {}
  for (const def of CUSTOMIZABLE_SHORTCUT_DEFS) {
    const defaultText = bindingOf(defaults, def.key).text
    const parsed = parseShortcut(source[def.key])
    if (!parsed) continue
    if (parsed.text === defaultText) continue
    const owner = used.get(parsed.text)
    if (owner && owner !== def.key) continue
    // 释放该动作原来的默认组合，登记新组合（后续动作不得再占用）
    used.delete(defaultText)
    used.set(parsed.text, def.key)
    out[def.key] = parsed.text
  }
  return out
}

/**
 * 捕获阶段的冲突检测（设置页用）：新组合是否与其它动作的生效绑定重复。
 * @param {unknown} overrides 当前覆盖表
 * @param {string} actionKey 正在修改的动作
 * @param {string} text 新组合文本
 * @returns {{error: string} | {binding: ShortcutBinding}}
 */
export function checkShortcutAssignment(overrides, actionKey, text) {
  const binding = parseShortcut(text)
  if (!binding) {
    return {
      error:
        '无效的快捷键：需含 Ctrl 的组合（如 Ctrl+K）或 Delete/Home 等功能键',
    }
  }
  const bindings = resolveShortcutBindings(overrides)
  for (const def of CUSTOMIZABLE_SHORTCUT_DEFS) {
    if (def.key === actionKey) continue
    if (bindingOf(bindings, def.key).text === binding.text) {
      return { error: `与「${def.label}」冲突（${binding.text}）` }
    }
  }
  return { binding }
}

/**
 * 设置页展示行（当前覆盖 + 是否已改）
 * @param {unknown} overrides 覆盖表
 * @returns {Array<{key: string, label: string, desc: string, binding: ShortcutBinding,
 *   isCustom: boolean, defText: string}>}
 */
export function describeShortcutRows(overrides) {
  const bindings = resolveShortcutBindings(overrides)
  return CUSTOMIZABLE_SHORTCUT_DEFS.map((def) => {
    const binding = bindingOf(bindings, def.key)
    const defText = defaultBinding(def.key).text
    return {
      key: def.key,
      label: def.label,
      desc: def.desc,
      binding,
      isCustom: binding.text !== defText,
      defText,
    }
  })
}
