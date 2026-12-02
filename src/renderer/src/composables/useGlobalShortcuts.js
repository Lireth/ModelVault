import { computed, onMounted, onUnmounted } from 'vue'
import { escStackDepth } from './useEscStack'
import { resolveShortcutBindings } from '../../../shared/shortcuts'
import {
  allFilteredSelected,
  batchDeleteModels,
  batchFavorite,
  cancelCivitaiQueue,
  exitMultiSelect,
  openAdjacentDetail,
  requestBatchCancel,
  state,
  toast,
  toggleFavorite,
  toggleMultiSelectMode,
  toggleSelectAllFiltered,
} from '../store/appStore'

/**
 * 全局窗口快捷键（B-03，O-4 自 App.vue 按域拆出）：
 * - Ctrl+F 聚焦搜索（面板打开/未选文件夹时无效）；
 * - Esc 逐层退出：多选模式 → 清空搜索词（浮层打开时 Esc 整键归属模态栈
 *   useEscStack，本层不参与——栈顶浮层的 onClose 可能内置 busy 守卫）；
 * - Ctrl+A 进入多选并全选当前筛选结果；Delete 批量移入回收站（自带确认）；
 * - Ctrl+D 多选时批量收藏，详情打开时收藏当前模型；
 * - 网格内焦点卡片快捷键（方向键导航 / F 收藏 / Delete 单卡删除）由 VirtualModelGrid 处理。
 * 输入控件内除 Ctrl+F 外不拦截，避免破坏文本编辑。
 *
 * F4 可自定义：动作与绑定来自 shared/shortcuts 注册表（默认值 + 用户覆盖），
 * 本文件只按解析后的绑定派发，不再比较键位字面量；Esc 保持固定语义
 * （模态栈逐层退出），不参与自定义。
 *
 * @param {import('vue').Ref<HTMLElement|null>} searchFieldEl 搜索框 DOM 引用（Ctrl+F 聚焦）
 * @param {() => void} clearSearch 清空搜索（Esc 逐层退出的最后一层）
 */
export function useGlobalShortcuts(searchFieldEl, clearSearch) {
  /** 当前生效绑定（随设置即时生效） */
  const bindings = computed(() =>
    resolveShortcutBindings(state.settings.shortcutOverrides),
  )

  /**
   * 事件是否命中某动作的绑定（F4）：绑定要求的修饰键必须按住；绑定未要求的
   * Shift/Alt 予以容忍——与改造前「按住 Shift 时 Ctrl+A 同样生效」一致，
   * 自定义不应让快捷键变得更严格。Ctrl/Meta 必须精确匹配（绑定无 Ctrl 时
   * 按住 Ctrl 不触发，避免误触浏览器组合键）。
   * @param {import('../../../shared/shortcuts').ShortcutBinding|undefined} binding 绑定
   * @param {{key: string, mod: boolean, shift: boolean, alt: boolean}} ctx 归一化按键
   */
  function hits(binding, ctx) {
    if (!binding) return false
    if (ctx.key !== binding.key) return false
    if (ctx.mod !== binding.mod) return false
    if (binding.shift && !ctx.shift) return false
    if (binding.alt && !ctx.alt) return false
    return true
  }
  /**
   * 事件目标是否为可编辑控件（打字场景，除 Ctrl+F 外交由原生行为）
   * @param {KeyboardEvent} e 键盘事件
   */
  function isEditableTarget(e) {
    const t = /** @type {any} */ (e.target)
    if (!t || !t.tagName) return false
    return (
      t.tagName === 'INPUT' ||
      t.tagName === 'TEXTAREA' ||
      t.tagName === 'SELECT' ||
      t.isContentEditable === true
    )
  }

  /** 内容区被页面占用（设置页/统计页，该场景搜索框不在 DOM 中） */
  function isOverlayPanelOpen() {
    return state.settingsOpen || state.statsOpen
  }

  /**
   * 聚焦搜索（默认 Ctrl+F，可自定义）：只要网格区可用就聚焦搜索（输入态
   * 同样适用，便于随时跳转检索）。命中绑定即消费（即使当前不可动作），
   * 避免落到后续列表快捷键。
   * @param {KeyboardEvent} e 键盘事件
   * @param {{key: string, mod: boolean, shift: boolean, alt: boolean}} ctx 归一化按键信息
   * @returns {boolean} 是否已消费
   */
  function handleFocusSearch(e, ctx) {
    if (!hits(bindings.value.focusSearch, ctx)) return false
    if (!isOverlayPanelOpen() && !state.scanning && state.folder) {
      const el = /** @type {any} */ (searchFieldEl.value)
      if (el) {
        e.preventDefault()
        el.focus()
        el.select?.()
      }
    }
    return true
  }

  /**
   * Esc：FEAT-9 队列在途优先请求取消（跨视图存续的全局后台任务）；
   * 其次多选模式优先退出；再次 Esc 才清空搜索词。
   * 浮层打开时 Esc 整键归属模态栈（useEscStack 单一派发点），本层不参与：
   * 真实按键经 capture 派发器 stopPropagation 到不了这里；以 window 为
   * 目标直派的事件（测试注入）则由栈深守卫让位。
   * @param {KeyboardEvent} e 键盘事件
   * @returns {boolean} 是否已消费
   */
  function handleEscape(e) {
    if (e.key !== 'Escape') return false
    if (escStackDepth() > 0) return true
    if (state.selectedId === null) {
      if (state.civitaiQueue.running) {
        cancelCivitaiQueue()
        toast('info', '已请求取消 Civitai 识别队列，完成当前模型后收尾')
        e.preventDefault()
      } else if (state.multiSelect.active) {
        // 长耗时批量进行中：Esc 先请求取消而非直接退出多选（防误退丢上下文），
        // 批量收尾后再次 Esc 才退出
        if (state.multiSelect.busy) {
          requestBatchCancel()
          toast('info', '已请求取消批量操作，完成后可再次按 Esc 退出多选')
        } else {
          exitMultiSelect()
        }
        e.preventDefault()
      } else if (state.search) {
        clearSearch()
        e.preventDefault()
      }
    }
    return true
  }

  /**
   * 详情打开时：←/→ 序列导航（FEA-01，逐个审阅标注的核心工作流）；
   * 收藏当前模型（默认 Ctrl+D，可自定义）；其余按键让位详情自有逻辑。
   * @param {KeyboardEvent} e 键盘事件
   * @param {{key: string, mod: boolean, shift: boolean, alt: boolean}} ctx 归一化按键信息
   * @returns {boolean} 是否处于详情态（详情态下后续列表快捷键不再参与）
   */
  function handleDetailKeys(e, ctx) {
    if (state.selectedId === null) return false
    if (
      (e.key === 'ArrowLeft' || e.key === 'ArrowRight') &&
      !e.altKey &&
      !e.ctrlKey &&
      !e.metaKey &&
      !e.shiftKey
    ) {
      e.preventDefault()
      openAdjacentDetail(e.key === 'ArrowRight' ? 1 : -1)
    } else if (hits(bindings.value.toggleFavorite, ctx)) {
      e.preventDefault()
      toggleFavorite(state.selectedId)
    }
    return true
  }

  /**
   * 列表态多选快捷键：全选 / 批量收藏 / 批量删除（绑定来自注册表，
   * 默认 Ctrl+A / Ctrl+D / Delete；删除自带确认层，不会直接删文件）。
   * @param {KeyboardEvent} e 键盘事件
   * @param {{key: string, mod: boolean, shift: boolean, alt: boolean}} ctx 归一化按键信息
   */
  function handleListKeys(e, ctx) {
    const hasSelection =
      state.multiSelect.active && state.multiSelect.ids.length > 0
    if (hits(bindings.value.selectAll, ctx) && state.models.length > 0) {
      e.preventDefault()
      if (!state.multiSelect.active) toggleMultiSelectMode()
      if (!allFilteredSelected.value) toggleSelectAllFiltered()
      return
    }
    if (hits(bindings.value.toggleFavorite, ctx) && hasSelection) {
      e.preventDefault()
      batchFavorite(true)
      return
    }
    if (hits(bindings.value.deleteSelected, ctx) && hasSelection) {
      e.preventDefault()
      batchDeleteModels()
    }
  }

  /**
   * 全局 keydown 分发入口
   * @param {KeyboardEvent} e 键盘事件
   */
  function onGlobalKeydown(e) {
    const ctx = {
      key: e.key.toLowerCase(),
      mod: e.ctrlKey || e.metaKey,
      shift: e.shiftKey,
      alt: e.altKey,
    }
    // 有序分发：搜索聚焦在各态均优先；随后输入态/确认层/面板整键让位，
    // 最后按详情态/列表态分流（详情态消费全部按键，不落到列表快捷键）
    if (handleFocusSearch(e, ctx)) return
    if (isEditableTarget(e) || state.confirm.visible || isOverlayPanelOpen())
      return
    if (handleEscape(e)) return
    if (handleDetailKeys(e, ctx)) return
    handleListKeys(e, ctx)
  }

  onMounted(() => window.addEventListener('keydown', onGlobalKeydown))
  onUnmounted(() => window.removeEventListener('keydown', onGlobalKeydown))
}
