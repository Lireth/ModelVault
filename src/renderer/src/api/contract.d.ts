/**
 * 前后端 IPC 类型契约（TypeScript 侧）。
 * 与 `crates/modelvault-ipc`（Rust schema/contract/DTO）及
 * `src/shared/generated/ipc-contract.json` 对应；通道全集由生成契约对账。
 */

export type IpcErrorCode =
  | 'E_VALIDATION'
  | 'E_INVALID_ID'
  | 'E_NOT_IN_ROOT'
  | 'E_NOT_FOUND'
  | 'E_OFFLINE'
  | 'E_BUSY'
  | 'E_CONFLICT'
  | 'E_LIMIT'
  | 'E_UNSUPPORTED'
  | 'E_PERMISSION'
  | 'E_IO'
  | 'E_NETWORK'
  | 'E_DISABLED'
  | 'E_SECURITY'
  | 'E_CANCELED'
  | 'E_BUSINESS'
  | 'E_INTERNAL'
  | 'E_NOT_IMPLEMENTED'

export interface IpcError {
  error: string
  code: IpcErrorCode | string
}

export interface Canceled {
  canceled: true
  code?: IpcErrorCode | string
}

/** 旧通道统一返回类型 */
export type IpcResult<T> = T | IpcError | Canceled

/** 58 个旧 invoke 通道全集 */
export type LegacyChannel =
  | 'app:getInfo'
  | 'app:reportError'
  | 'app:checkUpdate'
  | 'app:downloadUpdate'
  | 'app:cancelUpdateDownload'
  | 'app:installUpdate'
  | 'app:openLogs'
  | 'app:exportDiagnostics'
  | 'window:setTheme'
  | 'models:loadStore'
  | 'models:openLibrary'
  | 'models:getDetail'
  | 'models:chooseFolder'
  | 'models:chooseToolDir'
  | 'models:crossLibraryOverview'
  | 'settings:update'
  | 'models:scan'
  | 'models:partialScan'
  | 'models:cancelScan'
  | 'models:importModels'
  | 'models:saveModelData'
  | 'models:setMetaFlags'
  | 'models:setMetaFlagsBulk'
  | 'models:recordModelOpen'
  | 'models:popupMenu'
  | 'models:transferToLibrary'
  | 'models:transferPrecheck'
  | 'models:setModelTags'
  | 'models:setModelTagsBulk'
  | 'models:setModelParamsBulk'
  | 'models:renameTag'
  | 'models:removeTag'
  | 'models:persistenceStatus'
  | 'models:repairMetaStore'
  | 'models:uploadCover'
  | 'models:pasteCover'
  | 'models:setDefaultCover'
  | 'models:deleteCover'
  | 'models:clearCovers'
  | 'models:clearAllCovers'
  | 'models:checkHealth'
  | 'models:repairHealth'
  | 'models:importCover'
  | 'models:deleteModel'
  | 'models:reveal'
  | 'models:cancelOp'
  | 'models:toggleDisabled'
  | 'models:moveModelTo'
  | 'models:sendToToolDir'
  | 'models:organizeByTags'
  | 'models:exportBackup'
  | 'models:importBackup'
  | 'models:exportModelList'
  | 'models:civitaiIdentify'
  | 'models:civitaiCategory'
  | 'models:civitaiComplete'
  | 'models:civitaiImportImages'
  | 'models:warmupHash'

/** 12 个旧主 → 渲染事件通道全集 */
export type LegacyEventChannel =
  | 'app:updateProgress'
  | 'app:updateAvailable'
  | 'models:scanProgress'
  | 'models:menuAction'
  | 'models:thumbsReady'
  | 'models:storeError'
  | 'models:fsChanged'
  | 'models:warmupProgress'
  | 'models:watcherStopped'
  | 'models:transferProgress'
  | 'models:importProgress'
  | 'models:backupProgress'

export interface AppInfo {
  name: string
  version: string
  electron: string
  chrome: string
  node: string
  platform: string
  tauri: string
}

export interface ScanSnapshot {
  root?: string
  gen: number
}

export interface SavedView {
  id?: string
  name?: string
  search?: string
  typeFilter?: string
  subFilter?: string
  baseFilter?: string
  tagFilters?: string[]
  tagFilter?: string
  showFavoritesOnly?: boolean
  showDuplicatesOnly?: boolean
  showSuspectOnly?: boolean
  sortBy?: string
  sortAsc?: boolean
}

export interface LoadStoreResponse {
  settings: Record<string, unknown>
  cachedIndex: {
    root: string
    models: unknown[]
    savedAt: number
    durationMs: number
  } | null
  folderMissing: boolean
  rootStatuses: Array<{ folder: string; exists: boolean }>
}

export interface SettingsPatch {
  modelsFolder?: string
  modelsFolders?: string[]
  autoScan?: boolean
  excludeDirs?: string[]
  proxyMode?: string
  proxyUrl?: string
  toolDir?: string
  theme?: string
  accentColor?: string
  cardSize?: string
  viewMode?: string
  sortBy?: string
  sortAsc?: boolean
  scanExtensions?: string[]
  shortcutOverrides?: Record<string, string>
  showSize?: boolean
  showMtime?: boolean
  showParams?: boolean
  civitaiEnabled?: boolean
  nsfwBlur?: string
  hideNsfwModels?: boolean
  autoRescan?: boolean
  autoCheckUpdate?: boolean
  hashWarmup?: string
  hashWarmupConcurrency?: number
  autoBackup?: boolean
  savedViews?: SavedView[]
}

/** 各通道请求 payload（null 表示无参通道） */
export interface LegacyPayloads {
  'app:getInfo': null
  'app:reportError': { message?: string; stack?: string }
  'app:checkUpdate': null
  'app:downloadUpdate': null
  'app:cancelUpdateDownload': null
  'app:installUpdate': null
  'app:openLogs': null
  'app:exportDiagnostics': null
  'window:setTheme': { theme: string }
  'models:loadStore': null
  'models:openLibrary': { folder: string }
  'models:getDetail': { id: string }
  'models:chooseFolder': null
  'models:chooseToolDir': null
  'models:crossLibraryOverview': null
  'settings:update': SettingsPatch
  'models:scan': { folder?: string; snapshot?: ScanSnapshot; opId?: string }
  'models:partialScan': { folder?: string; dirs?: string[] }
  'models:cancelScan': null
  'models:importModels': { mode: string; paths?: string[]; opId?: string }
  'models:saveModelData': {
    id: string
    alias?: string
    note?: string
    subCategory?: string
    triggerWords?: string
    params?: Record<string, unknown> | null
  }
  'models:setMetaFlags': {
    id: string
    favorite?: boolean
    nsfw?: boolean
    rating?: number
  }
  'models:setMetaFlagsBulk': {
    ids: string[]
    favorite?: boolean
    nsfw?: boolean
    rating?: number
  }
  'models:recordModelOpen': { id: string }
  'models:popupMenu': { id: string }
  'models:transferToLibrary': {
    ids: string[]
    targetRoot: string
    mode: string
    opId?: string
  }
  'models:transferPrecheck': { ids: string[]; targetRoot: string; mode: string }
  'models:setModelTags': { id: string; tags: string[] }
  'models:setModelTagsBulk': { items: Array<{ id: string; tags: string[] }> }
  'models:setModelParamsBulk': {
    items: Array<{ id: string; params: Record<string, unknown> }>
  }
  'models:renameTag': { from: string; to: string }
  'models:removeTag': { tag: string }
  'models:persistenceStatus': null
  'models:repairMetaStore': null
  'models:uploadCover': { id: string }
  'models:pasteCover': { id: string }
  'models:setDefaultCover': { id: string; cover: string }
  'models:deleteCover': { id: string; cover: string }
  'models:clearCovers': { id: string }
  'models:clearAllCovers': null
  'models:checkHealth': null
  'models:repairHealth': null
  'models:importCover': { id: string; path: string }
  'models:deleteModel': { id: string }
  'models:reveal': { path: string }
  'models:cancelOp': { targetOpId: string }
  'models:toggleDisabled': { id: string; disabled: boolean }
  'models:moveModelTo': { id: string }
  'models:sendToToolDir': { ids: string[] }
  'models:organizeByTags': {
    moves: Array<{ id?: string; subCategory?: string }>
    opId?: string
  }
  'models:exportBackup': { mode?: string; ids?: string[] }
  'models:importBackup': null
  'models:exportModelList': { format: string; content: string; kind?: string }
  'models:civitaiIdentify': {
    id: string
    fillMissing?: boolean
    force?: boolean
    opId?: string
  }
  'models:civitaiCategory': { id: string; opId?: string }
  'models:civitaiComplete': { id: string; opId?: string }
  'models:civitaiImportImages': {
    id: string
    images: Array<{ url: string }>
    opId?: string
  }
  'models:warmupHash': { id: string }
}

/**
 * 各通道成功响应；`never` 表示业务后端尚未迁移，成功路径不可达
 * （当前仅返回 IpcError / Canceled）。
 */
export interface LegacyResponses {
  'app:getInfo': AppInfo
  'app:reportError': { ok: boolean }
  'app:checkUpdate': never
  'app:downloadUpdate': never
  'app:cancelUpdateDownload': never
  'app:installUpdate': never
  'app:openLogs': { ok: boolean; path: string }
  'app:exportDiagnostics': never
  'window:setTheme': { ok: boolean; theme: string }
  'models:loadStore': LoadStoreResponse
  'models:openLibrary': never
  'models:getDetail': never
  'models:chooseFolder': never
  'models:chooseToolDir': never
  'models:crossLibraryOverview': never
  'settings:update': { settings: Record<string, unknown> }
  'models:scan': never
  'models:partialScan': never
  'models:cancelScan': never
  'models:importModels': never
  'models:saveModelData': never
  'models:setMetaFlags': never
  'models:setMetaFlagsBulk': never
  'models:recordModelOpen': never
  'models:popupMenu': never
  'models:transferToLibrary': never
  'models:transferPrecheck': never
  'models:setModelTags': never
  'models:setModelTagsBulk': never
  'models:setModelParamsBulk': never
  'models:renameTag': never
  'models:removeTag': never
  'models:persistenceStatus': never
  'models:repairMetaStore': never
  'models:uploadCover': never
  'models:pasteCover': never
  'models:setDefaultCover': never
  'models:deleteCover': never
  'models:clearCovers': never
  'models:clearAllCovers': never
  'models:checkHealth': never
  'models:repairHealth': never
  'models:importCover': never
  'models:deleteModel': never
  'models:reveal': never
  'models:cancelOp': { ok: boolean }
  'models:toggleDisabled': never
  'models:moveModelTo': never
  'models:sendToToolDir': never
  'models:organizeByTags': never
  'models:exportBackup': never
  'models:importBackup': never
  'models:exportModelList': never
  'models:civitaiIdentify': never
  'models:civitaiCategory': never
  'models:civitaiComplete': never
  'models:civitaiImportImages': never
  'models:warmupHash': never
}

/** 按通道收窄的调用结果类型 */
export type LegacyResult<K extends LegacyChannel> = IpcResult<
  LegacyResponses[K]
>

/** 旧 12 个事件载荷（与审计清单一致） */
export interface LegacyEventPayloads {
  'app:updateProgress': { received: number; total: number }
  'app:updateAvailable': {
    hasUpdate?: boolean
    current: string
    latest: string
    releaseUrl?: string
    releaseNotes?: string
    canDownload?: boolean
    downloadSize?: number
  }
  'models:scanProgress': { dirs: number; found: number; current: string }
  'models:menuAction': { id: string; action: string }
  'models:thumbsReady': {
    updates: Array<{
      id: string
      coverUrl?: string | null
      coverThumb?: { path: string; thumbUrl: string }
    }>
  }
  'models:storeError': { message: string }
  'models:fsChanged': { root: string; dirs: string[] }
  'models:warmupProgress': Record<string, unknown>
  'models:watcherStopped': { root: string; reason: string }
  'models:transferProgress': {
    done: number
    total: number
    bytes: number
    totalBytes: number
    canceled?: boolean
  }
  'models:importProgress': {
    done: number
    total: number
    bytes: number
    totalBytes: number
    fileName: string
    canceled?: boolean
  }
  'models:backupProgress': {
    stage: 'export' | 'restore'
    done: number
    total: number
    finished?: boolean
  }
}

/** 新增 fs 事件载荷 */
export interface FsEventPayloads {
  'fs:copyProgress': {
    operation: 'copy' | 'move'
    opId: string
    src: string
    dst: string
    bytesCopied: number
    totalBytes: number
    chunkBytes: number
    done: boolean
  }
  'fs:walkProgress': {
    opId: string
    dirsScanned: number
    filesFound: number
    currentDir: string
  }
}

export type EventPayloadMap = LegacyEventPayloads & FsEventPayloads
