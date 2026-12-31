import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { isTauriRuntime } from '../api/platform'
import { subscribeTauriDragDrop } from '../api/drag-drop'
import {
  clearCovers,
  confirmDialog,
  coverImageUrl,
  deleteCover,
  importCoversFromDrop,
  pasteCover,
  selectedModel,
  setDefaultCover,
  toast,
  typeInfo,
  uploadCover,
} from '../store/appStore'

/**
 * 封面管理面板逻辑（O8 自 CoverPanel.vue 抽出）：
 * 大图预览源/画廊开合、多封面缩略图状态、拖拽/粘贴导入（含 Tauri 原生拖放
 * 订阅）、上传/设默认/删除/清空操作与确认提示；视图仅在 SFC 中。
 */
export function useCoverPanel() {
  const busy = ref(false)

  /* ---------------- 全屏画廊 ---------------- */

  const galleryOpen = ref(false)
  const galleryIndex = ref(0)

  /** 多封面列表（{ rel, path, url }），首页卡片默认显示其中的默认封面 */
  const covers = computed(() => selectedModel.value?.covers || [])

  /** 点击大图进入全屏画廊：从当前默认封面位置开始浏览 */
  function openGallery() {
    const list = /** @type {any[]} */ (covers.value)
    if (list.length === 0) return
    const idx = list.findIndex((c) => c.path === selectedModel.value?.cover)
    galleryIndex.value = idx >= 0 ? idx : 0
    galleryOpen.value = true
  }

  /** 拖拽悬停高亮 */
  const dropActive = ref(false)

  /** @param {DragEvent} e 拖拽悬停事件 */
  function onDragOver(e) {
    if (Array.from(e.dataTransfer?.types || []).includes('Files')) {
      e.preventDefault()
      dropActive.value = true
    }
  }

  function onDragLeave() {
    dropActive.value = false
  }

  /**
   * 放下文件：批量导入为预览图（OPT-9）。
   * 先解析全部拖入文件的真实路径（getPathForFile 对非文件项返回空，计数提示），
   * 再走 store 批量导入：IPC 逐文件串行、状态单趟合并、单张失败不中断，
   * 最后按「成功/失败/跳过」汇总提示（替代旧实现逐张 toast 与整体中断）。
   * @param {string[]} sourcePaths 拖入文件真实路径
   * @param {number} [skipped] 未能解析路径的文件数
   */
  async function importCoverDropPaths(sourcePaths, skipped = 0) {
    const model = selectedModel.value
    if (!model) return
    if (sourcePaths.length === 0) {
      toast('warn', '未能解析拖入的文件，请重试或改用「上传图片」按钮')
      return
    }
    busy.value = true
    try {
      const res = await importCoversFromDrop(model.id, sourcePaths)
      const imported = res.total - res.failed
      const summary =
        `成功 ${imported} 张` +
        (res.failed > 0 ? `，失败 ${res.failed} 张` : '') +
        (skipped > 0 ? `，跳过 ${skipped} 个` : '')
      if (imported > 0 && res.failed === 0 && skipped === 0) {
        toast('success', `封面导入完成：${summary}`)
      } else if (imported > 0) {
        toast('warn', `封面导入完成：${summary}`)
      } else {
        toast('error', `封面导入失败：${summary}`)
      }
    } catch (err) {
      // 导入链路整体异常时向用户提示，而非静默进全局日志（S1）
      toast('error', `封面导入失败: ${/** @type {any} */ (err).message}`)
    } finally {
      busy.value = false
    }
  }

  /** @param {DragEvent} e 放下事件 */
  async function onDropCover(e) {
    dropActive.value = false
    const model = selectedModel.value
    if (!model) return
    const files = Array.from(e.dataTransfer?.files || [])
    if (files.length === 0) return
    e.preventDefault()
    /** @type {string[]} */
    const sourcePaths = []
    let skipped = 0
    for (const file of files) {
      const sourcePath = window.api.getPathForFile(file)
      if (sourcePath) sourcePaths.push(sourcePath)
      else skipped += 1
    }
    await importCoverDropPaths(sourcePaths, skipped)
  }

  /** Tauri 拖放订阅取消函数（仅 Tauri 运行时订阅） */
  /** @type {(() => void) | null} */
  let unsubscribeTauriDrop = null

  onMounted(() => {
    if (!isTauriRuntime()) return
    unsubscribeTauriDrop = subscribeTauriDragDrop((event) => {
      if (event.type === 'enter' || event.type === 'over') {
        dropActive.value = Boolean(event.businessTarget && selectedModel.value)
        return
      }
      if (event.type === 'leave') {
        dropActive.value = false
        return
      }
      if (event.type === 'drop') {
        dropActive.value = false
        if (!event.businessTarget) return
        // Tauri 事件直接携带真实路径，无需 File 解析（skipped 恒为 0）
        void importCoverDropPaths(event.paths, 0)
      }
    })
  })

  onBeforeUnmount(() => {
    unsubscribeTauriDrop?.()
    unsubscribeTauriDrop = null
  })

  const info = computed(() =>
    selectedModel.value ? typeInfo(selectedModel.value.type) : null,
  )

  /**
   * 大图预览源：优先取当前默认封面的原图 URL（covers 列表携带 path/url）。
   * 不用 coverUrl：缩略图后台生成完成后 coverUrl 会被替换为缩略图 URL，
   * 大图若跟随会从高清降质为 640px；原图 URL 稳定不变，也无需防缓存参数
   *（封面文件均为时间戳命名，内容变化必伴随 URL 变化）。
   */
  const coverSrc = computed(() => {
    const m = selectedModel.value
    if (!m) return ''
    const def = /** @type {any[]} */ (m.covers || []).find(
      (c) => c.path === m.cover,
    )
    // OPT-PAYLOAD：瘦身条目无 url 字段，经 coverImageUrl 由 path 派生
    return (def && coverImageUrl(def)) || m.coverUrl || ''
  })

  /** 大图加载失败标记（封面文件被移动/删除时回退占位符，避免碎图） */
  const coverError = ref(false)
  watch(coverSrc, () => {
    coverError.value = false
  })

  /** 加载失败的缩略条封面（key 为封面绝对路径），失败后显示失效占位 */
  const failedThumbs = ref(new Set())

  /** 封面列表变化（增删/重置）时清空失效标记 */
  watch(
    () => /** @type {any[]} */ (covers.value).map((c) => c.path).join('|'),
    () => {
      failedThumbs.value = new Set()
    },
  )

  /**
   * 封面是否为默认显示（与模型当前默认封面路径比对）。
   * @param {{ path: string }} c 封面条目
   */
  function isDefault(c) {
    return selectedModel.value?.cover && c.path === selectedModel.value.cover
  }

  /** 粘贴剪贴板图片为预览图 */
  async function onPasteCover() {
    const model = selectedModel.value
    if (!model) return
    busy.value = true
    try {
      await pasteCover(model.id)
    } catch (err) {
      toast('error', `粘贴失败: ${/** @type {any} */ (err).message}`)
    } finally {
      busy.value = false
    }
  }

  /**
   * 将指定封面设为默认显示。
   * @param {{ rel: string, path: string }} c 封面条目
   */
  async function onSetDefault(c) {
    const model = selectedModel.value
    if (!model || isDefault(c)) return
    busy.value = true
    try {
      await setDefaultCover(model.id, c.rel)
    } catch (err) {
      toast('error', `设置默认封面失败: ${/** @type {any} */ (err).message}`)
    } finally {
      busy.value = false
    }
  }

  /**
   * 删除指定封面（需确认；默认封面被删时自动回退到下一张）。
   * @param {{ rel: string, path: string }} c 封面条目
   */
  async function onDeleteCover(c) {
    const model = selectedModel.value
    if (!model) return
    if (!(await confirmDialog('确定删除这张预览图吗？该操作不可恢复。'))) return
    busy.value = true
    try {
      await deleteCover(model.id, c.rel)
    } catch (err) {
      toast('error', `删除封面失败: ${/** @type {any} */ (err).message}`)
    } finally {
      busy.value = false
    }
  }

  async function onUploadCover() {
    const model = selectedModel.value
    if (!model) return
    busy.value = true
    try {
      await uploadCover(model.id)
    } catch (err) {
      toast('error', `封面上传失败: ${/** @type {any} */ (err).message}`)
    } finally {
      busy.value = false
    }
  }

  /** 一键移除全部示例图（需确认；物理文件与封面记录一并删除，不可恢复） */
  async function onClearAllCovers() {
    const model = selectedModel.value
    const count = model?.covers?.length || 0
    if (!model || count === 0) return
    const ok = await confirmDialog(
      `确定移除全部 ${count} 张示例图吗？图片文件将被删除，该操作不可恢复。`,
    )
    if (!ok) return
    busy.value = true
    try {
      await clearCovers(model.id)
    } catch (err) {
      toast('error', `移除示例图失败: ${/** @type {any} */ (err).message}`)
    } finally {
      busy.value = false
    }
  }

  /** 全局粘贴事件：详情页打开且剪贴板内容为图片时，走添加预览图流程（C1 自父组件迁移） */
  /** @param {ClipboardEvent} e 粘贴事件 */
  function onWindowPaste(e) {
    if (!selectedModel.value) return
    const items = Array.from(e.clipboardData?.items || [])
    if (items.some((it) => it.type.startsWith('image/'))) {
      e.preventDefault()
      onPasteCover()
    }
  }

  onMounted(() => {
    window.addEventListener('paste', onWindowPaste)
  })
  onBeforeUnmount(() => {
    window.removeEventListener('paste', onWindowPaste)
  })

  return {
    busy,
    galleryOpen,
    galleryIndex,
    openGallery,
    dropActive,
    onDragOver,
    onDragLeave,
    onDropCover,
    info,
    covers,
    coverSrc,
    coverError,
    failedThumbs,
    isDefault,
    onPasteCover,
    onSetDefault,
    onDeleteCover,
    onUploadCover,
    onClearAllCovers,
  }
}
