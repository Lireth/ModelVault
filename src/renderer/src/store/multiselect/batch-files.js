import { state, replaceModels, modelIndexOf } from '../state'
import { toast, confirmDialog } from '../toast'
import { applyMetaUpdates, mapWithConcurrency } from '../meta-apply'
import { modelById } from '../selectors'
import { clearSelectedModel } from '../detail'
import { LORA_DIR, LORA_TAG_KEYS } from '../../../../shared/model-categories'
import { reportBatchFailures, clearBatchFailures } from './batch-failures'

/**
 * 批量文件级操作（O-4 自 multiselect.js 按域拆出）：
 * 一键移动文件（标签整理）、批量填入触发词、批量禁用/启用、批量移入回收站。
 * 涉及文件改名/删除的操作完成后整表重扫收敛（id 全部已变化）。
 */

/** 在途一键整理的取消令牌（OPT-18：models:cancelOp 中止主进程移动循环） */
/** @type {string | null} */
let organizeOpId = null

/**
 * 批量任务代际（#177）：一键整理/批量禁用按既有约定「先释放 busy 再触发
 * 收敛扫描」（局部扫描的全量回退不应被批量互斥拦截）。释放后到收尾前是
 * 踩踏窗口——用户可发起新批量任务 B（busy 置回 true、cancelRequested
 * 可能已按 Esc 置位、organizeOpId 已换新），旧任务 A 的 finally 若无条件
 * 复位，会解禁 B 的互斥、吞掉 B 的取消令牌、清空 B 的 opId。
 * 置位 busy 必须经 acquireBatchBusy 推后代际：任何新批量任务（含不提前
 * 释放的触发词/删除）都会令在途旧任务的代际失配，其收尾即被门控跳过。
 */
let batchGeneration = 0

/** 置位批量互斥并取得本任务代际（所有批量任务入口统一走此函数） */
function acquireBatchBusy() {
  state.multiSelect.busy = true
  return ++batchGeneration
}

/**
 * 请求取消在途的一键整理（Esc 批量取消路径调用）：主进程在条目间隙收尾，
 * 已完成的移动保留（元数据键已即时迁移，状态一致）。
 */
export function cancelOrganizeByTags() {
  if (!organizeOpId) return
  window.api.models.cancelOp(organizeOpId).catch(() => {
    /* 取消通道异常不影响整理主流程（结果由整理响应兜底） */
  })
}

/**
 * 一键移动文件（自动标签整理）：把选中的 LoRA 模型移动到模型库根目录的
 * LoRA 文件夹——已分配分类标签的移入 LoRA/<标签>/（主进程自动创建缺失的
 * 7 个标签子文件夹，已存在的不动），未标注 LoRA 移入 LoRA/ 根目录，
 * 元数据键随移动即时迁移。移动后 id 全部变化，整表重扫收敛；
 * 移动后文件夹名与标签一致，自动标签保持稳定。
 */
export async function batchOrganizeByTags() {
  const ids = [...state.multiSelect.ids]
  if (ids.length === 0 || state.multiSelect.busy) return
  const byId = modelById.value
  const moves = []
  for (const id of ids) {
    const m = byId.get(id)
    if (!m) continue
    if (LORA_TAG_KEYS.has(m.subCategory) || m.type === 'lora') {
      moves.push({ id, subCategory: m.subCategory || '' })
    }
  }
  if (moves.length === 0) {
    toast('info', '选中的模型均不是 LoRA，未做改动')
    return
  }
  if (
    !(await confirmDialog(
      `将在模型库根目录创建 LoRA 文件夹及其下 7 个分类子文件夹（已有的不动），并把 ${moves.length} 个 LoRA 模型移入对应分类子文件夹（未标注的移入 LoRA 根目录，元数据自动迁移）。继续吗？`,
    ))
  ) {
    return
  }
  const generation = acquireBatchBusy()
  // B20/F3：新批次开始即清空上一批次的失败明细（结果整体替换，不叠加）
  clearBatchFailures()
  // OPT-18：附带取消令牌，Esc 批量取消路径经 models:cancelOp 中止主进程循环
  organizeOpId =
    typeof crypto !== 'undefined' && crypto.randomUUID
      ? crypto.randomUUID()
      : `${Date.now()}-${Math.random()}`
  try {
    const res = await window.api.models
      .organizeByTags({ moves, opId: organizeOpId })
      .catch(() => null)
    if (!res || res.error) {
      toast('error', `一键移动失败: ${res?.error || '未知错误'}`)
      return
    }
    if (res.canceled) {
      toast(
        'warn',
        res.moved > 0
          ? `一键整理已取消（已完成 ${res.moved} 个，已完成部分保留）`
          : '一键整理已取消',
      )
      return
    }
    // id 已变化：源子树 + LoRA 目标子树（根子树覆盖全部标签子目录）一次
    // 局部扫描收敛（OPT-03，partialScanModels 内建回退全量兜底）
    const { partialScanModels, modelRelDirs } = await import('../partial-scan')
    if (!state.scanning) {
      // 先释放批量 busy 再触发收敛扫描（与导入链路同约定）：局部扫描的
      // 全量回退不应被批量互斥拦截
      state.multiSelect.busy = false
      await partialScanModels([
        ...modelRelDirs(moves.map((mv) => mv.id)),
        LORA_DIR,
      ])
    }
    const parts = []
    // B20/F3：主进程返回的逐项失败（{id, error}）直接保留进明细面板
    const failCount = reportBatchFailures(
      '一键移动文件',
      Array.isArray(res.failed) ? res.failed : [],
    )
    if (failCount > 0) parts.push(`失败 ${failCount} 个`)
    if (res.skipped?.length > 0) parts.push(`跳过 ${res.skipped.length} 个`)
    // sidecar 目标同名跳过/移动失败不吞掉：计数进提示（与改名链路同一承诺）
    const sidecarWarnCount = Array.isArray(res.sidecarWarnings)
      ? res.sidecarWarnings.length
      : 0
    if (sidecarWarnCount > 0)
      parts.push(`sidecar 未迁移 ${sidecarWarnCount} 个`)
    if (res.moved > 0)
      toast(
        res.failed?.length > 0 || sidecarWarnCount > 0 ? 'warn' : 'success',
        `已移动 ${res.moved} 个 LoRA 模型到分类文件夹${parts.length ? `（${parts.join('，')}）` : ''}`,
      )
    else toast('info', `未移动任何模型：${parts.join('，') || '无需移动'}`)
  } finally {
    // 代际门控（#177）：释放窗口内有新批量任务启动（代际已被推后）时，
    // busy/cancelRequested/organizeOpId 已归属新任务，旧收尾不得复位
    if (generation === batchGeneration) {
      organizeOpId = null
      state.multiSelect.busy = false
      state.multiSelect.cancelRequested = false
    }
  }
}

/**
 * 批量填入自动触发词（F3）：把各模型 safetensors 头部解析出的训练标签
 * 候选（ss_tag_frequency 高频词）写入其触发词字段。触发词是 LoRA 的
 * 「使用说明」，画图时找不到触发词是该品类最高频挫败点。
 * 仅处理「触发词为空且有候选」的模型——绝不覆盖用户已有标注
 * （与 sidecar 自动导入的「空字段才写入」同一原则）。
 */
export async function batchApplyTriggers() {
  const ids = [...state.multiSelect.ids]
  if (ids.length === 0 || state.multiSelect.busy) return
  const byId = modelById.value
  // 目标：有候选且当前无触发词的模型；其余静默跳过（汇总提示）
  /** @type {Array<Record<string, any>>} */
  const targets = []
  for (const id of ids) {
    const m = byId.get(id)
    const candidates = Array.isArray(m?.autoInfo?.triggerCandidates)
      ? m.autoInfo.triggerCandidates
      : []
    if (!m || m.triggerWords || candidates.length === 0) continue
    targets.push({ id, triggerWords: candidates.join(', ') })
  }
  if (targets.length === 0) {
    toast('info', '选中模型均已有触发词或无自动解析候选')
    return
  }
  const generation = acquireBatchBusy()
  clearBatchFailures()
  try {
    const results = await mapWithConcurrency(
      targets,
      ({ id, triggerWords }) =>
        window.api.models.saveModelData({ id, triggerWords }),
      16,
    )
    const metaMap = new Map()
    // B20/F3：逐项失败保留真实原因
    /** @type {Array<{id: string, error: any}>} */
    const failures = []
    results.forEach((r, i) => {
      // results 与 targets 一一对应（mapWithConcurrency 保持顺序）：cast 仅收窄类型
      if (r.status === 'fulfilled' && r.value?.meta)
        metaMap.set(
          /** @type {Record<string, any>} */ (targets[i]).id,
          r.value.meta,
        )
      else
        failures.push({
          id: /** @type {Record<string, any>} */ (targets[i]).id,
          error:
            r.status === 'rejected'
              ? r.reason?.message
              : r.value?.error || '未返回结果',
        })
    })
    const fail = reportBatchFailures('批量填入触发词', failures)
    const ok = applyMetaUpdates(metaMap, (meta) => ({
      triggerWords: meta.triggerWords || '',
      triggerWordsSource: meta.triggerWordsSource || '',
    }))
    const skipped = ids.length - targets.length
    const suffix =
      skipped > 0 ? `（${skipped} 个已有触发词或无候选，未改动）` : ''
    if (fail === 0) toast('success', `已为 ${ok} 个模型填入触发词${suffix}`)
    else
      toast('warn', `触发词填入完成：成功 ${ok} 个，失败 ${fail} 个${suffix}`)
  } finally {
    // 本链路不提前释放 busy（无收敛扫描窗口），门控为纯防御：仅当更新的
    // 批量任务已接管时跳过复位（#177 统一代际约定）
    if (generation === batchGeneration) {
      state.multiSelect.busy = false
      state.multiSelect.cancelRequested = false
    }
  }
}

/**
 * 批量启用/禁用的并发上限：rename + 元数据键迁移都是轻量元数据操作，
 * 取小并发即可把 IPC 往返与主进程校验重叠，又避免同目录大量并发改名。
 */
const TOGGLE_DISABLED_CONCURRENCY = 4

/**
 * 批量禁用/启用（F10）：调用 toggleDisabled 逐个改名（主进程按文件独立
 * 处理），全部完成后重扫刷新列表（文件 id 全部已变）并统一提示。
 * 禁用是可逆操作（去后缀即恢复）。
 *
 * PERF-TOGGLE：提交改为有界并发，而非逐项串行等待。主进程侧每次改名包含
 * 归属校验、目标存在性检查、rename 与元数据键迁移，这些步骤与 IPC 往返
 * 在串行实现中无法重叠，选中数百个模型时完成时间按数量线性叠加；改名处理
 * 使用 file-op 维护锁，该类型允许并发持有（maintenance-lock：file-op 彼此
 * 兼容，仅被大维护操作排除），因此并发不改变互斥语义。并发上限取小值：
 * 同目录批量 rename 属轻量元数据操作，无需像删除那样压到 8。
 * 语义保持不变：结果按输入顺序回填（失败明细顺序稳定）、取消后不再发起
 * 新项（在途项完成即保留）、结束后一次局部扫描收敛。
 * @param {boolean} disabled 目标状态
 */
export async function batchToggleDisabled(disabled) {
  const ids = [...state.multiSelect.ids]
  if (ids.length === 0 || state.multiSelect.busy) return
  const generation = acquireBatchBusy()
  clearBatchFailures()
  let ok = 0
  // B20/F3：逐项失败保留真实原因（按输入顺序回填，顺序稳定）
  /** @type {Array<{id: string, error: any}>} */
  const failures = []
  // 陈旧目标（重扫/改名后脱离当前列表）跳过：不发起 IPC，也不误报取消
  let stale = 0
  try {
    const results = await mapWithConcurrency(
      ids,
      async (id) => {
        // 取消后不再发起新项：在途项完成即保留（与旧串行实现的 break 同语义，
        // 差别仅是并发窗口内在途的若干项会一同完成）
        if (state.multiSelect.cancelRequested) {
          return { id, outcome: 'skipped' }
        }
        if (modelIndexOf(id) === undefined) return { id, outcome: 'stale' }
        const res = await window.api.models.toggleDisabled(id, disabled).catch(
          /** @param {any} err */
          (err) => ({ error: err.message }),
        )
        if (res && !res.error) return { id, outcome: 'ok' }
        return {
          id,
          outcome: 'failed',
          error: res?.error || '未返回结果',
        }
      },
      TOGGLE_DISABLED_CONCURRENCY,
    )
    results.forEach((r, i) => {
      // results 与 ids 一一对应（mapWithConcurrency 保持顺序）
      if (r.status === 'rejected') {
        failures.push({
          id: /** @type {string} */ (ids[i]),
          error: r.reason?.message || '未返回结果',
        })
        return
      }
      if (r.value.outcome === 'ok') ok += 1
      else if (r.value.outcome === 'stale') stale += 1
      else if (r.value.outcome === 'failed') {
        failures.push({ id: r.value.id, error: r.value.error || '未返回结果' })
      }
      // skipped（取消后未发起）不计入任何计数：done < ids.length 触发取消提示
    })
    if (ok > 0) {
      // id 已全部变化：收集所涉子树去重后一次局部扫描收敛（OPT-03）；
      // 取消场景同样需要刷新——已改名的部分必须同步到列表
      const { partialScanModels, modelRelDirs } =
        await import('../partial-scan')
      if (!state.scanning) {
        // 先释放批量 busy 再触发收敛扫描（与导入链路同约定）：局部扫描的
        // 全量回退不应被批量互斥拦截
        state.multiSelect.busy = false
        await partialScanModels(modelRelDirs(ids))
      }
    }
    const label = disabled ? '禁用' : '启用'
    const fail = reportBatchFailures(`批量${label}`, failures)
    const done = ok + fail + stale
    if (done < ids.length) {
      toast(
        'warn',
        `${label}已取消（完成 ${done}/${ids.length}）：已完成部分保留`,
      )
      return
    }
    if (fail === 0) toast('success', `已${label} ${ok} 个模型`)
    else toast('warn', `${label}完成：成功 ${ok} 个，失败 ${fail} 个`)
  } finally {
    // 代际门控（#177）：与一键整理同一踩踏窗口（先释放 busy 再收敛扫描）
    if (generation === batchGeneration) {
      state.multiSelect.busy = false
      state.multiSelect.cancelRequested = false
    }
  }
}

/**
 * 批量移入回收站（E4）：并发调用既有删除链路（含 sidecar 清理与元数据移除，
 * 主进程按文件独立处理、元数据走防抖原子持久化，可安全并发），全部 IPC
 * 结束后单趟移除已删除模型（O2）并统一提示。
 */
export async function batchDeleteModels() {
  const ids = [...state.multiSelect.ids]
  if (ids.length === 0 || state.multiSelect.busy) return
  const batchDeleteGeneration = acquireBatchBusy()
  clearBatchFailures()
  try {
    if (
      !(await confirmDialog(
        `确定将选中的 ${ids.length} 个模型移入系统回收站吗？`,
      ))
    ) {
      return
    }
    // 陈旧目标（重扫/改名后脱离当前列表）跳过不发起删除 IPC（与 civitai-queue 同语义）
    const targets = ids.filter((id) => modelIndexOf(id) !== undefined)
    // 文件删除（回收站）是较重 IO：并发上限低于元数据批量
    const results = await mapWithConcurrency(
      targets,
      (id) => window.api.models.deleteModel(id),
      8,
    )
    const deletedIds = new Set()
    // B20/F3：逐项失败保留真实原因，失败项可经明细面板重建选区重试
    /** @type {Array<{id: string, error: any}>} */
    const failures = []
    results.forEach((r, i) => {
      // results 与 targets 一一对应（mapWithConcurrency 保持顺序）：cast 仅收窄类型
      if (r.status === 'fulfilled' && !r.value?.error)
        deletedIds.add(targets[i])
      else
        failures.push({
          id: /** @type {string} */ (targets[i]),
          error:
            r.status === 'rejected'
              ? r.reason?.message
              : r.value?.error || '未返回结果',
        })
    })
    if (deletedIds.size > 0) {
      // 单趟移除：整体替换数组（须经 replaceModels 保持数组代理），selectedId 与多选选区同步按 Set 清理
      /** @type {Array<Record<string, any>>} */
      const models = state.models
      replaceModels(models.filter((m) => !deletedIds.has(m.id)))
      if (deletedIds.has(state.selectedId)) clearSelectedModel()
      state.multiSelect.ids = state.multiSelect.ids.filter(
        (id) => !deletedIds.has(id),
      )
    }
    const ok = deletedIds.size
    const fail = reportBatchFailures('批量删除', failures)
    if (fail === 0)
      toast('success', `已将 ${ok} 个模型移入回收站，可在系统回收站恢复`)
    else toast('warn', `删除完成：成功 ${ok} 个，失败 ${fail} 个`)
  } finally {
    // 与触发词批量同一纯防御门控（不提前释放 busy，正常路径恒匹配）
    if (batchDeleteGeneration === batchGeneration) {
      state.multiSelect.busy = false
      state.multiSelect.cancelRequested = false
    }
  }
}
