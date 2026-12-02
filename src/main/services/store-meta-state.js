/**
 * 关联存储的进程内共享状态（O1 自 store-meta.js 拆出，叶子模块）：
 * 元数据内存表、防抖/增量日志写盘链、根目录可用性探测、离线重试与
 * 恢复抑制标志——拆分子模块（core/journal/persist）共享的唯一可变视图。
 *
 * 集中于此是为避免环形 import（persist 需要读写 data/dirtyKeys，
 * core 的 setModelMeta 又要调用 persist 的 scheduleSave）；各字段经
 * 容器属性赋值变更（不整体替换容器对象本身），保证所有持有方读到同一实例。
 * 字段语义与重置时序的权威说明见 store-meta.js / store-meta-persist.js
 * 中各操作函数的注释。
 */

/**
 * 关联存储内存数据（store.json 快照的规范化形态，与
 * store-meta-normalize.normalizeStoreData 返回值一致）
 * @typedef {object} StoreData
 * @property {number} version
 * @property {Record<string, any>} models 元数据表（键为模型相对路径）
 */

export const metaState = {
  /**
   * 根目录可用性探测缓存（O5）：只缓存「可用」结果，避免正常落盘前每次都 stat；
   * 离线时不缓存负结果，库恢复后下一次保存立即生效。
   */
  rootProbe: {
    root: /** @type {string | null} */ (null),
    at: 0,
  },
  /** 离线跳过后自动重试落盘的定时器（库恢复可用时无需用户再次编辑即可补写） */
  offlineRetryTimer: /** @type {ReturnType<typeof setTimeout> | null} */ (null),
  /**
   * 写盘异常（EPERM/EBUSY 等瞬时占用）后的连续失败次数（OPT-15）：
   * 驱动重试的指数退避与上限暂停；成功落盘或切库/加载重置时归零。
   */
  saveRetryFailures: 0,
  /** 当前根目录的元数据，键为相对路径（'/' 分隔） */
  data: /** @type {StoreData | null} */ (null),
  saveTimer: /** @type {ReturnType<typeof setTimeout> | null} */ (null),
  saving: false,
  /** 写盘进行期间收到的新保存请求（落盘完成后需补写一次，避免丢失） */
  pendingSave: false,
  /** 写盘期间又收到「强制快照」请求（flush/saveStoreNow） */
  pendingSnapshot: false,
  /** 自上次快照以来发生变更的元数据键（增量日志内容） */
  dirtyKeys: new Set(),
  /** 日志代际：快照记录已合并到的 seq，加载时跳过 ≤ 该值的日志批次 */
  journalSeq: 0,
  /** 自上次快照以来已写入日志的条目数（触发合并阈值） */
  journalEntryCount: 0,
  /**
   * 最近一次全量快照的文本字节数（0 表示未知）：
   * 增量日志合并阈值按「快照体积 ÷ 单次编辑摊销预算」换算，使大库的单位
   * 编辑摊还写盘量与小库一致，而不是固定 200 条时随库规模线性放大。
   * 加载快照与每次快照写入成功后更新。
   */
  snapshotBytes: 0,
  /** 当前根目录是否已存在可读的 store.json 快照 */
  hasSnapshot: false,
  /**
   * 磁盘空间不足导致的写盘降级（O2）：写盘遇 ENOSPC/EDQUOT 或快照写入前
   * 空间预检不通过时置位——脏数据保留在内存，但不再进入高频退避重试
   * （重试必然失败，只会刷日志），由用户释放空间后的下一次编辑/重开模型库
   * 触发重试；任何一次成功落盘即复位。
   */
  diskFull: false,
  /**
   * 本次加载中因损坏被隔离（删除）的增量日志批次名（O1 恢复流程）：
   * 隔离批次的变更随之丢失，记名以便状态浮条向用户提示，并提供
   * repairMetaStore 一键按内存健康状态重建快照的入口。加载开始时清空。
   * @type {string[]}
   */
  journalQuarantined: [],
  /**
   * 内存元数据变更版本：用于识别「序列化/写盘期间又发生变更」。
   * 快照若在写盘期间有新变更，绝不整体清空 dirtyKeys（否则新变更静默丢失）。
   */
  mutationVersion: 0,
  /**
   * 暂停元数据落盘的恢复屏障（B-02/#152，按根作用域）：备份恢复在目录交换前
   * 建立（beginRootReloadWindow）、解除与 IPC 善后链退出绑定（endRootReloadWindow）
   * ——窗口覆盖交换 → awaitThumbDrain → 内存重载全程，期间任何由旧内存触发的
   * 写入（防抖/补写/离线与异常重试）都会把恢复结果覆盖回去，直接丢弃。
   * 仅对该根生效：恢复到其他库或窗口中途切库后，当前激活根的保存照常调度；
   * 窗口内的并发元数据写入由窗口方登记（携带写入时刻的根）并在新数据就位后
   * 重放（#73，维护锁在恢复返回时已释放，不覆盖 IPC 写入）。
   */
  saveSuppressedRoot: '',
  /** 元数据是否因损坏被重置（为 true 时应跳过孤儿封面清理，避免误删） */
  dataReset: false,
  /**
   * 关联存储暂不可读（O1 fail-closed）：store.json 存在但 I/O 读取失败
   * （EACCES/EBUSY/EIO 等）时置位——这不属于损坏，绝不重置、绝不删除
   * 增量日志；本根写盘整体暂停，防止空内存快照覆盖磁盘上的真实数据。
   * 重新加载成功（loadData）即复位。
   */
  loadUnavailable: false,
}

/**
 * 标记脏键并递增变更版本（所有元数据变更的唯一入口）
 * @param {string} key 模型相对路径键
 */
export function markDirty(key) {
  metaState.dirtyKeys.add(key)
  metaState.mutationVersion += 1
}
