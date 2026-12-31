import { computed } from 'vue'
import {
  effectiveFavorite,
  effectiveNsfw,
  effectiveRating,
  formatDate,
  formatParamSummary,
  formatSize,
  state,
  subCategoryInfo,
  typeInfo,
} from '../store/appStore'

/**
 * 紧凑列表可视行视图模型（O8 自 VirtualModelList.vue 抽出）：
 * 每行展示所需的名称/分类/大小/日期/评分/参数摘要一次算好，模板只做字段读取。
 * 原实现中同一行会在模板内反复调用 formatDate / formatParamSummary /
 * effectiveFavorite / effectiveRating / displayName / typeText（参数列因
 * class/title/文本三处引用合计 3 次摘要计算）——滚动时每帧的可见行全部
 * 重算，是列表视图主要的脚本开销。视图模型随可视区间或展示设置变化才重建，
 * 数量恒为「可见行数」而非全库。
 */

/**
 * 显示名称：备注名优先，为空回退文件名。
 * @param {any} m 模型条目
 */
function displayName(m) {
  return m.alias || m.name
}

/**
 * 分类列文本：主分类标签 + 已标注的二级标签。
 * @param {any} m 模型条目
 */
function typeText(m) {
  const base = typeInfo(m.type).label
  if (!['other', 'lora', 'checkpoint'].includes(m.type) || !m.subCategory)
    return base
  const sub = subCategoryInfo(m.subCategory)
  return sub ? `${base} · ${sub.label}` : base
}

/**
 * 评分列文本（0 分占位；P1-1：经标注覆盖层读取）。
 * @param {any} m 模型条目
 */
function ratingText(m) {
  const rating = effectiveRating(m)
  return rating > 0 ? '★'.repeat(rating) + '☆'.repeat(5 - rating) : '—'
}

/**
 * @param {{
 *   models: () => any[],
 *   startIndex: import('vue').Ref<number>,
 *   endIndex: import('vue').Ref<number>,
 * }} source 数据源与可视区间
 */
export function useModelListRows({ models, startIndex, endIndex }) {
  const visibleRows = computed(() => {
    const start = startIndex.value
    const end = endIndex.value
    const list = models()
    const showSize = state.settings.showSize
    const showMtime = state.settings.showMtime
    const showParams = state.settings.showParams
    /** @type {any[]} */
    const rows = new Array(Math.max(0, end - start))
    for (let i = start; i < end; i++) {
      const m = list[i]
      if (!m) continue
      rows[i - start] = {
        model: m,
        id: m.id,
        name: displayName(m),
        typeLabel: typeText(m),
        sizeText: showSize ? formatSize(m.size) : '',
        mtimeText: showMtime ? formatDate(m.mtimeMs) : '',
        rating: ratingText(m),
        rated: effectiveRating(m) > 0,
        favorite: effectiveFavorite(m),
        nsfw: effectiveNsfw(m),
        paramSummary: showParams ? formatParamSummary(m.params) : '',
      }
    }
    return rows
  })

  return { visibleRows }
}
