import { watch } from 'vue'
import {
  applyHashUpdate,
  applyThumbUpdates,
  applyUpdateAvailable,
  handleMenuAction,
  isLibraryBusy,
  partialScanModels,
  state,
  toast,
  transferState,
} from '../store/appStore'

/**
 * 主进程事件订阅与目录变更自动重扫（E8/O-4 自 App.vue 按域拆出）：
 * 扫描进度、右键菜单动作、后台缩略图、落盘失败、目录变更（二级防抖 +
 * 扫描期变更子树累积）、后台哈希预热进度六条事件通道的订阅与清理。
 * 订阅在本 composable 的 onMounted 中完成——App.vue 的 onMounted（initApp）
 * 在其后注册，保证订阅先于应用初始化就位（与拆分前时序一致）。
 */
export function useMainProcessEvents() {
  /** @type {(() => void) | null} */
  let unsubscribeProgress = null
  /** @type {(() => void) | null} */
  let unsubscribeMenu = null
  /** @type {(() => void) | null} */
  let unsubscribeThumbs = null
  /** @type {(() => void) | null} */
  let unsubscribeStoreError = null
  /** @type {(() => void) | null} */
  let unsubscribeFsChanged = null
  /** @type {(() => void) | null} */
  let unsubscribeWarmup = null
  /** @type {(() => void) | null} */
  let unsubscribeUpdateAvailable = null
  /** @type {(() => void) | null} */
  let unsubscribeWatcherStopped = null
  /** @type {(() => void) | null} */
  let unsubscribeTransferProgress = null
  /** @type {(() => void) | null} */
  let unsubscribeImportProgress = null
  /** @type {(() => void) | null} */
  let unsubscribeBackupProgress = null

  /**
   * 目录变更自动重扫的二级防抖（主进程 3s 静默期后此处再缓冲 1s，E8）
   * @type {ReturnType<typeof setTimeout> | null}
   */
  let fsChangedTimer = null

  /**
   * 扫描进行中收到的变更待处理子树集合（A-07a 漏报修复 + A-03 增量）：
   * 扫描进行中到达的 fsChanged 不丢弃，其变更子树累积到集合（多次合并），
   * 由 state.scanning 侦听器在扫描结束后补一次防抖的局部扫描。
   * null 表示无待处理
   * @type {Set<string> | null}
   */
  let fsChangedPendingDirs = null

  /**
   * 把本轮变更子树并入待处理集合（多轮事件合并，null 表示当前无待处理）
   * @param {string[]} [dirs] 变更子树相对目录列表
   */
  function queuePendingDirs(dirs) {
    if (!fsChangedPendingDirs) fsChangedPendingDirs = new Set()
    for (const d of dirs || []) fsChangedPendingDirs.add(d)
  }

  /**
   * 安排一次二级防抖后的刷新（A-03）：
   * 有变更子树走局部增量扫描，空列表（旧载荷/无法定位）由 store 回退全量扫描。
   * root 为事件发生时的库根快照（B-01）：定时器触发时若用户已切库，
   * 旧根子树必须丢弃，不能用于新库。
   * @param {string[]} dirs 变更子树相对目录列表
   * @param {string} root 事件发生时的库根
   */
  function scheduleFsRescan(dirs, root) {
    if (fsChangedTimer) clearTimeout(fsChangedTimer)
    fsChangedTimer = setTimeout(() => {
      fsChangedTimer = null
      if (root !== state.folder || !state.settings.autoRescan) return
      // 扫描/增量刷新/后台校验/批量操作已占用库：本轮子树转入待处理，
      // 由忙闲侦听器补扫
      if (isLibraryBusy()) {
        queuePendingDirs(dirs)
        return
      }
      partialScanModels(dirs || [])
    }, 1000)
  }

  /**
   * 目录变更事件回调（models:fsChanged 载荷）
   * @param {{ root: string, dirs?: string[] }} payload
   */
  function onFsChanged({ root, dirs }) {
    if (root !== state.folder || !state.settings.autoRescan) return
    const subDirs = Array.isArray(dirs) ? dirs : []
    // 扫描/增量刷新/后台校验/批量操作进行中：累积变更子树，结束后由侦听器补一次局部扫描
    if (isLibraryBusy()) {
      queuePendingDirs(subDirs)
      return
    }
    scheduleFsRescan(subDirs, root)
  }

  // 扫描结束补决策（A-07a/B-01）：全量扫描、增量刷新、后台校验、导入、
  // 批量操作或识别队列结束后，对期间累积的变更子树补一次防抖局部扫描
  watch(
    () =>
      state.scanning ||
      state.partialScanning ||
      state.backgroundScanning ||
      state.importing ||
      state.multiSelect.busy ||
      state.civitaiQueue.running,
    (busy, wasBusy) => {
      if (wasBusy && !busy && fsChangedPendingDirs) {
        const pending = [...fsChangedPendingDirs]
        fsChangedPendingDirs = null
        if (state.settings.autoRescan) scheduleFsRescan(pending, state.folder)
      }
    },
  )

  function subscribe() {
    // 订阅扫描进度事件
    unsubscribeProgress = window.api.models.onScanProgress(
      /** @param {{ dirs: number, found: number, current: string }} progress */
      (progress) => {
        state.progress = progress
      },
    )
    // 订阅右键菜单动作事件
    unsubscribeMenu = window.api.models.onMenuAction(
      /** @param {{ id: string, action: string }} payload */
      ({ id, action }) => {
        handleMenuAction(id, action)
      },
    )
    // 订阅后台缩略图生成完成事件（首扫卡片先显示原图，缩略图补齐后替换）
    unsubscribeThumbs = window.api.models.onThumbsReady(
      /**
       * @param {{ updates: Array<{ id: string, coverUrl?: string,
       *   coverThumb?: { path: string, thumbUrl: string } }> }} payload
       */
      ({ updates }) => {
        applyThumbUpdates(updates)
      },
    )
    // 订阅持久化读写异常事件（B1/C7/O1）：元数据与设置的落盘都在保存响应之后
    // 异步发生，失败须提示用户；O1 起加载暂不可读（fail-closed 写入保护）同样
    // 经本通道可见化
    unsubscribeStoreError = window.api.models.onStoreError(
      /** @param {{ message: string }} payload */
      ({ message }) => {
        toast('error', `数据存储异常: ${message}`)
      },
    )
    // 订阅目录变更事件（E8）：autoRescan 开启时自动重扫
    unsubscribeFsChanged = window.api.models.onFsChanged?.(onFsChanged)
    // 订阅后台哈希预热进度事件（Civitai 识别加速）：整体替换快照，
    // 详情页 Civitai 面板按当前模型 id 匹配展示；完成事件携带的哈希经
    // applyHashUpdate 回填模型对象（FEAT-1 重复检测渐进可用）
    unsubscribeWarmup = window.api.models.onWarmupProgress?.(
      /**
       * @param {{ active: boolean, id: string, percent: number,
       *   hashedBytes: number, totalBytes: number, done: number,
       *   remaining: number, hash?: string,
       *   completions?: Array<{ id: string, hash: string }> }} progress
       */
      (progress) => {
        state.warmup = progress
        applyHashUpdate(progress)
      },
    )
    // 订阅启动自动检查更新结果（O-3）：仅在有新版本时推送一次，
    // 记录到 update store 并 toast 提示，设置页「关于」直接展示
    unsubscribeUpdateAvailable = window.api.app.onUpdateAvailable?.(
      /**
       * @param {{ hasUpdate?: boolean, current?: string, latest?: string,
       *   releaseUrl?: string }} payload
       */
      (payload) => {
        applyUpdateAvailable(payload)
      },
    )
    // 订阅目录监控停止事件（OPT-16 状态可见化）：autoRescan 开启时监控
    // 连续异常超限才会停止——此前静默失效，用户对「自动重扫已停」零感知
    unsubscribeWatcherStopped = window.api.models.onWatcherStopped?.(() => {
      toast(
        'warn',
        '目录监控已停止（模型库持续不可达或多次异常），恢复后可手动扫描重新启用',
      )
    })
    // 订阅跨库传输进度事件（OPT-18）：快照写入传输浮层（done/total/字节），
    // 无进行中传输时事件被浮层状态兜底忽略（finally 置 null）
    unsubscribeTransferProgress = window.api.models.onTransferProgress?.(
      /**
       * @param {{ done: number, total: number, bytes: number,
       *   totalBytes: number, canceled?: boolean }} progress
       */
      (progress) => {
        if (transferState.busy) transferState.progress = progress
      },
    )
    // 订阅模型导入进度事件（OPT-02）：全局导入浮条读取快照；
    // 无进行中导入时忽略迟到事件（importModels finally 会置 null）
    unsubscribeImportProgress = window.api.models.onImportProgress?.(
      /**
       * @param {{ done: number, total: number, bytes: number,
       *   totalBytes: number, fileName?: string,
       *   canceled?: boolean }} progress
       */
      (progress) => {
        if (!state.importing) return
        // 保留本地「取消中」标记：主进程事件到达前取消按钮不得回弹为可点击
        const prevProgress = /** @type {{ canceling?: boolean } | null} */ (
          state.importProgress
        )
        state.importProgress = {
          ...progress,
          canceling:
            prevProgress?.canceling === true || progress.canceled === true,
        }
      },
    )
    // 订阅备份进度事件（P3-1）：全局备份浮条读取条目级快照；
    // finished 收尾帧置 null（与导入浮条「finally 复位」同一生命周期语义）
    unsubscribeBackupProgress = window.api.models.onBackupProgress?.(
      /**
       * @param {{ stage: string, done: number, total: number,
       *   finished?: boolean }} progress
       */
      (progress) => {
        state.backupProgress = progress?.finished ? null : progress || null
      },
    )
  }

  function unsubscribeAll() {
    if (fsChangedTimer) clearTimeout(fsChangedTimer)
    unsubscribeProgress?.()
    unsubscribeMenu?.()
    unsubscribeThumbs?.()
    unsubscribeStoreError?.()
    unsubscribeFsChanged?.()
    unsubscribeWarmup?.()
    unsubscribeUpdateAvailable?.()
    unsubscribeWatcherStopped?.()
    unsubscribeTransferProgress?.()
    unsubscribeImportProgress?.()
    unsubscribeBackupProgress?.()
  }
  return { subscribe, unsubscribeAll }
}
