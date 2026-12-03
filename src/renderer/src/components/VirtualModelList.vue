<script setup>
import { computed } from 'vue'
import { handleModelActionKey } from './modelRowActions'
import {
  effectiveFavorite,
  effectiveNsfw,
  effectiveRating,
  formatDate,
  formatParamSummary,
  formatSize,
  multiSelectIdSet,
  openDetail,
  selectRangeTo,
  setSortBy,
  showContextMenu,
  sortDirectional,
  state,
  subCategoryInfo,
  toggleFavorite,
  toggleMultiSelectMode,
  toggleSelect,
  toggleSortAsc,
  typeInfo,
} from '../store/appStore'
import { useVirtualScroll } from '../composables/useVirtualScroll'

/**
 * 模型紧凑列表视图（列表/网格双视图之一）：
 * - 与 VirtualModelGrid 同一数据源与交互语义（点击打开详情/多选切换、
 *   右键菜单、F 收藏、Delete 删除、方向键导航），信息密度更高，
 *   面向大批量整理场景；
 * - 行高固定（无需网格的等高校准），虚拟滚动内核（滚动测量/可视区间/
 *   浏览锚/键盘滚动联动）收敛于 useVirtualScroll（O4）；
 * - 列随设置项显隐（显示文件大小/修改日期/推荐参数，与卡片同一开关）；
 * - 浏览位置锚（B7）与网格同一约定：局部重扫就地合并不把用户拉回顶部。
 */

const props = defineProps({
  models: { type: Array, required: true },
})

/** 行高（px，固定）与上下缓冲行数 */
const ROW_HEIGHT = 36
const OVERSCAN_ROWS = 8

const { rootEl, startIndex, endIndex, indexById, scrollToRow, focusModel } =
  useVirtualScroll({
    rowHeight: ROW_HEIGHT,
    rowCount: () => props.models.length,
    models: () => props.models,
    overscan: OVERSCAN_ROWS,
    // 单列行模型：行号与模型索引恒等
    indexAtRow: (row) => row,
    rowOfIndex: (index) => index,
  })

/**
 * 列定义：key → 表头文案、grid 列宽（name/params 弹性，其余定宽）与可排序性。
 * sort 为该列对应的排序方式 key（SORT_OPTIONS 成员，F15 表头点击排序）；
 * 缺省表示该列无对应排序方式（推荐参数），表头保持纯文本不可点。
 */
const COL_DEFS = {
  name: { label: '名称', width: 'minmax(180px, 2.4fr)', sort: 'name' },
  type: { label: '分类', width: 'minmax(96px, 0.9fr)', sort: 'type' },
  size: { label: '大小', width: '76px', sort: 'size' },
  mtime: { label: '修改日期', width: '92px', sort: 'mtime' },
  rating: { label: '评分', width: '88px', sort: 'rating' },
  params: { label: '推荐参数', width: 'minmax(120px, 1.5fr)' },
}

/** 可见列（随设置项显隐，与卡片展示开关同源） */
const visibleCols = computed(() => {
  const cols = ['name', 'type']
  if (state.settings.showSize) cols.push('size')
  if (state.settings.showMtime) cols.push('mtime')
  cols.push('rating')
  if (state.settings.showParams) cols.push('params')
  return cols
})

const gridTemplate = computed(() =>
  visibleCols.value.map((k) => COL_DEFS[k].width).join(' '),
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
    const def = COL_DEFS[key]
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

const totalHeight = computed(() => props.models.length * ROW_HEIGHT)

/**
 * 可视行视图模型（PERF-ROW）：每行展示所需的名称/分类/大小/日期/评分/
 * 参数摘要一次算好，模板只做字段读取。
 * 原实现中同一行会在模板内反复调用 formatDate / formatParamSummary /
 * effectiveFavorite / effectiveRating / displayName / typeText（参数列因
 * class/title/文本三处引用合计 3 次摘要计算）——滚动时每帧的可见行全部
 * 重算，是列表视图主要的脚本开销。视图模型随可视区间或展示设置变化才重建，
 * 数量恒为「可见行数」而非全库。
 */
const visibleRows = computed(() => {
  const start = startIndex.value
  const end = endIndex.value
  const list = props.models
  const showSize = state.settings.showSize
  const showMtime = state.settings.showMtime
  const showParams = state.settings.showParams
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

/** 多选模式与选中态（E4，与卡片同一语义） */
const selectedSet = multiSelectIdSet

/** 显示名称：备注名优先，为空回退文件名 */
function displayName(m) {
  return m.alias || m.name
}

/** 分类列文本：主分类标签 + 已标注的二级标签 */
function typeText(m) {
  const base = typeInfo(m.type).label
  if (!['other', 'lora', 'checkpoint'].includes(m.type) || !m.subCategory)
    return base
  const sub = subCategoryInfo(m.subCategory)
  return sub ? `${base} · ${sub.label}` : base
}

/** 评分列文本（0 分占位；P1-1：经标注覆盖层读取） */
function ratingText(m) {
  const rating = effectiveRating(m)
  return rating > 0 ? '★'.repeat(rating) + '☆'.repeat(5 - rating) : '—'
}

function onRowActivate(m) {
  if (state.multiSelect.active) toggleSelect(m.id)
  else openDetail(m.id)
}

/**
 * 鼠标点击行（修饰键语义，与 ModelCard.onCardClick 同一约定；键盘
 * Enter/Space 恒走 onRowActivate 默认语义）：
 * - Ctrl+点击：非多选模式进入多选并选中该行；多选模式下等同普通点击
 * - Shift+点击：多选模式从锚点范围选中（替换选区）；非多选模式进入多选并选中
 */
function onRowClick(m, e) {
  if (e.ctrlKey || e.metaKey) {
    e.preventDefault()
    if (!state.multiSelect.active) toggleMultiSelectMode()
    toggleSelect(m.id)
    return
  }
  if (e.shiftKey) {
    e.preventDefault()
    if (!state.multiSelect.active) {
      toggleMultiSelectMode()
      toggleSelect(m.id)
    } else {
      selectRangeTo(m.id)
    }
    return
  }
  onRowActivate(m)
}

function onContextMenu(m) {
  showContextMenu(m.id)
}

/* ---------------- 键盘导航与快捷动作 ---------------- */

/**
 * 方向键在行间移动焦点并联动滚动（↑/← 上一行，↓/→ 下一行，
 * Home/End 跳首行/末行；与网格同一交互语言）。
 */
function onListKeydown(e) {
  const keys = [
    'ArrowLeft',
    'ArrowRight',
    'ArrowUp',
    'ArrowDown',
    'Home',
    'End',
  ]
  if (!keys.includes(e.key)) {
    handleModelActionKey(e, {
      models: props.models,
      indexById: indexById.value,
      focusModel,
    })
    return
  }
  const total = props.models.length
  if (total === 0) return
  const row = document.activeElement?.closest?.('[data-model-id]')
  let idx = row ? indexById.value.get(row.dataset.modelId) : undefined
  if (idx === undefined) {
    idx = 0
  } else {
    switch (e.key) {
      case 'ArrowLeft':
      case 'ArrowUp':
        idx = Math.max(0, idx - 1)
        break
      case 'ArrowRight':
      case 'ArrowDown':
        idx = Math.min(total - 1, idx + 1)
        break
      case 'Home':
        idx = 0
        break
      case 'End':
        idx = total - 1
        break
    }
  }
  const id = props.models[idx]?.id
  if (!id) return
  e.preventDefault()
  // 目标行不在可视窗口内时先滚动（内核 scrollToRow：缓冲行内可视，无需精确对齐）
  scrollToRow(idx)
  focusModel(id)
}
</script>

<template>
  <div class="model-list-wrap">
    <!-- 表头：sticky 吸附滚动容器顶部，列宽与行共用同一 grid 模板 -->
    <div class="list-header" :style="{ gridTemplateColumns: gridTemplate }">
      <span
        v-for="cell in headerCells"
        :key="cell.key"
        class="list-header-cell"
        :class="`col-${cell.key}`"
      >
        <button
          v-if="cell.sortKey"
          class="list-header-sort"
          :class="{ active: cell.active }"
          :aria-pressed="cell.active"
          :aria-label="cell.hint"
          :title="cell.hint"
          @click="onHeaderSort(cell.sortKey)"
        >
          {{ cell.label }}
          <svg
            v-if="cell.active && cell.directional"
            viewBox="0 0 16 16"
            width="10"
            height="10"
            fill="none"
            stroke="currentColor"
            stroke-width="1.8"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <path v-if="state.sortAsc" d="M8 12.5v-9M4.5 7 8 3.5 11.5 7" />
            <path v-else d="M8 3.5v9M4.5 9 8 12.5 11.5 9" />
          </svg>
        </button>
        <template v-else>{{ cell.label }}</template>
      </span>
    </div>

    <div
      ref="rootEl"
      class="virtual-list"
      :style="{ height: `${totalHeight}px` }"
      @keydown="onListKeydown"
    >
      <div
        class="list-window"
        :style="{ transform: `translateY(${startIndex * ROW_HEIGHT}px)` }"
      >
        <div
          v-for="r in visibleRows"
          :key="r.id"
          class="list-row"
          :class="{ selected: selectedSet.has(r.id) }"
          :style="{ gridTemplateColumns: gridTemplate }"
          :title="r.id"
          tabindex="0"
          role="button"
          :aria-pressed="
            state.multiSelect.active ? selectedSet.has(r.id) : undefined
          "
          :aria-label="`查看模型 ${r.name} 的详情`"
          :data-model-id="r.id"
          @click="onRowClick(r.model, $event)"
          @keydown.enter.prevent="onRowActivate(r.model)"
          @keydown.space.prevent="onRowActivate(r.model)"
          @contextmenu.prevent="onContextMenu(r.model)"
        >
          <!-- 名称列：多选勾选 + 收藏星标 + 名称 + 迷你角标 -->
          <span class="list-cell col-name">
            <span
              v-if="state.multiSelect.active"
              class="row-check"
              :class="{ on: selectedSet.has(r.id) }"
              role="checkbox"
              :aria-checked="selectedSet.has(r.id)"
              title="选中/取消选中"
              @click.stop="toggleSelect(r.id)"
              ><svg
                v-if="selectedSet.has(r.id)"
                viewBox="0 0 16 16"
                width="10"
                height="10"
                fill="none"
                stroke="currentColor"
                stroke-width="2.4"
                stroke-linecap="round"
                stroke-linejoin="round"
                aria-hidden="true"
              >
                <path d="M3 8.5l3.2 3.2L13 4.8" /></svg
            ></span>
            <button
              class="row-fav"
              :class="{ active: r.favorite }"
              :title="r.favorite ? '取消收藏' : '收藏'"
              @click.stop="toggleFavorite(r.id)"
              @keydown.enter.stop.prevent
              @keydown.space.stop.prevent
            >
              <svg
                viewBox="0 0 24 24"
                width="13"
                height="13"
                :fill="r.favorite ? 'currentColor' : 'none'"
                stroke="currentColor"
                stroke-width="1.8"
                stroke-linejoin="round"
                aria-hidden="true"
              >
                <path
                  d="M12 3.6l2.5 5.2 5.7.7-4.2 3.9 1.1 5.6L12 16.1 6.9 19l1.1-5.6-4.2-3.9 5.7-.7z"
                />
              </svg>
            </button>
            <span class="row-name" :title="r.model.name">{{ r.name }}</span>
            <span v-if="r.nsfw" class="mini-badge nsfw" title="NSFW 标记"
              >NSFW</span
            >
            <span
              v-if="r.model.suspect"
              class="mini-badge suspect"
              title="文件疑似损坏（结构校验失败或 0 字节）"
              >损坏</span
            >
            <span
              v-if="r.model.disabled"
              class="mini-badge disabled"
              title="已禁用（文件名带 .disabled 后缀）"
              >禁用</span
            >
          </span>
          <span class="list-cell col-type">{{ r.typeLabel }}</span>
          <span v-if="state.settings.showSize" class="list-cell col-size">{{
            r.sizeText
          }}</span>
          <span v-if="state.settings.showMtime" class="list-cell col-mtime">{{
            r.mtimeText
          }}</span>
          <span class="list-cell col-rating" :class="{ rated: r.rated }">{{
            r.rating
          }}</span>
          <span
            v-if="state.settings.showParams"
            class="list-cell col-params"
            :class="{ empty: !r.paramSummary }"
            :title="r.paramSummary"
            >{{ r.paramSummary || '未设置推荐参数' }}</span
          >
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.model-list-wrap {
  display: flex;
  flex-direction: column;
  min-height: 0;
}

/* 表头：吸附滚动容器顶部（App 的 .content-scroll 为滚动祖先），玻璃底压住行内容 */
.list-header {
  position: sticky;
  top: 0;
  z-index: 2;
  display: grid;
  gap: 12px;
  padding: 6px 12px;
  font-size: 11px;
  color: var(--text-muted);
  letter-spacing: 0.5px;
  background: var(--glass-bg-strong);
  backdrop-filter: blur(10px);
  -webkit-backdrop-filter: blur(10px);
  border: 1px solid var(--glass-border);
  border-radius: var(--radius-md);
  margin-bottom: 6px;
}

.list-header-cell {
  overflow: hidden;
  white-space: nowrap;
}

/* 表头排序按钮（F15）：整格可点；负外边距抵消内边距，文字基线与纯文本表头一致 */
.list-header-sort {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  max-width: 100%;
  padding: 3px 6px;
  margin: -3px -6px;
  border: none;
  background: transparent;
  color: inherit;
  font: inherit;
  letter-spacing: inherit;
  cursor: pointer;
  border-radius: var(--radius-sm);
  transition: color var(--dur-fast) var(--ease-out);
}

.list-header-sort:hover {
  color: var(--text);
}

/* 当前排序列：强调色（固定语义排序无方向箭头，仅以颜色标示） */
.list-header-sort.active {
  color: var(--accent);
}

.list-header-sort:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 1px;
}

.list-header-sort svg {
  flex-shrink: 0;
}

.virtual-list {
  position: relative;
}

.list-window {
  position: absolute;
  left: 0;
  right: 0;
  top: 0;
}

.list-row {
  display: grid;
  gap: 12px;
  align-items: center;
  height: 36px;
  padding: 0 12px;
  border-radius: var(--radius-md);
  border: 1px solid transparent;
  cursor: pointer;
  font-size: var(--font-xs);
  color: var(--text);
  transition:
    background var(--dur-fast) var(--ease-out),
    border-color var(--dur-fast) var(--ease-out);
}

/* 斑马纹：高密度行信息的行间分隔 */
.list-row:nth-child(even) {
  background: color-mix(in srgb, var(--bg-card) 55%, transparent);
}

.list-row:hover {
  background: var(--bg-hover);
  border-color: color-mix(in srgb, var(--accent) 40%, transparent);
}

.list-row.selected {
  border-color: var(--accent);
  background: color-mix(in srgb, var(--accent) 10%, transparent);
}

.list-row:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: -2px;
}

.list-cell {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  min-width: 0;
}

.col-name {
  display: flex;
  align-items: center;
  gap: 6px;
}

.row-name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-weight: 600;
}

/* 收藏星标（行内紧凑版，语义与卡片一致） */
.row-fav {
  flex-shrink: 0;
  border: none;
  background: transparent;
  color: var(--border);
  line-height: 1;
  padding: 2px;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  border-radius: var(--radius-sm);
}

.row-fav:hover {
  color: var(--favorite);
}

.row-fav.active {
  color: var(--favorite);
}

/* 多选勾选框（行内紧凑版） */
.row-check {
  flex-shrink: 0;
  width: 16px;
  height: 16px;
  border-radius: var(--radius-sm);
  border: 1.5px solid var(--glass-border-bright);
  background: var(--overlay-thumb);
  color: var(--on-bright);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  user-select: none;
}

.row-check.on {
  border-color: var(--accent);
  background: var(--accent);
}

/* 迷你角标：NSFW / 损坏 / 禁用（列表行高受限，取文字小标） */
.mini-badge {
  flex-shrink: 0;
  font-size: 10px;
  font-weight: 700;
  padding: 1px 7px;
  border-radius: var(--radius-full);
  line-height: 1.5;
}

.mini-badge.nsfw {
  color: #fff;
  background: var(--danger);
  letter-spacing: 0.5px;
}

.mini-badge.suspect {
  color: var(--on-bright);
  background: var(--warning);
}

.mini-badge.disabled {
  color: var(--text-muted);
  background: var(--overlay);
}

.col-type,
.col-size,
.col-mtime {
  color: var(--text-muted);
}

.col-rating {
  color: var(--text-muted);
  letter-spacing: 1px;
}

.col-rating.rated {
  color: var(--favorite);
}

.col-params {
  color: var(--accent);
}

.col-params.empty {
  color: var(--text-muted);
  opacity: 0.7;
}
</style>
