<script setup>
import CoverGallery from './CoverGallery.vue'
import { coverImageUrl, selectedModel } from '../../store/appStore'
import { useCoverPanel } from '../../composables/useCoverPanel'

/**
 * 封面管理面板（C1 自 ModelDetail.vue 左侧列拆出）：
 * 大图预览（拖拽导入/上传/粘贴，点击进入全屏画廊）、多封面缩略图网格（设默认/删除）。
 * 面板自持封面域状态（拖拽悬停/加载失败标记/操作忙），经 store 函数直连主进程。
 * O8：封面状态与操作编排收敛于 composables/useCoverPanel.js，本组件仅保留视图。
 */

const {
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
} = useCoverPanel()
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
