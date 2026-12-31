<script setup>
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useDialogFocus } from '../../composables/useDialogFocus'
import { useGalleryViewer } from '../../composables/useGalleryViewer'
import { coverImageUrl, state } from '../../store/appStore'

/**
 * 全屏画廊模式：详情页预览图的全屏浏览层（Teleport 到 body）。
 * - 缩放/平移/旋转（O8）：视口变换（滚轮/按钮/双击/拖拽/90° 步进）收敛于
 *   composables/useGalleryViewer.js，本组件只负责图片切换与键盘映射；
 * - 切换：← → 方向键 / 两侧按钮，相邻图自动预加载避免白闪；
 * - 快捷键：Esc 关闭（模态栈派发）、Delete 删除当前、D 设为默认、+/-/0 缩放、
 *   R 旋转（Shift+R 反向）；Ctrl/Meta/Alt 组合键让位浏览器与系统；
 *   键盘经 window 捕获阶段监听并阻断冒泡——Esc 不会穿透关闭详情页（F1），
 *   删除确认层可见时整键让位（与详情页同一约定）；
 * - 焦点：挂载即记录触发元素并移入容器（useDialogFocus），Tab 在画廊控件内
 *   首末循环不穿透遮罩，关闭（卸载）时焦点归还触发元素；
 * - 层级 --z-gallery（详情之上、Toast/确认层之下），删除确认与提示正常置顶。
 */

const props = defineProps({
  covers: { type: Array, required: true }, // [{ rel, path, url? }]（url 可缺省，经 coverImageUrl 派生）
  defaultPath: { type: String, default: '' },
  initialIndex: { type: Number, default: 0 },
  busy: { type: Boolean, default: false },
})

const emit = defineEmits(['close', 'set-default', 'delete'])

/* ---------------- 焦点管理（O10：模态焦点陷阱 + 关闭归还触发元素） ---------------- */

// 挂载即打开态：Esc 关闭经模态栈派发（P0-1），确认层位于栈顶时 LIFO 让位
const {
  containerRef: stageEl,
  focusIn,
  onContainerKeydown,
} = useDialogFocus({
  onClose: () => emit('close'),
})

/* ---------------- 缩放/平移/旋转（O8：视口变换收敛于 useGalleryViewer） ---------------- */

const {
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
} = useGalleryViewer(stageEl)

/* ---------------- 当前图片与切换 ---------------- */

const index = ref(
  Math.min(
    Math.max(0, props.initialIndex),
    Math.max(0, props.covers.length - 1),
  ),
)
const current = computed(() => props.covers[index.value] || null)
const isDefault = computed(
  () => current.value !== null && current.value.path === props.defaultPath,
)

/** 加载失败的图片 path（展示失效占位，不阻断切换浏览） */
const failedPaths = ref(new Set())

function onImgError(path) {
  failedPaths.value = new Set([...failedPaths.value, path])
}

/** 循环切换（单图时无操作） */
function go(step) {
  const n = props.covers.length
  if (n < 2) return
  index.value = (index.value + step + n) % n
}

// 切换图片：复位视口并预加载新邻居
watch(index, () => {
  resetView()
  preloadAround()
})

// 封面集合变化（画廊内删除/详情页增删）：钳制索引；删空时关闭画廊
watch(
  () => props.covers.map((c) => c.path).join('|'),
  () => {
    failedPaths.value = new Set()
    if (props.covers.length === 0) {
      emit('close')
      return
    }
    if (index.value >= props.covers.length)
      index.value = props.covers.length - 1
    preloadAround()
  },
)

/** 预加载相邻图片（本地文件加载快，但多 MB 原图解码仍需时间）。
 * OPT-PAYLOAD：瘦身条目无 url 字段，经 coverImageUrl 由 path 派生 */
function preloadAround() {
  const n = props.covers.length
  if (n < 2) return
  for (const step of [-1, 1]) {
    const c = props.covers[(index.value + step + n) % n]
    if (c) new Image().src = coverImageUrl(c)
  }
}

/* ---------------- 快捷键（捕获阶段 + 阻断冒泡） ----------------
 * Esc 关闭已归属模态栈（P0-1）：确认层打开时位于栈顶，LIFO 让位；
 * 此处仅保留方向键/删除/设默认/缩放/旋转等画廊专属快捷键 */

function onKeydown(e) {
  // 确认层（删除确认）可见时整键让位（F1：模态确认期间底层不得响应）
  if (state.confirm.visible) return
  // 组合键（Ctrl/Meta/Alt）不归属画廊快捷键：Ctrl+D / Alt+0 等让位
  // 浏览器与系统语义，且不拦截、不阻断（继续传播给底层监听）
  if (e.ctrlKey || e.metaKey || e.altKey) return
  switch (e.key) {
    case 'ArrowLeft':
    case 'ArrowUp':
      e.preventDefault()
      e.stopPropagation()
      go(-1)
      break
    case 'ArrowRight':
    case 'ArrowDown':
      e.preventDefault()
      e.stopPropagation()
      go(1)
      break
    case 'Delete':
      if (!props.busy && current.value) {
        e.preventDefault()
        e.stopPropagation()
        emit('delete', current.value)
      }
      break
    case 'd':
    case 'D':
      if (!props.busy && current.value && !isDefault.value) {
        e.preventDefault()
        e.stopPropagation()
        emit('set-default', current.value)
      }
      break
    case '+':
    case '=':
      e.preventDefault()
      e.stopPropagation()
      zoomAt(0, 0, scale.value * 1.25)
      break
    case '-':
      e.preventDefault()
      e.stopPropagation()
      zoomAt(0, 0, scale.value / 1.25)
      break
    case '0':
      e.preventDefault()
      e.stopPropagation()
      resetView()
      break
    case 'r':
    case 'R':
      // 旋转查看（O8）：Shift+R 逆时针，R 顺时针
      e.preventDefault()
      e.stopPropagation()
      rotate(e.shiftKey ? -1 : 1)
      break
  }
}

onMounted(() => {
  window.addEventListener('keydown', onKeydown, { capture: true })
  preloadAround()
  // 挂载即打开态：记录触发元素并移焦点入画廊——避免 Enter/Space 触发
  // 详情页上的残留焦点按钮；卸载（关闭画廊）时由 composable 归还焦点
  focusIn()
})

onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKeydown, { capture: true })
})
</script>

<template>
  <Teleport to="body">
    <div
      ref="stageEl"
      class="gallery-overlay"
      tabindex="-1"
      role="dialog"
      aria-modal="true"
      aria-label="封面全屏画廊"
      @wheel="onWheel"
      @dblclick="onDblClick"
      @keydown="onContainerKeydown"
      @pointerdown="onPointerDown"
      @pointermove="onPointerMove"
      @pointerup="onPointerUp"
      @pointercancel="onPointerUp"
    >
      <!-- 图片层：flex 居中，transform 承载缩放/平移 -->
      <div class="gallery-stage">
        <img
          v-if="current && !failedPaths.has(current.path)"
          :key="current.path"
          :src="coverImageUrl(current)"
          :alt="`预览图 ${index + 1}`"
          class="gallery-img"
          :class="{ grabbing: dragging }"
          :style="{
            transform: `translate(${tx}px, ${ty}px) scale(${scale}) rotate(${rotation}deg)`,
          }"
          draggable="false"
          @error="onImgError(current.path)"
        />
        <div v-else-if="current" class="gallery-missing">图片已失效</div>
      </div>

      <!-- 顶部：索引 + 关闭 -->
      <div class="gallery-top">
        <span class="gallery-index">{{ index + 1 }} / {{ covers.length }}</span>
        <button
          class="gallery-btn gallery-close"
          title="关闭（Esc）"
          aria-label="关闭画廊"
          @click="emit('close')"
        >
          <svg
            viewBox="0 0 16 16"
            width="14"
            height="14"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
            aria-hidden="true"
          >
            <path d="M4 4l8 8M12 4l-8 8" />
          </svg>
        </button>
      </div>

      <!-- 左右切换（多图时） -->
      <template v-if="covers.length > 1">
        <button
          class="gallery-btn gallery-nav prev"
          title="上一张（←）"
          aria-label="上一张"
          @click="go(-1)"
        >
          <svg
            viewBox="0 0 16 16"
            width="18"
            height="18"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <path d="M10 3L5 8l5 5" />
          </svg>
        </button>
        <button
          class="gallery-btn gallery-nav next"
          title="下一张（→）"
          aria-label="下一张"
          @click="go(1)"
        >
          <svg
            viewBox="0 0 16 16"
            width="18"
            height="18"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <path d="M6 3l5 5-5 5" />
          </svg>
        </button>
      </template>

      <!-- 底部工具栏：缩放控制 + 设默认 + 删除 -->
      <div class="gallery-toolbar">
        <button
          class="gallery-btn"
          title="缩小（-）"
          aria-label="缩小"
          @click="zoomAt(0, 0, scale / 1.25)"
        >
          <svg
            viewBox="0 0 16 16"
            width="14"
            height="14"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
            aria-hidden="true"
          >
            <path d="M3 8h10" />
          </svg>
        </button>
        <span
          class="gallery-zoom"
          title="滚轮缩放；双击图片在适应与 2.5 倍间切换"
          >{{ zoomLabel }}</span
        >
        <button
          class="gallery-btn"
          title="放大（+）"
          aria-label="放大"
          @click="zoomAt(0, 0, scale * 1.25)"
        >
          <svg
            viewBox="0 0 16 16"
            width="14"
            height="14"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
            aria-hidden="true"
          >
            <path d="M8 3v10M3 8h10" />
          </svg>
        </button>
        <button
          class="gallery-btn gallery-text-btn"
          title="逆时针旋转 90°（Shift+R）"
          @click="rotate(-1)"
        >
          ↺ 90°
        </button>
        <button
          class="gallery-btn gallery-text-btn"
          title="顺时针旋转 90°（R）"
          @click="rotate(1)"
        >
          ↻ 90°
        </button>
        <button
          class="gallery-btn gallery-text-btn"
          title="复位缩放、平移与旋转（0）"
          @click="resetView"
        >
          复位
        </button>
        <span class="gallery-sep" aria-hidden="true"></span>
        <button
          class="gallery-btn gallery-text-btn"
          :disabled="busy || isDefault"
          :title="isDefault ? '当前已是默认显示' : '设为默认显示（D）'"
          @click="emit('set-default', current)"
        >
          {{ isDefault ? '默认显示' : '设为默认' }}
        </button>
        <button
          class="gallery-btn gallery-text-btn gallery-danger"
          :disabled="busy"
          title="删除这张预览图（Delete）"
          @click="emit('delete', current)"
        >
          删除
        </button>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.gallery-overlay {
  position: fixed;
  /* 标题栏以下（保持窗口控制可达，与确认层同一约定） */
  top: var(--titlebar-height);
  left: 0;
  right: 0;
  bottom: 0;
  z-index: var(--z-gallery);
  background: color-mix(in srgb, var(--bg) 82%, #000 18%);
  backdrop-filter: blur(10px);
  -webkit-backdrop-filter: blur(10px);
  outline: none;
  user-select: none;
  overflow: hidden;
}

.gallery-stage {
  position: absolute;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  overflow: hidden;
}

.gallery-img {
  max-width: 100%;
  max-height: 100%;
  object-fit: contain;
  cursor: grab;
  /* 缩放/平移由滚轮与拖拽连续驱动，不做过渡（逐帧赋值反而拖影） */
  will-change: transform;
}

.gallery-img.grabbing {
  cursor: grabbing;
}

.gallery-missing {
  color: var(--text-muted);
  font-size: var(--font-md);
}

/* ---------- 悬浮控件：磨砂底压图，hover 提亮 ---------- */
.gallery-btn {
  border: 1px solid var(--glass-border);
  border-radius: var(--radius-md);
  background: var(--overlay-thumb);
  backdrop-filter: blur(8px);
  -webkit-backdrop-filter: blur(8px);
  color: #fff;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 8px;
  transition:
    background var(--dur-fast) var(--ease-out),
    border-color var(--dur-fast) var(--ease-out),
    opacity var(--dur-fast) var(--ease-out);
}

.gallery-btn:hover:not(:disabled) {
  background: color-mix(in srgb, var(--accent) 45%, var(--overlay-thumb));
  border-color: var(--accent);
}

.gallery-btn:disabled {
  opacity: 0.45;
  cursor: default;
}

.gallery-btn:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 1px;
}

.gallery-top {
  position: absolute;
  top: 14px;
  left: 16px;
  right: 16px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  pointer-events: none;
}

.gallery-top > * {
  pointer-events: auto;
}

.gallery-index {
  font-size: var(--font-xs);
  color: #fff;
  background: var(--overlay-thumb);
  border: 1px solid var(--glass-border);
  border-radius: var(--radius-full);
  padding: 4px 12px;
}

.gallery-nav {
  position: absolute;
  top: 50%;
  transform: translateY(-50%);
  width: 44px;
  height: 44px;
  border-radius: 50%;
}

.gallery-nav.prev {
  left: 16px;
}

.gallery-nav.next {
  right: 16px;
}

.gallery-toolbar {
  position: absolute;
  bottom: 18px;
  left: 50%;
  transform: translateX(-50%);
  display: flex;
  align-items: center;
  gap: 8px;
  background: var(--overlay-thumb);
  border: 1px solid var(--glass-border);
  border-radius: var(--radius-lg);
  padding: 8px 10px;
  backdrop-filter: blur(10px);
  -webkit-backdrop-filter: blur(10px);
}

/* 工具栏内按钮去底（容器已是磨砂底） */
.gallery-toolbar .gallery-btn {
  background: transparent;
  border-color: transparent;
}

.gallery-toolbar .gallery-btn:hover:not(:disabled) {
  background: color-mix(in srgb, var(--accent) 35%, transparent);
}

.gallery-zoom {
  min-width: 46px;
  text-align: center;
  font-size: var(--font-xs);
  color: #fff;
  font-variant-numeric: tabular-nums;
}

.gallery-text-btn {
  font-size: var(--font-xs);
  padding: 8px 12px;
  white-space: nowrap;
}

.gallery-sep {
  width: 1px;
  height: 18px;
  background: var(--glass-border-bright);
}

.gallery-danger:hover:not(:disabled) {
  background: color-mix(in srgb, var(--danger) 45%, transparent);
  border-color: var(--danger);
}
</style>
