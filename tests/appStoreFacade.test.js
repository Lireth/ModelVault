import { describe, it, expect } from 'vitest'

/**
 * appStore 门面导出契约（A-04 按域拆分的护栏）：
 * 拆分后所有组件/测试仍从 '../store/appStore' 导入；本测试锁定公共导出面，
 * 防止子模块重组时意外丢失/改名导出导致大面积编译失败。
 */
import * as store from '../src/renderer/src/store/appStore'
import { state as stateFromModule } from '../src/renderer/src/store/state'
import { toast as toastFromModule } from '../src/renderer/src/store/toast'
import { filteredModels as filteredFromModule } from '../src/renderer/src/store/filter'

/** 拆分前 appStore.js 的全部公共命名（按类别） */
const EXPECTED_EXPORTS = [
  // 状态与常量
  'state',
  'replaceModels',
  'replaceSettings',
  'MODEL_TYPES',
  'LORA_TAGS',
  'BASE_MODEL_FAMILIES',
  'SORT_OPTIONS',
  'CARD_SIZE_PRESETS',
  'CARD_SIZE_OPTIONS',
  'SCAN_EXTENSION_OPTIONS',
  'HASH_WARMUP_OPTIONS',
  'NSFW_BLUR_OPTIONS',
  'WARMUP_CONCURRENCY_OPTIONS',
  'sortDirectional',
  'tagsForType',
  'typeInfo',
  'subCategoryInfo',
  'defaultSettings',
  // 快捷标注覆盖（O7/P1-1）：收藏/NSFW/评分的有效读取与写入/清理
  'effectiveFavorite',
  'effectiveNsfw',
  'effectiveRating',
  'setMetaOverride',
  'clearMetaOverrides',
  // 库忙碌判定（扫描/校验/增量/导入的统一谓词）
  'isLibraryBusy',
  // Toast/确认
  'toast',
  'dismissToast',
  'confirmDialog',
  'acceptConfirm',
  'rejectConfirm',
  // 工具
  'formatSize',
  'formatDate',
  'formatParamSummary',
  // 库与扫描
  'initApp',
  'applyTheme',
  'applyAccent',
  'openSettings',
  'closeSettings',
  'openStats',
  'closeStats',
  // 统计页出口（F16）：统计行跳转筛选 / 跨库重复组成员定位与到该库处理
  'jumpFromStats',
  'locateCrossLibraryMember',
  'reviewCrossLibraryMember',
  'saveSettings',
  // 排序方式/方向切换单一实现（F15：工具栏下拉/方向按钮与列表表头共用）
  'setSortBy',
  'toggleSortAsc',
  'chooseFolder',
  'switchRoot',
  'removeRoot',
  // 库路径失效闭环（F1-offline）：离线页/横幅的「重新定位文件夹」入口
  'relocateFolder',
  'scanModels',
  'cancelScan',
  'cancelTransfer',
  'applyThumbUpdates',
  'applyHashUpdate',
  // 派生
  'filteredModels',
  'visibleModels',
  'isModelVisible',
  'typeCounts',
  'duplicateGroups',
  'allDuplicateGroups',
  'allTags',
  'tagCounts',
  'visibleTags',
  // 标签筛选切换单一实现（F6：结果栏下拉与统计页标签云共用）
  'toggleTagFilter',
  'duplicateIdSet',
  'duplicateWastedBytes',
  'allDuplicateWastedBytes',
  // 标签管理（F4）
  'renameTagGlobally',
  'removeTagGlobally',
  // 智能视图（组合筛选收藏）
  'savedViews',
  'activeSavedViewId',
  'viewSummary',
  'saveCurrentAsView',
  'applySavedView',
  'deleteSavedView',
  'detailPosition',
  // 跨库存储总览（FN-01）
  'libraryOverview',
  'loadLibraryOverview',
  'resetLibraryOverview',
  // 封面/缩略图展示覆盖（OP-02；coverImageUrl 为 OPT-PAYLOAD 派生入口）
  'modelCoverUrl',
  'coverThumbUrl',
  'coverImageUrl',
  'clearCoverOverrides',
  // 模型清单导出（FN-04；buildCsv 等构造器经 store/model-export 直测）
  'exportModelList',
  // 使用统计导出（O7）
  'exportUsageStats',
  // 模型对比（FN-03）
  'compareState',
  'openCompare',
  'closeCompare',
  // 启动自动检查更新（O-3）
  'updateAvailable',
  'applyUpdateAvailable',
  // 跨库移动/复制（F-3）
  'transferState',
  'transferTargets',
  'targetDisplayName',
  'openTransferToLibrary',
  'closeTransfer',
  'confirmTransfer',
  // 查找派生
  'modelById',
  // 详情
  'selectedModel',
  'openAdjacentDetail',
  'openDetail',
  'closeDetail',
  // 基底兼容性（F6）
  'compatibilityInfo',
  'filterCompatibleModels',
  // 局部扫描
  'partialScanModels',
  // 多选
  'multiSelectIdSet',
  'multiSelectedModels',
  'toggleMultiSelectMode',
  'exitMultiSelect',
  'toggleSelect',
  'selectRangeTo',
  'invertSelectionFiltered',
  'allFilteredSelected',
  'toggleSelectAllFiltered',
  'selectRedundantDuplicates',
  'batchFavorite',
  'batchNsfw',
  'batchRating',
  'batchEditTags',
  'normalizeBatchTags',
  'batchEditParams',
  'normalizeBatchParamsPatch',
  'batchAssignCivitaiTags',
  'batchOrganizeByTags',
  'batchApplyTriggers',
  'batchToggleDisabled',
  'batchDeleteModels',
  'batchCivitaiIdentify',
  'batchCivitaiImages',
  'requestBatchCancel',
  'clearBatchFailures',
  'reselectFailedItems',
  // 封面/详情保存
  'saveModelData',
  'uploadCover',
  'pasteCover',
  'setDefaultCover',
  'deleteCover',
  'clearCovers',
  'clearAllCovers',
  'importCoversFromDrop',
  // Civitai 在线识别与一键补全
  'civitaiIdentify',
  'civitaiComplete',
  'civitaiImportImages',
  // 全库 Civitai 批量识别队列（FEAT-9）
  'unidentifiedCivitaiCount',
  'startCivitaiQueue',
  'cancelCivitaiQueue',
  // 单模型操作
  'revealModel',
  'deleteModel',
  'toggleFavorite',
  'setNsfw',
  'setRating',
  'setModelTags',
  'addModelTag',
  'removeModelTag',
  'showContextMenu',
  'handleMenuAction',
  // 文件操作（批次 4）
  'toggleDisabledModel',
  'moveModelTo',
  'importModels',
  'cancelImport',
]

describe('appStore 门面导出契约（A-04）', () => {
  it('公共导出集合与拆分前完全一致（不缺不多）', () => {
    const actual = Object.keys(store).sort()
    const expected = [...EXPECTED_EXPORTS].sort()
    expect(actual).toEqual(expected)
  })

  it('每个导出都不是 undefined（防止 re-export 拼写错误）', () => {
    for (const name of EXPECTED_EXPORTS) {
      expect(store[name], `导出 ${name} 不应为 undefined`).toBeDefined()
    }
  })

  it('门面导出的 state/函数与子模块为同一引用（单例不分裂）', () => {
    expect(store.state).toBe(stateFromModule)
    expect(store.toast).toBe(toastFromModule)
    expect(store.filteredModels).toBe(filteredFromModule)
  })

  it('关键动作导出为可调用函数', () => {
    for (const name of [
      'scanModels',
      'toast',
      'toggleSelect',
      'openDetail',
      'formatSize',
    ]) {
      expect(typeof store[name]).toBe('function')
    }
  })
})
