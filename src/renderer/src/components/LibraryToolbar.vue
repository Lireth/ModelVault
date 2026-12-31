<script setup>
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue'
import {
  filteredModels,
  saveSettings,
  setSortBy,
  SORT_OPTIONS,
  sortDirectional,
  state,
  toggleMultiSelectMode,
  toggleSortAsc,
} from '../store/appStore'
import {
  applySearchSuggestion,
  caretAfterSuggestion,
  suggestSearchSyntax,
} from '../store/search-syntax'
import SearchSyntaxAssist from './SearchSyntaxAssist.vue'
import { useEscStack } from '../composables/useEscStack'
import { useSearchInput } from '../composables/useSearchInput'
import { useI18n } from '../i18n'
import { enumLabel } from '../i18n/labels'

/**
 * 库视图顶部工具行（O-5 自 App.vue 拆出）：
 * 搜索框（防抖经 useSearchInput）+ 结果计数 + 收藏筛选 + 多选开关 +
 * 排序（方式/方向）+ 列表/网格视图切换。
 * searchFieldEl 与 clearSearch 经 defineExpose 转供给全局快捷键
 * （App 的 Ctrl+F 聚焦 / Esc 清空搜索）。
 * 搜索语法辅助（FEAT-1）：「?」按钮帮助面板与输入自动补全的状态/输入联动
 * 在本组件，展示层拆分至 SearchSyntaxAssist.vue（O-2），语法目录单一来源
 * 见 store/search-syntax.js。
 */

const { t } = useI18n()
const { searchInput, searchFieldEl, clearSearch } = useSearchInput()

/** 切换排序方式：立即生效并静默持久化，重启后保持用户选择（F15：与列表表头共用 store 实现） */
async function onSortChange(e) {
  await setSortBy(e.target.value)
}

/** 收藏优先/按评分为固定语义排序，方向切换无意义（O1） */
const sortDirEnabled = computed(() => sortDirectional(state.sortBy))

/** 切换排序方向（U2）：翻转当前排序结果并持久化（固定语义排序的守卫在 store 内） */
async function onSortDirChange() {
  await toggleSortAsc()
}

/** 切换列表/网格视图：立即生效并静默持久化，重启后保持用户选择 */
async function onToggleViewMode() {
  state.viewMode = state.viewMode === 'grid' ? 'list' : 'grid'
  await saveSettings({ viewMode: state.viewMode })
}

/* ---------------- 搜索语法帮助面板（FEAT-1） ---------------- */

const syntaxHelpOpen = ref(false)
/** 搜索框容器（面板外点击关闭的判定范围） */
const searchBoxEl = ref(null)

function toggleSyntaxHelp() {
  syntaxHelpOpen.value = !syntaxHelpOpen.value
}

/** 面板示例点击：追加为搜索框 token 并聚焦输入框 */
async function insertSyntaxExample(s) {
  const base = searchInput.value.trimEnd()
  searchInput.value = base ? `${base} ${s.example} ` : `${s.example} `
  syntaxHelpOpen.value = false
  await nextTick()
  searchFieldEl.value?.focus()
}

/** 面板外 mousedown 关闭（mousedown 先于 click，避免抢走示例按钮点击） */
function onDocMouseDown(e) {
  if (
    syntaxHelpOpen.value &&
    searchBoxEl.value &&
    !searchBoxEl.value.contains(e.target)
  ) {
    syntaxHelpOpen.value = false
  }
}

onMounted(() => document.addEventListener('mousedown', onDocMouseDown))
onBeforeUnmount(() => document.removeEventListener('mousedown', onDocMouseDown))

/* ---------------- 输入自动补全（FEAT-1） ---------------- */

/** 当前补全建议（suggestSearchSyntax 结果；null 表示无候选） */
const suggestion = ref(null)
/** 键盘高亮的候选下标 */
const suggestionIndex = ref(0)

/** 输入时重算建议（用 input 事件携带的实时光标位置） */
function onSearchInput(e) {
  const el = e.target
  suggestion.value = suggestSearchSyntax(
    el.value,
    el.selectionStart ?? undefined,
  )
  suggestionIndex.value = 0
}

function onSearchKeydown(e) {
  if (e.isComposing) return // 输入法组合中的按键不拦截
  const sugg = suggestion.value
  if (sugg && sugg.items.length) {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault()
      const n = sugg.items.length
      suggestionIndex.value =
        (suggestionIndex.value + (e.key === 'ArrowDown' ? 1 : n - 1)) % n
      return
    }
    if (e.key === 'Enter') {
      e.preventDefault()
      applyActiveSuggestion()
      return
    }
  }
  // Esc 分支移除（P0-1）：搜索框聚焦期间 Esc 归属模态栈，由下方
  // onSearchEsc 层级派发（旧实现仅面板/候选打开时生效，聚焦输入框后
  // 按 Esc 是死区）
}

/** 应用候选：键盘确认取当前高亮下标，鼠标点击取事件携带的被点项下标 */
async function applyActiveSuggestion(index) {
  const sugg = suggestion.value
  if (!sugg || !sugg.items.length) return
  const item = sugg.items[index ?? suggestionIndex.value]
  searchInput.value = applySearchSuggestion(searchInput.value, sugg, item)
  suggestion.value = null
  await nextTick()
  const el = searchFieldEl.value
  const caret = caretAfterSuggestion(sugg, item)
  el?.setSelectionRange(caret, caret)
}

/** 搜索框聚焦态（Esc 作用域随焦点入/出栈） */
const searchFocused = ref(false)

function onSearchFocus() {
  searchFocused.value = true
}

/** 焦点离开输入框时收起候选（候选点击经 mousedown.prevent 保留焦点先行） */
function onSearchBlur() {
  searchFocused.value = false
  suggestion.value = null
}

/**
 * 搜索框 Esc 层级派发（P0-1，修复 Ctrl+F 聚焦后的 Esc 死区）：
 * 输入框聚焦期间作用域入栈，Esc 逐层消费——收起候选 → 收起语法帮助
 * 面板 → 清空搜索词 → 失焦（归还全局层）。IME 组合态由派发器统一让位
 * （Esc 取消候选词不触发任何关闭）。
 */
function onSearchEsc() {
  if (suggestion.value) {
    suggestion.value = null
    return
  }
  if (syntaxHelpOpen.value) {
    syntaxHelpOpen.value = false
    return
  }
  if (state.search) {
    clearSearch()
    return
  }
  searchFieldEl.value?.blur()
}

useEscStack(onSearchEsc, { active: searchFocused })

defineExpose({ searchFieldEl, clearSearch })
</script>

<template>
  <!-- 搜索 + 排序：位于模型清单上方（选择文件夹后显示） -->
  <div class="search-row">
    <div ref="searchBoxEl" class="search-box">
      <span class="search-icon" aria-hidden="true">
        <svg
          viewBox="0 0 16 16"
          width="13"
          height="13"
          fill="none"
          stroke="currentColor"
          stroke-width="1.6"
          stroke-linecap="round"
        >
          <circle cx="7" cy="7" r="4.6" />
          <path d="M10.6 10.6 14 14" />
        </svg>
      </span>
      <input
        ref="searchFieldEl"
        v-model="searchInput"
        type="text"
        :placeholder="t('toolbar.searchPlaceholder')"
        spellcheck="false"
        autocomplete="off"
        role="combobox"
        :aria-expanded="Boolean(suggestion && suggestion.items.length)"
        aria-controls="search-syntax-suggest"
        @input="onSearchInput"
        @keydown="onSearchKeydown"
        @focus="onSearchFocus"
        @blur="onSearchBlur"
      />
      <button
        class="search-help"
        :class="{ active: syntaxHelpOpen }"
        :title="t('toolbar.syntaxHelp')"
        :aria-label="t('toolbar.syntaxHelp')"
        :aria-expanded="syntaxHelpOpen"
        @click="toggleSyntaxHelp"
      >
        <svg
          viewBox="0 0 16 16"
          width="12"
          height="12"
          fill="none"
          stroke="currentColor"
          stroke-width="1.5"
          stroke-linecap="round"
          aria-hidden="true"
        >
          <circle cx="8" cy="8" r="6.2" />
          <path
            d="M6.3 6.3c0-1 .8-1.8 1.7-1.8s1.7.7 1.7 1.6c0 1.2-1.7 1.3-1.7 2.6"
          />
          <path d="M8 11.4v.01" stroke-width="1.9" />
        </svg>
      </button>
      <button
        v-if="searchInput"
        class="search-clear"
        :title="t('toolbar.clearSearch')"
        :aria-label="t('toolbar.clearSearch')"
        @click="clearSearch"
      >
        <svg
          viewBox="0 0 16 16"
          width="10"
          height="10"
          fill="none"
          stroke="currentColor"
          stroke-width="1.8"
          stroke-linecap="round"
          aria-hidden="true"
        >
          <path d="M4 4l8 8M12 4l-8 8" />
        </svg>
      </button>

      <!-- 搜索语法辅助展示层（FEAT-1，O-2 拆分）：面板与候选的状态在本组件 -->
      <SearchSyntaxAssist
        :help-open="syntaxHelpOpen"
        :suggestion="suggestion"
        :suggestion-index="suggestionIndex"
        @insert-example="insertSyntaxExample"
        @apply-suggestion="applyActiveSuggestion"
      />
    </div>

    <!-- 统计与快捷筛选（原结果栏）：与搜索框/排序同一行，减少纵向占用 -->
    <span class="muted result-count">{{
      t('toolbar.resultCount', { count: filteredModels.length })
    }}</span>
    <!-- 收藏筛选：仅显示收藏的模型 -->
    <button
      class="fav-filter"
      :class="{ active: state.showFavoritesOnly }"
      :title="
        state.showFavoritesOnly
          ? t('toolbar.showAll')
          : t('toolbar.favoritesOnly')
      "
      @click="state.showFavoritesOnly = !state.showFavoritesOnly"
    >
      <svg
        viewBox="0 0 24 24"
        width="11"
        height="11"
        :fill="state.showFavoritesOnly ? 'currentColor' : 'none'"
        stroke="currentColor"
        stroke-width="2"
        stroke-linejoin="round"
        aria-hidden="true"
      >
        <path
          d="M12 3.6l2.5 5.2 5.7.7-4.2 3.9 1.1 5.6L12 16.1 6.9 19l1.1-5.6-4.2-3.9 5.7-.7z"
        />
      </svg>
      {{ t('toolbar.favorites') }}
    </button>
    <!-- 多选模式开关（E4） -->
    <button
      class="fav-filter"
      :class="{ active: state.multiSelect.active }"
      :title="
        state.multiSelect.active
          ? t('toolbar.exitMultiSelect')
          : t('toolbar.enterMultiSelect')
      "
      @click="toggleMultiSelectMode"
    >
      <svg
        viewBox="0 0 16 16"
        width="11"
        height="11"
        fill="none"
        stroke="currentColor"
        stroke-width="1.6"
        aria-hidden="true"
      >
        <rect x="2" y="2" width="12" height="12" rx="3" />
        <path
          d="M5 8.2l2.1 2.1L11.4 6"
          stroke-linecap="round"
          stroke-linejoin="round"
        />
      </svg>
      {{ t('toolbar.multiSelect') }}
    </button>

    <div class="sort-select" :title="t('toolbar.sortBy')">
      <span class="sort-label">{{ t('toolbar.sortLabel') }}</span>
      <select :value="state.sortBy" @change="onSortChange">
        <option v-for="s in SORT_OPTIONS" :key="s.key" :value="s.key">
          {{ enumLabel('sort', s.key, s.label) }}
        </option>
      </select>
      <button
        class="sort-dir"
        :disabled="!sortDirEnabled"
        :title="
          !sortDirEnabled
            ? t('toolbar.sortFixed')
            : state.sortAsc
              ? t('toolbar.sortAsc')
              : t('toolbar.sortDesc')
        "
        @click="onSortDirChange"
      >
        <svg
          v-if="state.sortAsc"
          viewBox="0 0 16 16"
          width="12"
          height="12"
          fill="none"
          stroke="currentColor"
          stroke-width="1.8"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <path d="M8 12.5v-9M4.5 7 8 3.5 11.5 7" />
        </svg>
        <svg
          v-else
          viewBox="0 0 16 16"
          width="12"
          height="12"
          fill="none"
          stroke="currentColor"
          stroke-width="1.8"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <path d="M8 3.5v9M4.5 9 8 12.5 11.5 9" />
        </svg>
      </button>
    </div>

    <!-- 列表/网格视图切换 -->
    <button
      class="view-toggle"
      :title="
        state.viewMode === 'grid'
          ? t('toolbar.viewGridTip')
          : t('toolbar.viewListTip')
      "
      :aria-label="
        state.viewMode === 'grid'
          ? t('toolbar.switchToList')
          : t('toolbar.switchToGrid')
      "
      @click="onToggleViewMode"
    >
      <svg
        v-if="state.viewMode === 'grid'"
        viewBox="0 0 16 16"
        width="14"
        height="14"
        fill="none"
        stroke="currentColor"
        stroke-width="1.6"
        stroke-linecap="round"
        aria-hidden="true"
      >
        <path d="M2.5 4h11M2.5 8h11M2.5 12h11" />
        <circle cx="5" cy="4" r="0.4" fill="currentColor" />
        <circle cx="5" cy="8" r="0.4" fill="currentColor" />
        <circle cx="5" cy="12" r="0.4" fill="currentColor" />
      </svg>
      <svg
        v-else
        viewBox="0 0 16 16"
        width="14"
        height="14"
        fill="none"
        stroke="currentColor"
        stroke-width="1.6"
        aria-hidden="true"
      >
        <rect x="2" y="2" width="5.4" height="5.4" rx="1.2" />
        <rect x="8.6" y="2" width="5.4" height="5.4" rx="1.2" />
        <rect x="2" y="8.6" width="5.4" height="5.4" rx="1.2" />
        <rect x="8.6" y="8.6" width="5.4" height="5.4" rx="1.2" />
      </svg>
    </button>
  </div>
</template>

<style scoped>
.search-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}

.search-box {
  position: relative;
  display: flex;
  align-items: center;
  width: min(360px, 40vw);
}

.search-icon {
  position: absolute;
  left: 10px;
  display: inline-flex;
  color: var(--text-muted);
  opacity: 0.7;
  pointer-events: none;
}

.search-box input {
  width: 100%;
  padding: 8px 56px 8px 30px;
  /* 玻璃输入框：半透明底 + 亮边 */
  border: 1px solid var(--glass-border);
  border-radius: var(--radius-md);
  background: color-mix(in srgb, var(--bg) 55%, transparent);
  color: var(--text);
  font-size: var(--font-sm);
  outline: none;
  transition:
    border-color var(--dur-fast) var(--ease-out),
    box-shadow var(--dur-fast) var(--ease-out);
}

.search-box input:focus {
  border-color: var(--accent);
  box-shadow: var(--glow-accent);
}

.search-clear {
  position: absolute;
  /* 清空按钮仅在输入非空时渲染，位于常驻帮助按钮左侧，避免布局跳动 */
  right: 28px;
  width: 24px;
  height: 24px;
  border: none;
  background: transparent;
  color: var(--text-muted);
  cursor: pointer;
  border-radius: var(--radius-sm);
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.search-clear:hover {
  background: var(--bg-hover);
  color: var(--text);
}

/* 语法帮助按钮（FEAT-1）：常驻锚定搜索框最右侧 */
.search-help {
  position: absolute;
  right: 4px;
  width: 24px;
  height: 24px;
  border: none;
  background: transparent;
  color: var(--text-muted);
  cursor: pointer;
  border-radius: var(--radius-sm);
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.search-help:hover,
.search-help.active {
  background: var(--bg-hover);
  color: var(--accent);
}

/* 结果统计（搜索行内，靠右与排序对齐） */
.result-count {
  margin-left: auto;
  flex-shrink: 0;
  font-variant-numeric: tabular-nums;
}
</style>
