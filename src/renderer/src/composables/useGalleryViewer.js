import { computed, ref } from 'vue'

/**
 * 画廊视口变换逻辑（O8 自 CoverGallery.vue 抽出）：
 * 缩放（0.2x–8x，以指针为锚点）/ 平移（指针捕获拖拽）/ 90° 步进旋转
 * 与双击缩放切换，仅维护查看态（不写回封面文件）。
 *
 * @param {import('vue').Ref<HTMLElement | null>} stageEl 舞台容器引用
 */
export function useGalleryViewer(stageEl) {
  const MIN_SCALE = 0.2
  const MAX_SCALE = 8
  const scale = ref(1)
  const tx = ref(0)
  const ty = ref(0)
  /** 查看态旋转角（0/90/180/270，顺时针为正）：切图与复位时归零 */
  const rotation = ref(0)
  const dragging = ref(false)

  function resetView() {
    scale.value = 1
    tx.value = 0
    ty.value = 0
    rotation.value = 0
  }

  /**
   * 90° 步进旋转：仅作用于查看态，不修改磁盘上的封面文件。
   * @param {number} step 方向（1 顺时针 / -1 逆时针）
   */
  function rotate(step) {
    rotation.value = (rotation.value + step * 90 + 360) % 360
  }

  /** 工具栏状态文案（缩放百分比；有旋转时追加角度，避免模板内嵌条件文本） */
  const zoomLabel = computed(() => {
    const pct = `${Math.round(scale.value * 100)}%`
    return rotation.value ? `${pct} · ${rotation.value}°` : pct
  })

  /**
   * 以 (cx, cy)（相对舞台中心）为锚点缩放：锚点下的图像内容保持不动。
   * img 经 flex 居中、transform-origin 为元素中心，translate 在父坐标系
   * 作用于 scale 之后（CSS 变换右往左应用），故锚点公式成立。
   * @param {number} cx 锚点相对舞台中心的 X 偏移
   * @param {number} cy 锚点相对舞台中心的 Y 偏移
   * @param {number} next 目标缩放倍数
   */
  function zoomAt(cx, cy, next) {
    const clamped = Math.min(MAX_SCALE, Math.max(MIN_SCALE, next))
    if (clamped === scale.value) return
    const k = clamped / scale.value
    tx.value = cx - (cx - tx.value) * k
    ty.value = cy - (cy - ty.value) * k
    scale.value = clamped
  }

  /**
   * 事件位置换算为相对舞台中心的坐标。
   * @param {MouseEvent | WheelEvent} e 指针/滚轮事件
   * @returns {{ cx: number, cy: number }} 相对舞台中心偏移
   */
  function stagePoint(e) {
    const rect = stageEl.value?.getBoundingClientRect()
    if (!rect) return { cx: 0, cy: 0 }
    return {
      cx: e.clientX - (rect.left + rect.width / 2),
      cy: e.clientY - (rect.top + rect.height / 2),
    }
  }

  /**
   * 滚轮缩放：以光标为锚点，向上放大、向下缩小。
   * @param {WheelEvent} e 滚轮事件
   */
  function onWheel(e) {
    e.preventDefault()
    const { cx, cy } = stagePoint(e)
    zoomAt(cx, cy, scale.value * (e.deltaY < 0 ? 1.15 : 1 / 1.15))
  }

  /**
   * 双击：适应（1x）与放大（2.5x，以光标为锚）互切。
   * @param {MouseEvent} e 双击事件
   */
  function onDblClick(e) {
    e.preventDefault()
    if (scale.value > 1.01) {
      resetView()
    } else {
      const { cx, cy } = stagePoint(e)
      zoomAt(cx, cy, 2.5)
    }
  }

  /* 拖拽平移（指针捕获：拖出窗口手势不中断） */
  /** @type {{ x: number, y: number, tx: number, ty: number } | null} */
  let dragStart = null

  /** @param {PointerEvent} e 指针按下事件 */
  function onPointerDown(e) {
    if (e.button !== 0) return
    // 工具栏/导航按钮不启动拖拽（保留点击语义）
    if (/** @type {HTMLElement} */ (e.target).closest('.gallery-btn')) return
    e.preventDefault()
    dragging.value = true
    dragStart = { x: e.clientX, y: e.clientY, tx: tx.value, ty: ty.value }
    // 指针已释放（如 pointercancel 后的残留事件）时捕获会抛 NotFoundError，
    // 仅降级为无捕获拖拽，不中断手势
    try {
      stageEl.value?.setPointerCapture?.(e.pointerId)
    } catch {
      /* 忽略：浏览器不支持或指针已失效 */
    }
  }

  /** @param {PointerEvent} e 指针移动事件 */
  function onPointerMove(e) {
    if (!dragStart) return
    tx.value = dragStart.tx + (e.clientX - dragStart.x)
    ty.value = dragStart.ty + (e.clientY - dragStart.y)
  }

  function onPointerUp() {
    dragStart = null
    dragging.value = false
  }

  return {
    scale,
    tx,
    ty,
    rotation,
    dragging,
    zoomLabel,
    resetView,
    rotate,
    zoomAt,
    onWheel,
    onDblClick,
    onPointerDown,
    onPointerMove,
    onPointerUp,
  }
}
