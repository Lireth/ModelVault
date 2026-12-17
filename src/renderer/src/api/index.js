/**
 * Tauri 2 前端 API 兼容层（替代原 Electron preload）。
 *
 * 目标：在 Tauri 运行时向渲染层暴露与 `src/preload/index.js` 完全同形的
 * `window.api`（`getPathForFile` / `app` / `window` / `settings` / `models`），
 * 现有组件与 store 调用方式保持不变。Electron 构建下不会安装本层
 * （`window.api` 仍由 preload 注入）。
 */

import { subscribe } from './events'
import { fsApi } from './fs'
import { invokeChannel, invokeInternal } from './invoke'

/**
 * @param {string} channel 旧通道名
 * @returns {() => Promise<any>}
 */
function call0(channel) {
  return () => invokeChannel(channel)
}

/**
 * @param {string} channel 旧通道名
 * @returns {(payload?: any) => Promise<any>}
 */
function callPayload(channel) {
  return (/** @type {any} */ payload) => invokeChannel(channel, payload)
}

/**
 * @param {string} channel 旧通道名
 * @returns {(id: string) => Promise<any>}
 */
function callId(channel) {
  return (/** @type {string} */ id) => invokeChannel(channel, { id })
}

/**
 * @param {string} channel 事件通道名
 * @returns {(listener: (payload: any) => void) => () => void}
 */
function subscribeMethod(channel) {
  return (/** @type {(payload: any) => void} */ listener) =>
    subscribe(channel, listener)
}

/** 旧 preload 暴露面（形状保持一致）。 */
export const api = {
  /**
   * Electron 32+ 通过 webUtils 解析拖拽文件真实路径；Tauri 下 HTML5 File
   * 不再携带磁盘路径，拖放统一改走 `api/drag-drop.js` 的原生
   * `tauri://drag-*` 事件桥接（本方法保留形状以兼容旧调用方）。
   * @param {File} _file 拖拽文件对象
   * @returns {string}
   */
  getPathForFile: (/** @type {File} */ _file) => '',

  /** 应用信息 */
  app: {
    getInfo: call0('app:getInfo'),
    /**
     * @param {string} message 异常信息
     * @param {string} stack 异常堆栈
     */
    reportError: (/** @type {string} */ message, /** @type {string} */ stack) =>
      invokeChannel('app:reportError', { message, stack }),
    checkUpdate: call0('app:checkUpdate'),
    downloadUpdate: call0('app:downloadUpdate'),
    cancelUpdateDownload: call0('app:cancelUpdateDownload'),
    installUpdate: call0('app:installUpdate'),
    onUpdateProgress: subscribeMethod('app:updateProgress'),
    onUpdateAvailable: subscribeMethod('app:updateAvailable'),
    openLogs: call0('app:openLogs'),
    exportDiagnostics: call0('app:exportDiagnostics'),
  },

  /** 窗口相关 */
  window: {
    /**
     * @param {string} theme 主题名
     */
    setTheme: (/** @type {string} */ theme) =>
      invokeChannel('window:setTheme', { theme }),
  },

  /** 设置域 */
  settings: {
    update: callPayload('settings:update'),
  },

  /** 模型域（装配全部子域方法，命名与 preload 保持一致） */
  models: {
    // ---- 存储域 ----
    loadStore: call0('models:loadStore'),
    /**
     * @param {string} folder 模型库根目录
     */
    openLibrary: (/** @type {string} */ folder) =>
      invokeChannel('models:openLibrary', { folder }),
    getDetail: callId('models:getDetail'),
    chooseFolder: call0('models:chooseFolder'),
    chooseToolDir: call0('models:chooseToolDir'),
    crossLibraryOverview: call0('models:crossLibraryOverview'),
    onStoreError: subscribeMethod('models:storeError'),

    // ---- 扫描域 ----
    /**
     * @param {string} folder 模型库根目录
     * @param {{ root?: string, gen: number } | null} [snapshot] 快照代际
     */
    scan: (
      /** @type {string} */ folder,
      /** @type {{ root?: string, gen: number } | null} */ snapshot,
    ) => {
      /** @type {{ folder: string, snapshot?: { root?: string, gen: number } }} */
      const payload = { folder }
      if (
        snapshot &&
        typeof snapshot === 'object' &&
        Number.isFinite(snapshot.gen)
      ) {
        payload.snapshot = snapshot
      }
      return invokeChannel('models:scan', payload)
    },
    cancelScan: call0('models:cancelScan'),
    /**
     * @param {'copy'|'move'} mode 复制或移动
     * @param {string} [opId] 取消令牌
     * @param {string[]} [paths] 拖拽来源路径
     */
    importModels: (
      /** @type {'copy'|'move'} */ mode,
      /** @type {string | undefined} */ opId,
      /** @type {string[] | undefined} */ paths,
    ) => {
      /** @type {{ mode: 'copy'|'move', opId?: string, paths?: string[] }} */
      const payload = { mode }
      if (opId) payload.opId = opId
      if (Array.isArray(paths) && paths.length > 0) payload.paths = paths
      return invokeChannel('models:importModels', payload)
    },
    partialScan: callPayload('models:partialScan'),
    onScanProgress: subscribeMethod('models:scanProgress'),
    onFsChanged: subscribeMethod('models:fsChanged'),
    onWatcherStopped: subscribeMethod('models:watcherStopped'),
    onImportProgress: subscribeMethod('models:importProgress'),

    // ---- 元数据域 ----
    saveModelData: callPayload('models:saveModelData'),
    recordModelOpen: callId('models:recordModelOpen'),
    setMetaFlags: callPayload('models:setMetaFlags'),
    setMetaFlagsBulk: callPayload('models:setMetaFlagsBulk'),
    /**
     * @param {string} id 模型绝对路径
     * @param {string[]} tags 全量标签
     */
    setModelTags: (/** @type {string} */ id, /** @type {string[]} */ tags) =>
      invokeChannel('models:setModelTags', { id, tags }),
    setModelTagsBulk: callPayload('models:setModelTagsBulk'),
    setModelParamsBulk: callPayload('models:setModelParamsBulk'),
    /**
     * @param {string} from 原标签
     * @param {string} to 新标签
     */
    renameTag: (/** @type {string} */ from, /** @type {string} */ to) =>
      invokeChannel('models:renameTag', { from, to }),
    /**
     * @param {string} tag 待移除标签
     */
    removeTag: (/** @type {string} */ tag) =>
      invokeChannel('models:removeTag', { tag }),
    popupMenu: callId('models:popupMenu'),
    persistenceStatus: call0('models:persistenceStatus'),
    repairMetaStore: call0('models:repairMetaStore'),
    transferToLibrary: callPayload('models:transferToLibrary'),
    transferPrecheck: callPayload('models:transferPrecheck'),
    onMenuAction: subscribeMethod('models:menuAction'),
    onTransferProgress: subscribeMethod('models:transferProgress'),

    // ---- 封面与体检域 ----
    uploadCover: callId('models:uploadCover'),
    pasteCover: callId('models:pasteCover'),
    /**
     * @param {string} id 模型绝对路径
     * @param {string} cover 封面相对路径
     */
    setDefaultCover: (/** @type {string} */ id, /** @type {string} */ cover) =>
      invokeChannel('models:setDefaultCover', { id, cover }),
    /**
     * @param {string} id 模型绝对路径
     * @param {string} cover 封面相对路径
     */
    deleteCover: (/** @type {string} */ id, /** @type {string} */ cover) =>
      invokeChannel('models:deleteCover', { id, cover }),
    clearCovers: callId('models:clearCovers'),
    clearAllCovers: call0('models:clearAllCovers'),
    checkHealth: call0('models:checkHealth'),
    repairHealth: call0('models:repairHealth'),
    /**
     * @param {string} id 模型绝对路径
     * @param {string} sourcePath 外部图片绝对路径
     */
    importCover: (/** @type {string} */ id, /** @type {string} */ sourcePath) =>
      invokeChannel('models:importCover', { id, path: sourcePath }),
    onThumbsReady: subscribeMethod('models:thumbsReady'),

    // ---- 文件操作域 ----
    deleteModel: callId('models:deleteModel'),
    cancelOp: (/** @type {string} */ targetOpId) =>
      invokeChannel('models:cancelOp', { targetOpId }),
    reveal: (/** @type {string} */ path) =>
      invokeChannel('models:reveal', { path }),
    /**
     * @param {string} id 模型绝对路径
     * @param {boolean} disabled 是否禁用
     */
    toggleDisabled: (
      /** @type {string} */ id,
      /** @type {boolean} */ disabled,
    ) => invokeChannel('models:toggleDisabled', { id, disabled }),
    moveModelTo: callId('models:moveModelTo'),
    organizeByTags: callPayload('models:organizeByTags'),
    sendToToolDir: callPayload('models:sendToToolDir'),

    // ---- 备份与导出域 ----
    exportModelList: callPayload('models:exportModelList'),
    exportBackup: callPayload('models:exportBackup'),
    importBackup: call0('models:importBackup'),
    onBackupProgress: subscribeMethod('models:backupProgress'),

    // ---- Civitai 域 ----
    civitaiIdentify: (
      /** @type {string} */ id,
      /** @type {boolean | undefined} */ fillMissing = false,
      /** @type {boolean | undefined} */ force = false,
      /** @type {string | undefined} */ opId = '',
    ) =>
      invokeChannel('models:civitaiIdentify', {
        id,
        ...(fillMissing ? { fillMissing: true } : null),
        ...(force ? { force: true } : null),
        ...(opId ? { opId } : null),
      }),
    civitaiCategory: (
      /** @type {string} */ id,
      /** @type {string | undefined} */ opId = '',
    ) =>
      invokeChannel('models:civitaiCategory', {
        id,
        ...(opId ? { opId } : null),
      }),
    civitaiComplete: (
      /** @type {string} */ id,
      /** @type {string | undefined} */ opId = '',
    ) =>
      invokeChannel('models:civitaiComplete', {
        id,
        ...(opId ? { opId } : null),
      }),
    /**
     * @param {string} id 模型绝对路径
     * @param {Array<{ url: string }>} images 示例图列表
     * @param {string} [opId] 取消令牌
     */
    civitaiImportImages: (
      /** @type {string} */ id,
      /** @type {Array<{ url: string }>} */ images,
      /** @type {string | undefined} */ opId = '',
    ) =>
      invokeChannel('models:civitaiImportImages', {
        id,
        images,
        ...(opId ? { opId } : null),
      }),
    warmupHash: callId('models:warmupHash'),
    onWarmupProgress: subscribeMethod('models:warmupProgress'),
  },
}

/**
 * 安装 `window.api` 兼容层（仅 Tauri 运行时调用）。
 * 同时添加 `html.tauri` 类供样式/标题栏控件按环境区分，并暴露内部调试入口。
 * @returns {typeof api}
 */
export function installTauriApi() {
  if (typeof window === 'undefined') return api
  const win = /** @type {any} */ (window)
  win.api = api
  // 文件系统服务入口挂载到 window.api.fs 与 window.__MV_TAURI__.fs（旧方法面不变）
  win.api.fs = fsApi
  if (document.documentElement) {
    document.documentElement.classList.add('tauri')
  }
  win.__MV_TAURI__ = {
    api,
    fs: fsApi,
    ping: () => invokeInternal('ping'),
    runtimeInfo: () => invokeInternal('internal_runtime_info'),
    /**
     * 开发期事件链路测试（发布构建下 Rust 侧会拒绝）。
     * @param {string} [message] 事件文本
     */
    emitTestEvent: (message = 'hello from tauri') =>
      invokeInternal('internal_emit_test_event', { payload: { message } }),
  }
  return api
}
