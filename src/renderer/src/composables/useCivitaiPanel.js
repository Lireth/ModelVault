import { computed, onBeforeUnmount, reactive, ref, watch } from 'vue'
import {
  civitaiComplete,
  civitaiIdentify,
  civitaiImportImages,
  formatSize,
  selectedModel,
  state,
} from '../store/appStore'
import { useEscStack } from './useEscStack'
import { toCivImageUrl } from '../../../shared/image-url'

/**
 * Civitai 在线识别面板逻辑（O8 自 CivitaiPanel.vue 抽出）：
 * 识别/一键补全/示例图导入状态机、在途请求作废（identifySeq）、切换模型
 * 状态复位、示例视频播放器 ESC 关闭与哈希预热进度文案。视图仅在 SFC 中。
 */
export function useCivitaiPanel() {
  /** 最近一次识别结论：'' | 'notfound'（未收录） */
  const lastResult = ref('')
  const identifying = ref(false)
  const completing = ref(false)
  const importing = ref(false)

  /** 识别请求序号：切模型/卸载时自增作废在途请求，迟到响应不写入当前面板 */
  let identifySeq = 0

  const model = computed(() => selectedModel.value)
  /** 已识别：详情页展示模型页链接 */
  const identified = computed(() => !!model.value?.civitaiUrl)

  /* ---------------- 后台哈希预热进度（主进程事件推送，按模型 id 匹配） ---------------- */

  /** 当前模型正在计算的哈希进度快照（无则 null） */
  const modelWarmup = computed(() => {
    const w = state.warmup
    return w?.active && w.id === model.value?.id ? w : null
  })

  /** 哈希进度文案（含百分比与已哈希/总字节数；无进行中预热为空串） */
  const hashProgressText = computed(() => {
    const w = modelWarmup.value
    if (!w) return ''
    const size =
      w.totalBytes > 0
        ? `（${formatSize(w.hashedBytes)} / ${formatSize(w.totalBytes)}）`
        : ''
    return `正在计算文件哈希 ${w.percent}%${size}`
  })

  /* ---------------- 示例图采集 ---------------- */

  /** 识别到的示例图列表（[{url, width, height, nsfw}]，仅识别会话内有效） */
  /** @type {import('vue').Ref<any[]>} */
  const images = ref([])
  /** 识别到的示例视频列表（FN-02：[{url, thumbnailUrl, width, height, nsfw}]） */
  /** @type {import('vue').Ref<any[]>} */
  const videos = ref([])
  /** 正在播放的视频（null 表示播放器关闭） */
  /** @type {import('vue').Ref<any>} */
  const activeVideo = ref(null)
  /** 示例图是否已拉取（未识别过或重开详情后需重新获取） */
  const imagesLoaded = ref(false)
  /** 展开示例图区域 */
  const showImages = ref(false)
  /** 勾选的示例图 URL 集合 */
  const selectedUrls = reactive(new Set())

  const selectedCount = computed(() => selectedUrls.size)

  /**
   * 示例图缩略地址：渲染进程不直连 Civitai CDN（受 CSP/代理/反爬影响易失败），
   * 统一经受控代理协议加载（由 shared/image-url.js 单一实现；协议层强制
   * https + CDN 白名单）。
   * @param {string} url 原始图片 URL
   */
  function thumbSrc(url) {
    return toCivImageUrl(url)
  }

  /**
   * 示例视频播放地址（同一受控代理；视频走 Range 流式透传）。
   * @param {string} url 原始视频 URL
   */
  function videoSrc(url) {
    return toCivImageUrl(url)
  }

  /** @param {any} video 视频条目 */
  function openVideo(video) {
    activeVideo.value = video
  }

  function closeVideo() {
    activeVideo.value = null
  }

  // ESC 优先关闭播放器（P0-1 归属模态栈）：播放器打开期间入栈且高于详情页
  // 作用域，Esc 经单一派发点消费，不再依赖捕获阶段注册顺序截断
  useEscStack(closeVideo, { active: () => Boolean(activeVideo.value) })

  onBeforeUnmount(() => {
    identifySeq += 1
  })

  // 切换模型时作废在途识别请求并清空上次识别结论与示例图状态（URL 本身随模型
  // 对象走，无需清理）；identifying 一并复位，避免新模型面板停留在禁用态
  watch(
    () => model.value?.id,
    () => {
      identifySeq += 1
      identifying.value = false
      lastResult.value = ''
      images.value = []
      videos.value = []
      activeVideo.value = null
      imagesLoaded.value = false
      showImages.value = false
      selectedUrls.clear()
    },
  )

  /** 点击识别：大文件哈希计算可能耗时数十秒，期间禁用按钮并提示 */
  async function onIdentify() {
    if (
      !model.value ||
      identifying.value ||
      completing.value ||
      importing.value
    )
      return
    identifying.value = true
    lastResult.value = ''
    const seq = ++identifySeq
    try {
      const res = /** @type {any} */ (await civitaiIdentify(model.value.id))
      if (seq !== identifySeq) return
      if (res.error) return
      if (!res.found) {
        lastResult.value = 'notfound'
        return
      }
      images.value = res.info?.images || []
      videos.value = res.info?.videos || []
      imagesLoaded.value = true
      selectedUrls.clear()
    } finally {
      if (seq === identifySeq) identifying.value = false
    }
  }

  /** 已识别但本会话尚无示例图（重开详情）时重新拉取：哈希已缓存，请求很快 */
  async function loadImages() {
    await onIdentify()
    if (imagesLoaded.value) showImages.value = true
  }

  /** 点击一键补全（仅填充空缺字段，结果提示由 store 层 toast） */
  async function onComplete() {
    if (
      !model.value ||
      identifying.value ||
      completing.value ||
      importing.value
    )
      return
    completing.value = true
    try {
      await civitaiComplete(model.value.id)
    } finally {
      completing.value = false
    }
  }

  /**
   * 勾选/取消一张示例图。
   * @param {string} url 示例图 URL
   */
  function toggleImage(url) {
    if (selectedUrls.has(url)) selectedUrls.delete(url)
    else selectedUrls.add(url)
  }

  /** 全选（含 NSFW 图） */
  function selectAll() {
    for (const img of images.value) selectedUrls.add(img.url)
  }

  function clearSelection() {
    selectedUrls.clear()
  }

  /** 导入勾选的示例图为封面（结果提示由 store 层 toast） */
  async function importSelected() {
    if (!model.value || selectedUrls.size === 0 || importing.value) return
    importing.value = true
    try {
      // 勾选对象来自识别结果（跨 IPC 的返回值 + Vue ref 深层响应式代理）：
      // 结构化序列化不支持 Proxy，直接传会抛；主进程仅读取 url，拷贝为普通
      // 对象再过 IPC
      const picked = images.value
        .filter((img) => selectedUrls.has(img.url))
        .map((img) => ({ url: img.url }))
      const res = await civitaiImportImages(model.value.id, picked)
      if (!res.error) selectedUrls.clear()
    } finally {
      importing.value = false
    }
  }

  return {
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
  }
}
