<script setup>
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import CoverGallery from './CoverGallery.vue'
import { isTauriRuntime } from '../../api/platform'
import { subscribeTauriDragDrop } from '../../api/drag-drop'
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
} from '../../store/appStore'

/**
 * 封面管理面板（C1 自 ModelDetail.vue 左侧列拆出）：
 * 大图预览（拖拽导入/上传/粘贴，点击进入全屏画廊）、多封面缩略图网格（设默认/删除）。
 * 面板自持封面域状态（拖拽悬停/加载失败标记/操作忙），经 store 函数直连主进程。
 */

const busy = ref(false)

/* ---------------- 全屏画廊 ---------------- */

const galleryOpen = ref(false)
const galleryIndex = ref(0)

/** 点击大图进入全屏画廊：从当前默认封面位置开始浏览 */
function openGallery() {
  const list = covers.value
  if (list.length === 0) return
  const idx = list.findIndex((c) => c.path === selectedModel.value?.cover)
  galleryIndex.value = idx >= 0 ? idx : 0
  galleryOpen.value = true
}

/** 拖拽悬停高亮 */
const dropActive = ref(false)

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
    toast('error', `封面导入失败: ${err.message}`)
  } finally {
    busy.value = false
  }
}

async function onDropCover(e) {
  dropActive.value = false
  const model = selectedModel.value
  if (!model) return
  const files = Array.from(e.dataTransfer?.files || [])
  if (files.length === 0) return
  e.preventDefault()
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

/** 多封面列表（{ rel, path, url }），首页卡片默认显示其中的默认封面 */
const covers = computed(() => selectedModel.value?.covers || [])

/**
 * 大图预览源：优先取当前默认封面的原图 URL（covers 列表携带 path/url）。
 * 不用 coverUrl：缩略图后台生成完成后 coverUrl 会被替换为缩略图 URL，
 * 大图若跟随会从高清降质为 640px；原图 URL 稳定不变，也无需防缓存参数
 *（封面文件均为时间戳命名，内容变化必伴随 URL 变化）。
 */
const coverSrc = computed(() => {
  const m = selectedModel.value
  if (!m) return ''
  const def = (m.covers || []).find((c) => c.path === m.cover)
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
  () => covers.value.map((c) => c.path).join('|'),
  () => {
    failedThumbs.value = new Set()
  },
)

/** 封面是否为默认显示（与模型当前默认封面路径比对） */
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
    toast('error', `粘贴失败: ${err.message}`)
  } finally {
    busy.value = false
  }
}

/** 将指定封面设为默认显示 */
async function onSetDefault(c) {
  const model = selectedModel.value
  if (!model || isDefault(c)) return
  busy.value = true
  try {
    await setDefaultCover(model.id, c.rel)
  } catch (err) {
    toast('error', `设置默认封面失败: ${err.message}`)
  } finally {
    busy.value = false
  }
}

/** 删除指定封面（需确认；默认封面被删时自动回退到下一张） */
async function onDeleteCover(c) {
  const model = selectedModel.value
  if (!model) return
  if (!(await confirmDialog('确定删除这张预览图吗？该操作不可恢复。'))) return
  busy.value = true
  try {
    await deleteCover(model.id, c.rel)
  } catch (err) {
    toast('error', `删除封面失败: ${err.message}`)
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
    toast('error', `封面上传失败: ${err.message}`)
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
    toast('error', `移除示例图失败: ${err.message}`)
  } finally {
    busy.value = false
  }
}

/** 全局粘贴事件：详情页打开且剪贴板内容为图片时，走添加预览图流程（C1 自父组件迁移） */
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
</script>

<template>
  <div v-if="selectedModel" class="detail-cover-col">
    <div
      class="detail-cover"
      data-drop-images
      :class="{ 'drop-active': dropActive, 'can-zoom': covers.length > 0 }"
      :title="
        covers.length > 0
          ? '点击进入全屏画廊；也可直接拖入图片文件作为预览图'
          : '可直接拖入图片文件作为预览图'
      "
      @dragover="onDragOver"
      @dragleave="onDragLeave"
      @drop="onDropCover"
      @click="openGallery"
    >
      <img
        v-if="coverSrc && !coverError"
        :src="coverSrc"
        :alt="selectedModel.name"
        draggable="false"
        @error="coverError = true"
      />
      <div v-else class="cover-placeholder">
        <span class="cover-ext">{{ selectedModel.ext }}</span>
      </div>
      <span class="type-badge" :style="{ background: info.color }">{{
        info.label
      }}</span>
      <span v-if="dropActive" class="drop-hint">松开导入</span>
    </div>
    <!-- 上传/粘贴两按钮并排，压缩纵向空间 -->
    <div class="cover-actions">
      <button class="btn btn-primary" :disabled="busy" @click="onUploadCover">
        {{ covers.length ? '上传图片' : '上传封面图片' }}
      </button>
      <button class="btn" :disabled="busy" @click="onPasteCover">
        粘贴 (Ctrl+V)
      </button>
    </div>
    <p class="cover-hint">
      也可直接拖入图片文件；支持 png / jpg / webp / gif / bmp
      多张预览图，点击缩略图设为默认显示
    </p>

    <!-- 多封面缩略图区：头部计数 + 一键移除全部 -->
    <div v-if="covers.length" class="thumbs-section">
      <div class="thumbs-head">
        <span class="thumbs-count">{{ covers.length }} 张预览图</span>
        <button
          class="thumbs-clear"
          type="button"
          :disabled="busy"
          title="移除全部示例图（图片文件一并删除，不可恢复）"
          @click="onClearAllCovers"
        >
          移除全部
        </button>
      </div>
      <div class="cover-thumbs">
        <div
          v-for="c in covers"
          :key="c.path"
          class="cover-thumb"
          :class="{ active: isDefault(c) }"
          :title="isDefault(c) ? '当前默认显示' : '点击设为默认显示'"
          @click="onSetDefault(c)"
        >
          <img
            v-if="!failedThumbs.has(c.path)"
            :src="coverImageUrl(c)"
            alt="预览图"
            loading="lazy"
            draggable="false"
            @error="failedThumbs.add(c.path)"
          />
          <span v-else class="thumb-missing">已失效</span>
          <span v-if="isDefault(c)" class="thumb-badge">默认</span>
          <button
            class="thumb-delete"
            title="删除这张预览图"
            aria-label="删除这张预览图"
            type="button"
            @click.stop="onDeleteCover(c)"
          >
            <svg
              viewBox="0 0 16 16"
              width="9"
              height="9"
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
      </div>
    </div>

    <!-- 全屏画廊：删除/设默认复用面板既有动作（含确认与 busy） -->
    <CoverGallery
      v-if="galleryOpen && covers.length > 0"
      :covers="covers"
      :default-path="selectedModel.cover"
      :initial-index="galleryIndex"
      :busy="busy"
      @close="galleryOpen = false"
      @set-default="onSetDefault"
      @delete="onDeleteCover"
    />
  </div>
</template>

<style scoped>
/* 左侧封面列 */
.detail-cover-col {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
}

.detail-cover {
  position: relative;
  aspect-ratio: 1;
  border-radius: var(--radius-md);
  overflow: hidden;
  border: 1px solid var(--glass-border);
  background: color-mix(in srgb, var(--bg) 55%, transparent);
  box-shadow: 0 6px 24px rgba(0, 0, 0, 0.25);
}

.detail-cover img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}

/* 有封面可浏览时：大图给出可进入画廊的放大镜指针 */
.detail-cover.can-zoom img {
  cursor: zoom-in;
}

/* 封面占位（.cover-placeholder/.cover-ext）为 main.css 公共类 */

.type-badge {
  position: absolute;
  top: 10px;
  left: 10px;
  font-size: 11px;
  font-weight: 600;
  color: var(--on-bright);
  padding: 3px 12px;
  border-radius: var(--radius-full);
}

/* 拖拽导入封面：悬停高亮 + 提示 */
.detail-cover.drop-active {
  border: 2px dashed var(--accent);
}

.drop-hint {
  position: absolute;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--overlay-thumb);
  color: #fff;
  font-size: var(--font-md);
  font-weight: 600;
  pointer-events: none;
}

/* 上传/粘贴按钮：两列并排等宽 */
.cover-actions {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 8px;
}

.cover-hint {
  font-size: 11px;
  color: var(--text-muted);
  line-height: 1.6;
}

/* 多封面缩略图区：头部计数 + 一键移除 */
.thumbs-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
}

.thumbs-count {
  font-size: 11px;
  color: var(--text-muted);
}

.thumbs-clear {
  border: none;
  background: transparent;
  color: var(--text-muted);
  font-size: 11px;
  padding: 2px 6px;
  border-radius: var(--radius-sm);
  cursor: pointer;
  transition:
    color var(--dur-fast) var(--ease-out),
    background var(--dur-fast) var(--ease-out);
}

.thumbs-clear:hover:not(:disabled) {
  color: var(--danger);
  background: color-mix(in srgb, var(--danger) 8%, transparent);
}

.thumbs-clear:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

/* 多封面缩略图网格 */
.cover-thumbs {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(72px, 1fr));
  gap: 8px;
}

.cover-thumb {
  position: relative;
  aspect-ratio: 1;
  border-radius: var(--radius-md);
  overflow: hidden;
  border: 1px solid var(--glass-border);
  background: var(--bg);
  cursor: pointer;
  transition:
    border-color var(--dur-fast) var(--ease-out),
    transform var(--dur-fast) var(--ease-out),
    box-shadow var(--dur-fast) var(--ease-out);
}

.cover-thumb:hover {
  border-color: var(--accent);
  transform: translateY(-1px);
}

.cover-thumb.active {
  border: 2px solid var(--accent);
}

.cover-thumb img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}

/* 加载失效的缩略图占位 */
.thumb-missing {
  position: absolute;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 11px;
  color: var(--text-muted);
  background: repeating-linear-gradient(
    45deg,
    var(--bg) 0 8px,
    var(--bg-card) 8px 16px
  );
}

.thumb-badge {
  position: absolute;
  right: 4px;
  bottom: 4px;
  font-size: 10px;
  font-weight: 600;
  color: var(--on-bright);
  background: var(--accent);
  border-radius: var(--radius-full);
  padding: 1px 7px;
  opacity: 0.95;
}

/* 封面删除按钮：悬停缩略图时显示在左上角 */
.thumb-delete {
  position: absolute;
  top: 4px;
  left: 4px;
  width: 18px;
  height: 18px;
  border: none;
  border-radius: 50%;
  background: var(--overlay-thumb);
  color: #fff;
  font-size: 10px;
  line-height: 1;
  padding: 0;
  cursor: pointer;
  display: flex;
  align-items: center;
  justify-content: center;
  /* 键盘可达（OPT-2）：以透明度替代 display:none——后者会移出 Tab 序列；
     隐藏态同时屏蔽指针事件，保持既有点击语义（隐藏时点击该区域仍作用于
     缩略图本身的「设为默认」）；悬停或键盘聚焦（:focus-visible）时显现并可交互 */
  opacity: 0;
  pointer-events: none;
  transition: opacity var(--dur-fast) var(--ease-out);
}

.cover-thumb:hover .thumb-delete,
.thumb-delete:focus-visible {
  opacity: 1;
  pointer-events: auto;
}

.thumb-delete:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 1px;
}

.thumb-delete:hover {
  background: var(--danger);
}
</style>
