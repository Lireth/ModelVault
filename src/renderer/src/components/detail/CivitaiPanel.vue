<script setup>
import { MAX_IMPORT_IMAGES } from '../../../../shared/app-enums'
import { state } from '../../store/appStore'
import { useCivitaiPanel } from '../../composables/useCivitaiPanel'

/**
 * Civitai 在线识别面板（详情页）：
 * - 识别：按文件 SHA256 经 Civitai API 反查模型版本，成功时在详情页展示
 *   模型页链接（外链经主进程白名单拉起系统浏览器）；
 * - 一键补全：仅填充空缺的触发词/备注（主进程保证不覆盖用户标注）；
 * - 示例图采集：展示识别到的示例图（勾选后一键导入为模型封面，
 *   下载与落盘均在主进程，仅放行 Civitai CDN 白名单域名）。
 * 功能开关由设置页 civitaiEnabled 控制（关闭时整个面板隐藏）。
 * 识别/补全结果写入主进程元数据并同步到本地列表；列表元素替换会触发
 * 父组件表单重填（表单无脏编辑时），无需再上抛事件。
 * O8：状态机与请求编排收敛于 composables/useCivitaiPanel.js，本组件仅保留视图。
 */

const {
  lastResult,
  identifying,
  completing,
  importing,
  model,
  identified,
  modelWarmup,
  hashProgressText,
  images,
  videos,
  activeVideo,
  imagesLoaded,
  showImages,
  selectedUrls,
  selectedCount,
  thumbSrc,
  videoSrc,
  openVideo,
  closeVideo,
  onIdentify,
  loadImages,
  onComplete,
  toggleImage,
  selectAll,
  clearSelection,
  importSelected,
} = useCivitaiPanel()
</script>

<template>
  <div v-if="state.settings.civitaiEnabled" class="civitai-panel">
    <div class="civitai-head">
      <span class="civitai-title">Civitai 识别</span>
    </div>

    <!-- 已识别：展示模型页链接 + 一键补全 -->
    <template v-if="identified">
      <a
        class="civitai-link"
        :href="model.civitaiUrl"
        target="_blank"
        rel="noopener noreferrer"
        :title="`${model.civitaiUrl}（点击在浏览器打开）`"
        >在 Civitai 打开模型页 ↗</a
      >
      <div class="civitai-actions">
        <button
          class="btn btn-primary"
          type="button"
          :disabled="completing || identifying || importing"
          :title="
            model.triggerWords || model.note
              ? '仅填充空缺的触发词与备注，不覆盖已有内容'
              : '从 Civitai 拉取触发词与描述填充空缺字段'
          "
          @click="onComplete"
        >
          {{ completing ? '补全中…' : '一键补全' }}
        </button>
        <button
          class="btn"
          type="button"
          :disabled="identifying || importing"
          @click="showImages ? (showImages = false) : loadImages()"
        >
          {{ showImages ? '收起示例图' : '示例图采集' }}
        </button>
      </div>

      <!-- 示例图采集：勾选后一键导入为模型封面 -->
      <template v-if="showImages">
        <div v-if="identifying && !imagesLoaded" class="civitai-hint">
          正在获取示例媒体列表…
        </div>
        <template v-else-if="images.length > 0 || videos.length > 0">
          <div v-if="images.length > 0" class="civitai-img-grid">
            <label
              v-for="img in images"
              :key="img.url"
              class="civitai-img-item"
              :class="{ checked: selectedUrls.has(img.url) }"
              :title="`${img.width} × ${img.height}${img.nsfw ? '（NSFW）' : ''}`"
            >
              <input
                type="checkbox"
                :checked="selectedUrls.has(img.url)"
                @change="toggleImage(img.url)"
              />
              <img
                :src="thumbSrc(img.url)"
                loading="lazy"
                :class="{ nsfw: img.nsfw }"
                alt=""
              />
              <span v-if="img.nsfw" class="civitai-nsfw-badge">NSFW</span>
            </label>
          </div>
          <!-- 示例视频（FN-02）：点击经 civimg 流式代理在线播放，不导入为封面 -->
          <div v-if="videos.length > 0" class="civitai-video-section">
            <span class="civitai-hint">示例视频（{{ videos.length }}）</span>
            <div class="civitai-video-grid">
              <button
                v-for="video in videos"
                :key="video.url"
                class="civitai-video-item"
                type="button"
                :title="`${video.width} × ${video.height}${video.nsfw ? '（NSFW）' : ''}（点击播放）`"
                @click="openVideo(video)"
              >
                <img
                  v-if="video.thumbnailUrl"
                  :src="thumbSrc(video.thumbnailUrl)"
                  loading="lazy"
                  :class="{ nsfw: video.nsfw }"
                  alt=""
                />
                <span v-else class="civitai-video-play">▶</span>
                <span class="civitai-video-size"
                  >{{ video.width }} × {{ video.height }}</span
                >
              </button>
            </div>
          </div>
          <div v-if="images.length > 0" class="civitai-actions">
            <button
              class="btn"
              type="button"
              :disabled="importing"
              @click="selectAll"
            >
              全选
            </button>
            <button
              class="btn"
              type="button"
              :disabled="importing || selectedCount === 0"
              @click="clearSelection"
            >
              清空
            </button>
            <button
              class="btn btn-primary"
              type="button"
              :disabled="importing || selectedCount === 0"
              :title="`下载勾选的 ${selectedCount} 张图片并添加为模型示例图`"
              @click="importSelected"
            >
              {{ importing ? '导入中…' : `添加所选示例图（${selectedCount}）` }}
            </button>
          </div>
          <span v-if="images.length > 0" class="civitai-hint"
            >导入的图片会追加到模型封面列表（单次最多
            {{ MAX_IMPORT_IMAGES }} 张）</span
          >
        </template>
        <div v-else class="civitai-hint">该模型版本暂无示例图或视频</div>
      </template>
    </template>

    <!-- 未识别：识别入口 -->
    <template v-else>
      <div class="civitai-actions">
        <button
          class="btn"
          type="button"
          :disabled="identifying"
          title="计算文件 SHA256 并在 Civitai 查询匹配的模型版本"
          @click="onIdentify"
        >
          {{ identifying ? '识别中…' : '识别 Civitai 模型' }}
        </button>
      </div>
      <span v-if="identifying" class="civitai-hint">
        {{
          hashProgressText ||
          '正在计算文件哈希并查询 Civitai，大文件可能耗时较长…'
        }}
      </span>
      <template v-else-if="modelWarmup">
        <div class="civitai-warmup">
          <span class="civitai-hint"
            >{{ hashProgressText }}，后台预热中，识别时将直接复用</span
          >
          <div class="civitai-warmup-bar">
            <div
              class="civitai-warmup-fill"
              :style="{ width: `${modelWarmup.percent}%` }"
            ></div>
          </div>
        </div>
      </template>
      <span v-else-if="lastResult === 'notfound'" class="civitai-hint">
        未在 Civitai 找到匹配的模型（自训或其他来源的模型无法识别）
      </span>
      <span v-else class="civitai-hint">
        识别成功后可展示模型页链接、一键补全空缺信息并采集示例图/视频
      </span>
    </template>

    <!-- 示例视频播放器（FN-02）：叠加层 + 原生 video 控件 -->
    <Teleport to="body">
      <div
        v-if="activeVideo"
        class="civitai-video-mask"
        @click.self="closeVideo"
      >
        <div
          class="civitai-video-box"
          role="dialog"
          aria-modal="true"
          aria-label="示例视频"
        >
          <button
            class="civitai-video-close"
            title="关闭播放器"
            @click="closeVideo"
          >
            ✕
          </button>
          <video
            class="civitai-video-player"
            :src="videoSrc(activeVideo.url)"
            controls
            autoplay
            playsinline
          ></video>
        </div>
      </div>
    </Teleport>
  </div>
</template>

<style scoped>
.civitai-panel {
  border: 1px solid var(--glass-border);
  border-radius: var(--radius-md);
  background: color-mix(in srgb, var(--bg) 55%, transparent);
  padding: 12px 16px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.civitai-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
}

.civitai-title {
  font-size: 11px;
  font-weight: 600;
  color: var(--accent);
  letter-spacing: 1px;
}

.civitai-link {
  font-size: var(--font-xs);
  color: var(--accent);
  text-decoration: none;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.civitai-link:hover {
  text-decoration: underline;
}

.civitai-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}

.civitai-hint {
  font-size: 11px;
  color: var(--text-muted);
}

/* 后台哈希预热进度（细进度条 + 百分比文案） */
.civitai-warmup {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.civitai-warmup-bar {
  height: 3px;
  border-radius: var(--radius-full, 999px);
  background: color-mix(in srgb, var(--bg-card) 80%, transparent);
  overflow: hidden;
}

.civitai-warmup-fill {
  height: 100%;
  border-radius: inherit;
  background: var(--accent);
  transition: width 0.3s ease;
}

/* 示例图勾选网格 */
.civitai-img-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(96px, 1fr));
  gap: 8px;
}

.civitai-img-item {
  position: relative;
  aspect-ratio: 1 / 1;
  border-radius: var(--radius-sm, 6px);
  border: 2px solid transparent;
  overflow: hidden;
  cursor: pointer;
  background: color-mix(in srgb, var(--bg-card) 60%, transparent);
}

.civitai-img-item.checked {
  border-color: var(--accent);
}

.civitai-img-item img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}

.civitai-img-item img.nsfw {
  filter: blur(10px);
}

.civitai-img-item input {
  position: absolute;
  top: 4px;
  left: 4px;
  margin: 0;
  z-index: 1;
}

.civitai-nsfw-badge {
  position: absolute;
  bottom: 4px;
  left: 4px;
  font-size: 9px;
  padding: 1px 5px;
  border-radius: var(--radius-full, 999px);
  background: color-mix(in srgb, #e5484d 80%, transparent);
  color: #fff;
}

/* 示例视频（FN-02） */
.civitai-video-section {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.civitai-video-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(140px, 1fr));
  gap: 8px;
}

.civitai-video-item {
  position: relative;
  aspect-ratio: 16 / 9;
  padding: 0;
  border: 1px solid var(--glass-border);
  border-radius: var(--radius-sm, 6px);
  overflow: hidden;
  background: color-mix(in srgb, var(--bg-card) 60%, transparent);
  cursor: pointer;
}

.civitai-video-item img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}

.civitai-video-item img.nsfw {
  filter: blur(10px);
}

.civitai-video-play {
  position: absolute;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 26px;
  color: var(--text-muted);
}

.civitai-video-size {
  position: absolute;
  right: 4px;
  bottom: 4px;
  font-size: 9px;
  padding: 1px 5px;
  border-radius: var(--radius-full, 999px);
  background: color-mix(in srgb, #000 55%, transparent);
  color: #fff;
}

.civitai-video-mask {
  position: fixed;
  inset: 0;
  z-index: 200;
  background: rgba(0, 0, 0, 0.72);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 28px;
}

.civitai-video-box {
  position: relative;
  max-width: min(1080px, 92vw);
  max-height: 88vh;
  padding: 10px;
  border-radius: var(--radius-lg, 12px);
  background: #000;
  box-shadow: 0 18px 48px rgba(0, 0, 0, 0.5);
}

.civitai-video-player {
  display: block;
  max-width: 100%;
  max-height: calc(88vh - 20px);
  border-radius: calc(var(--radius-lg, 12px) - 4px);
  background: #000;
}

.civitai-video-close {
  position: absolute;
  top: -12px;
  right: -12px;
  width: 28px;
  height: 28px;
  border-radius: 50%;
  border: 1px solid var(--glass-border);
  background: var(--bg);
  color: var(--text);
  cursor: pointer;
  font-size: 12px;
  line-height: 1;
}
</style>
