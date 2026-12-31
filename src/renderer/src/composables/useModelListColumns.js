import { computed } from 'vue'
import {
  setSortBy,
  sortDirectional,
  state,
  toggleSortAsc,
} from '../store/appStore'

/**
 * 紧凑列表视图列模型（O8 自 VirtualModelList.vue 抽出）：
 * 列定义/显隐（随展示开关，与卡片同源）/CSS grid 模板/表头视图模型（含
 * 排序提示与 aria 语义）与表头点击排序。
 */

/**
 * @typedef {{ label: string, width: string, sort?: string }} ColumnDef
 */

/** 列定义：key → 表头文案、grid 列宽（name/params 弹性，其余定宽）与可排序性 */
/** @type {Record<string, ColumnDef>} */
const COL_DEFS = {
  name: { label: '名称', width: 'minmax(180px, 2.4fr)', sort: 'name' },
  type: { label: '分类', width: 'minmax(96px, 0.9fr)', sort: 'type' },
  size: { label: '大小', width: '76px', sort: 'size' },
  mtime: { label: '修改日期', width: '92px', sort: 'mtime' },
  rating: { label: '评分', width: '88px', sort: 'rating' },
  params: { label: '推荐参数', width: 'minmax(120px, 1.5fr)' },
}

/** @param {string} key 列 key */
function colDef(key) {
  return /** @type {ColumnDef} */ (COL_DEFS[key])
}

export function useModelListColumns() {
  /** 可见列（随设置项显隐，与卡片展示开关同源） */
  const visibleCols = computed(() => {
    /** @type {string[]} */
    const cols = ['name', 'type']
    if (state.settings.showSize) cols.push('size')
    if (state.settings.showMtime) cols.push('mtime')
    cols.push('rating')
    if (state.settings.showParams) cols.push('params')
    return cols
  })

  const gridTemplate = computed(() =>
    visibleCols.value.map((k) => colDef(k).width).join(' '),
  )

  /**
   * 表头单元格视图模型（F15）：可排序列渲染为按钮，无对应排序方式的列
   * （推荐参数）保持纯文本。aria-sort 只对 table/columnheader 角色有效，而本
   * 列表是 role="button" 行 + CSS grid（非真实表格），引入表格角色会与行语义
   * 冲突；故以 aria-pressed 表达「当前排序列」，以含方向的 aria-label 表达
   * 方向与可切换性。
   */
  const headerCells = computed(() =>
    visibleCols.value.map((key) => {
      const def = colDef(key)
      const sortKey = def.sort || ''
      const active = Boolean(sortKey) && state.sortBy === sortKey
      const directional = Boolean(sortKey) && sortDirectional(sortKey)
      let hint = `按${def.label}排序`
      if (active) {
        hint = directional
          ? `按${def.label}排序（当前${state.sortAsc ? '升序' : '降序'}，点击切换）`
          : `按${def.label}排序（当前排序，固定方向不支持切换）`
      }
      return { key, label: def.label, sortKey, active, directional, hint }
    }),
  )

  /**
   * 表头点击排序（F15）：首次点击切到该列，再次点击同一列翻转方向。切换列时
   * 保持当前方向（与工具栏下拉同一语义）；两处入口共享 setSortBy /
   * toggleSortAsc，固定语义排序（按评分）的方向守卫收敛在 store 内。
   * @param {string} sortKey 排序方式 key（无对应排序方式的列不渲染按钮）
   */
  async function onHeaderSort(sortKey) {
    if (state.sortBy === sortKey) await toggleSortAsc()
    else await setSortBy(sortKey)
  }

  return { visibleCols, gridTemplate, headerCells, onHeaderSort }
}
