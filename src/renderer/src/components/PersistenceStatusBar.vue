<script setup>
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'

/**
 * 持久化状态浮条（O16 持久化状态中心）：
 * 标注的防抖落盘在保存响应之后异步发生，失败只经 toast 一闪而过——用户对
 * 「标注尚未安全落盘 / 存储不可读写入保护中」长期零感知。本浮条经
 * models:persistenceStatus 在挂载时与落盘失败事件（onStoreError）时刷新，
 * 并仅在异常态运行低频轮询（恢复检测），按需显示五类状态：
 * - 写入保护（loadUnavailable，danger）：存储暂不可读，修改仅在内存；
 * - 磁盘空间不足（diskFull，danger，O2）：落盘降级，需用户释放空间；
 * - 增量日志损坏隔离（journalQuarantined，danger，O1）：部分修改可能未加载，
 *   提供「修复」按钮按内存健康状态重建快照（models:repairMetaStore）；
 * - 自动重试暂停（retryPaused，danger）：写盘连续失败超限；
 * - 有待落盘修改（dirtyKeys > 0，warn）：防抖窗口内或写失败滞留。
 * journalEntries 已持久化（增量日志可回放），仅作次要信息展示，不单独
 * 触发浮条。状态口径见 services/store-meta-persist.getStorePersistenceStatus。
 */

/** 轮询间隔（ms）：状态变化低频，2s 足够及时且 vVoid IPC 开销可忽略 */
const POLL_INTERVAL_MS = 2000

/** 状态快照空值（IPC 未就绪/异常时的兜底形状） */
function emptyStatus() {
  return {
    dirtyKeys: 0,
    journalEntries: 0,
    loadUnavailable: false,
    saveRetryFailures: 0,
    retryPaused: false,
    diskFull: false,
    journalQuarantined: 0,
    lastErrorAt: 0,
    lastErrorMessage: '',
  }
}

const status = ref(emptyStatus())
let timer = null
let refreshing = false
/** @type {(() => void) | null} */
let unsubscribeStoreError = null

/** 当前状态的展示签名：签名变化即重置用户关闭态（新状态值得再次提示） */
const signature = computed(() =>
  [
    status.value.loadUnavailable,
    status.value.diskFull,
    status.value.journalQuarantined,
    status.value.retryPaused,
    status.value.dirtyKeys,
    status.value.journalEntries,
  ].join('|'),
)

const dismissed = ref(false)
watch(signature, () => {
  dismissed.value = false
})

async function refresh() {
  if (refreshing) return
  refreshing = true
  try {
    const next = await window.api.models.persistenceStatus()
    if (next && !next.error) status.value = next
  } catch {
    /* 状态通道异常不影响主流程（下次事件再刷新） */
  } finally {
    refreshing = false
  }
}

/** 是否处于需要展示的异常态（写入保护/空间不足/日志损坏/重试暂停/待落盘） */
const hasProblem = computed(
  () =>
    status.value.loadUnavailable === true ||
    status.value.diskFull === true ||
    status.value.journalQuarantined > 0 ||
    status.value.retryPaused === true ||
    status.value.dirtyKeys > 0,
)

/**
 * 轮询仅在异常态运行（健康态零定时器）：写入保护/重试恢复/脏键清零的
 * 「恢复检测」需要持续观察，而正常状态下标注落盘由防抖链静默完成，
 * 无需任何定时器——也避免常驻 interval 与假定时器测试互相干扰。
 */
watch(hasProblem, (problem) => {
  if (problem && !timer) {
    timer = setInterval(refresh, POLL_INTERVAL_MS)
  } else if (!problem && timer) {
    clearInterval(timer)
    timer = null
  }
})

onMounted(() => {
  // 挂载即同步一次：覆盖「启动时已处于异常态」（异常事件发生在订阅之前）
  refresh()
  // 落盘失败即时刷新（toast 之外的状态可见化，B1 通道复用）
  unsubscribeStoreError = window.api.models.onStoreError?.(() => refresh())
})

onBeforeUnmount(() => {
  if (timer) clearInterval(timer)
  unsubscribeStoreError?.()
})

const protection = computed(() => status.value.loadUnavailable === true)
const diskFull = computed(() => status.value.diskFull === true)
const quarantined = computed(() => status.value.journalQuarantined > 0)
const paused = computed(() => status.value.retryPaused === true)
const pending = computed(() => status.value.dirtyKeys > 0)
const visible = computed(
  () =>
    !dismissed.value &&
    (protection.value ||
      diskFull.value ||
      quarantined.value ||
      paused.value ||
      pending.value),
)
const summary = computed(() => {
  if (protection.value) {
    return '存储暂不可读，写入保护中——修改仅保留在内存，恢复后自动补写'
  }
  if (diskFull.value) {
    return '磁盘空间不足，标注尚未写入模型库——请释放磁盘空间后继续编辑或重新打开模型库'
  }
  if (quarantined.value) {
    return `${status.value.journalQuarantined} 个增量日志批次损坏已隔离，其中的修改可能未加载——建议点击「修复」按当前数据重建快照`
  }
  if (paused.value) {
    return `落盘连续失败 ${status.value.saveRetryFailures} 次，自动重试已暂停（继续编辑或退出时仍会尝试落盘）`
  }
  const journal = status.value.journalEntries
  const journalHint = journal > 0 ? `（另有 ${journal} 条已入增量日志）` : ''
  return `${status.value.dirtyKeys} 处修改尚未写入模型库快照${journalHint}`
})

/** 修复进行中（禁用按钮，防重复触发） */
const repairing = ref(false)
/** 修复失败文案（成功时随状态刷新自动收敛） */
const repairError = ref('')

/** 一键修复（O1）：按内存中的健康状态重建全量快照并清理增量日志 */
async function repair() {
  if (repairing.value) return
  repairing.value = true
  repairError.value = ''
  try {
    const res = await window.api.models.repairMetaStore()
    if (res && res.error) repairError.value = res.error
    await refresh()
  } catch {
    repairError.value = '修复失败，请稍后重试'
  } finally {
    repairing.value = false
  }
}
</script>

<template>
  <div
    v-if="visible"
    class="persist-bar"
    :class="
      protection || diskFull || quarantined || paused
        ? 'persist-danger'
        : 'persist-warn'
    "
    role="status"
    aria-live="polite"
  >
    <span class="pb-icon" aria-hidden="true">⚠</span>
    <span class="pb-summary">{{ repairError || summary }}</span>
    <button
      v-if="quarantined"
      class="pb-btn"
      :disabled="repairing"
      title="按当前内存数据重建元数据快照并清理增量日志"
      @click="repair"
    >
      {{ repairing ? '修复中…' : '修复' }}
    </button>
    <button
      class="pb-btn"
      title="隐藏本浮条（状态变化后会重新出现）"
      aria-label="隐藏持久化状态提示"
      @click="dismissed = true"
    >
      ×
    </button>
  </div>
</template>

<style scoped>
/* 底部居中（与导入浮条同一锚点，二者同时出现时为短暂瞬态，可接受） */
.persist-bar {
  position: fixed;
  left: 50%;
  bottom: 24px;
  transform: translateX(-50%);
  width: min(640px, calc(100vw - 48px));
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 12px;
  border-radius: var(--radius-md);
  font-size: var(--font-xs);
  z-index: calc(var(--z-detail) - 10);
}

.persist-danger {
  border: 1px solid color-mix(in srgb, var(--danger) 45%, transparent);
  background: color-mix(in srgb, var(--danger) 10%, var(--glass-bg-strong));
}

.persist-warn {
  border: 1px solid color-mix(in srgb, var(--warning) 45%, transparent);
  background: color-mix(in srgb, var(--warning) 10%, var(--glass-bg-strong));
}

.pb-icon {
  color: inherit;
}

.persist-danger .pb-icon {
  color: var(--danger);
}

.persist-warn .pb-icon {
  color: var(--warning);
}

.pb-summary {
  color: var(--text);
  flex: 1;
  min-width: 0;
}

.pb-btn {
  border: 1px solid var(--glass-border);
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text);
  font-size: var(--font-xs);
  padding: 2px 8px;
  cursor: pointer;
}

.pb-btn:hover {
  border-color: var(--accent);
  color: var(--accent);
}

.pb-btn:disabled {
  opacity: 0.6;
  cursor: default;
  border-color: var(--glass-border);
  color: var(--text);
}
</style>
