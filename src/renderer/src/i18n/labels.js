/**
 * 枚举标签翻译辅助（F5）：
 * 共享常量（app-enums / model-categories / accents）保留原中文 label 作为
 * 展示兜底与业务键来源；界面展示经本助手按 `labels.<group>.<key>` 查词典，
 * 未命中时回退常量自带 label。默认语言（zh-CN）结果与原 label 逐字一致。
 */
import { t } from './index'

/**
 * 翻译枚举项 label。
 * @param {'types'|'sub'|'base'|'sort'|'cardSize'|'accent'} group 词典分组
 * @param {string} key 枚举 key
 * @param {string} [fallback] 常量原始 label（词典缺失时回退）
 * @returns {string} 当前语言的展示文案
 */
export function enumLabel(group, key, fallback) {
  const path = `labels.${group}.${key}`
  const translated = t(path)
  if (translated !== path) return translated
  return fallback || key
}
