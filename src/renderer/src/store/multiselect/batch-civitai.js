import { state, modelIndexOf } from '../state'
import { toast, confirmDialog } from '../toast'
import { applyMetaUpdates } from '../meta-apply'
import { setModelCoverUrl } from '../cover-overrides'
import { modelById } from '../selectors'
import { reportBatchFailures, clearBatchFailures } from './batch-failures'
import { errorMessage } from '../../../../shared/error-text'

/**
 * 批量 Civitai 操作（O-4 自 multiselect.js 按域拆出）：
 * 分类标签分配（Civitai 分配标签）、批量识别、批量示例图采集。
 * 串行执行避免 Civitai API 压力与多 GB 文件并发哈希的磁盘抖动，
 * 期间更新 state.multiSelect.progress 供批量栏显示逐个进度。
 */

/**
 * 在途请求的取消令牌（O8）：批量任务每轮识别/分配附带 opId，Esc 批量取消
 * 时除标志位外经 models:cancelOp 中止在途反查——否则当前项要等哈希/网络/
 * 退避全部走完，取消最长可延迟数分钟（429 退避至 90s/请求）。
 * @type {string | null}
 */
let civitaiBatchOpId = null

/** 生成取消令牌（crypto 不可用时退化为时间戳+随机数，仅作唯一性用） */
function genCivitaiOpId() {
  return typeof crypto !== 'undefined' && crypto.randomUUID
    ? crypto.randomUUID()
    : `${Date.now()}-${Math.random()}`
}

/**
 * 请求取消在途的 Civitai 批量项（Esc 批量取消路径调用）：标志位之外的
 * 主进程中止信号；无在途请求时 no-op（令牌随任务 finally 复位）。
 */
export function cancelCivitaiBatchOp() {
  if (!civitaiBatchOpId) return
  window.api.models.cancelOp(civitaiBatchOpId).catch(() => {
    /* 取消通道异常不影响批量主流程（结果由各项响应兜底） */
  })
}

/**
 * 一键分配标签（Civitai，仅 LoRA）：对选中的 LoRA 模型逐个按已保存的
 * Civitai 链接查询分类并映射为本地分类标签（character→角色、style→风格、
 * concept→概念、clothing→服饰、background→背景、pose→姿势、tool→工具），
 * 映射成功时覆盖已有标签（分配语义）。串行执行避免 Civitai API 压力，
 * 期间更新 state.multiSelect.progress；非 LoRA/无链接/未映射/失败的模型
 * 计入汇总提示。
 */
export async function batchAssignCivitaiTags() {
  const ids = [...state.multiSelect.ids]
  if (ids.length === 0 || state.multiSelect.busy) return
  const byId = modelById.value
  // 仅 LoRA 参与分配（7 类标签是 LoRA 专属维度），非 LoRA 计入汇总
  /** @type {string[]} */
  const loraIds = []
  let notLora = 0
  for (const id of ids) {
    const m = byId.get(id)
    if (m?.type === 'lora') loraIds.push(id)
    else notLora += 1
  }
  if (loraIds.length === 0) {
    toast('info', '选中的模型均不是 LoRA，分类标签不适用')
    return
  }
  if (
    !(await confirmDialog(
      `将按 Civitai 分类为选中的 ${loraIds.length} 个 LoRA 模型分配分类标签（已有标签会被覆盖）。请求按限速串行执行，模型较多时需要几分钟。继续吗？`,
    ))
  ) {
    return
  }
  state.multiSelect.busy = true
  clearBatchFailures()
  civitaiBatchOpId = genCivitaiOpId()
  try {
    const metas = new Map()
    let skippedNoUrl = 0
    let unmapped = 0
    let notFound = 0
    // B20/F3：逐项失败保留真实原因（IPC 异常 message 或主进程 error 文案）
    const failures = []
    let firstError = ''
    for (let i = 0; i < loraIds.length; i++) {
      if (state.multiSelect.cancelRequested) break
      // i < length：下标必然有效，cast 仅收窄类型
      const id = /** @type {string} */ (loraIds[i])
      const m = byId.get(id)
      state.multiSelect.progress = `分配标签 ${i + 1}/${loraIds.length}：${m?.alias || m?.name || ''}`
      let res
      try {
        res = await window.api.models.civitaiCategory(id, civitaiBatchOpId)
      } catch (err) {
        failures.push({ id, error: errorMessage(err) || 'IPC 异常' })
        continue
      }
      // O8：在途项被取消中止（主进程返回 {canceled:true}）——当轮收尾
      if (res.canceled) break
      if (res.error) {
        failures.push({ id, error: res.error })
        if (!firstError) firstError = res.error
        continue
      }
      if (res.skipped) {
        if (res.reason === 'not-lora') notLora += 1
        else skippedNoUrl += 1
        continue
      }
      if (!res.found) {
        notFound += 1
        continue
      }
      if (res.unmapped) {
        unmapped += 1
        continue
      }
      if (res.meta) metas.set(id, res.meta)
    }
    const ok = applyMetaUpdates(metas, (meta) => ({
      subCategory: meta.subCategory || '',
    }))
    const failed = reportBatchFailures('Civitai 分配标签', failures)
    const done = ok + skippedNoUrl + unmapped + notFound + failed
    const parts = []
    if (notLora > 0) parts.push(`非 LoRA ${notLora} 个`)
    if (skippedNoUrl > 0)
      parts.push(
        `无 Civitai 链接 ${skippedNoUrl} 个（可先「识别 Civitai」补链接）`,
      )
    if (unmapped > 0) parts.push(`类型未映射 ${unmapped} 个`)
    if (notFound > 0) parts.push(`未收录 ${notFound} 个`)
    if (failed > 0)
      parts.push(`失败 ${failed} 个${firstError ? `（${firstError}）` : ''}`)
    if (done < loraIds.length) {
      toast(
        'warn',
        `标签分配已取消（完成 ${done}/${loraIds.length}）：已完成部分已保存`,
      )
      return
    }
    if (ok > 0)
      toast(
        failed > 0 ? 'warn' : 'success',
        `标签分配完成：成功 ${ok} 个${parts.length ? `，${parts.join('，')}` : ''}`,
      )
    else
      toast('info', `未分配任何标签：${parts.join('，') || '没有可处理的模型'}`)
  } finally {
    state.multiSelect.busy = false
    state.multiSelect.progress = ''
    state.multiSelect.cancelRequested = false
    civitaiBatchOpId = null
  }
}

/* ---------------- 批量 Civitai 识别与示例图采集 ---------------- */

/** 批量取示例图时每个模型导入的张数上限（识别结果按热度排序，取最前的几张） */
const BATCH_CIVITAI_IMAGES_PER_MODEL = 4

/**
 * 逐个串行识别模型集合（批量识别/取示例图共用）：
 * 复用单模型 civitaiIdentify IPC（哈希已在扫描期后台预热缓存，未命中才现场计算；
 * 串行避免多 GB 文件并发哈希的磁盘抖动与 Civitai API 压力）。
 * 识别期间更新 state.multiSelect.progress 供批量栏显示逐个进度。
 * found=false（哈希未被 Civitai 收录，如自训模型）不算失败，计入 notFound。
 * @param {string[]} ids 模型 id 列表
 * @param {string} label 进度文案前缀（如「识别中」）
 * @returns {Promise<{metas: Map<string, object>, notFound: number, failures: Array<{id: string, error: string}>, firstError: string, cancelled: boolean}>}
 *   metas 为识别成功模型 id → 最新元数据（含 civitaiUrl）；failures 为逐项失败
 *   （B20/F3：保留真实原因供失败明细面板）；firstError 为首条失败原因（供汇总
 *   提示定位，如网络抖动）；cancelled 为用户请求取消后提前收尾
 */
async function identifySequentially(ids, label) {
  const byId = modelById.value
  const metas = new Map()
  let notFound = 0
  const failures = []
  let firstError = ''
  // 陈旧目标（重扫/切库后脱离当前列表）跳过：不发起 IPC，也不误报取消
  let stale = 0
  for (let i = 0; i < ids.length; i++) {
    if (state.multiSelect.cancelRequested) break
    const id = ids[i]
    if (id === undefined || modelIndexOf(id) === undefined) {
      stale += 1
      continue
    }
    const m = byId.get(id)
    state.multiSelect.progress = `${label} ${i + 1}/${ids.length}：${m?.alias || m?.name || ''}`
    let res
    try {
      res = await window.api.models.civitaiIdentify(
        id,
        false,
        false,
        civitaiBatchOpId || undefined,
      )
    } catch (err) {
      failures.push({ id, error: errorMessage(err) || 'IPC 异常' })
      continue
    }
    // O8：在途项被取消中止（主进程返回 {canceled:true}）——当轮收尾，
    // 当前项未计入任何结果桶，由调用方的 cancelled 判定汇总
    if (res.canceled) break
    if (res.error) {
      failures.push({ id, error: res.error })
      if (!firstError) firstError = res.error
      continue
    }
    if (!res.found) {
      notFound += 1
      continue
    }
    if (res.meta) metas.set(id, res.meta)
  }
  state.multiSelect.progress = ''
  return {
    metas,
    notFound,
    failures,
    firstError,
    cancelled: metas.size + notFound + failures.length + stale < ids.length,
  }
}

/**
 * 批量 Civitai 识别：对选中模型逐个按文件哈希反查 Civitai 并保存模型页链接。
 * 结果经 applyMetaUpdates 单趟同步 civitaiUrl（O2）；未收录与失败仅计入汇总提示。
 */
export async function batchCivitaiIdentify() {
  const ids = [...state.multiSelect.ids]
  if (ids.length === 0 || state.multiSelect.busy) return
  state.multiSelect.busy = true
  clearBatchFailures()
  civitaiBatchOpId = genCivitaiOpId()
  try {
    const { metas, notFound, failures, firstError, cancelled } =
      await identifySequentially(ids, '识别中')
    const failed = reportBatchFailures('批量 Civitai 识别', failures)
    const ok = applyMetaUpdates(metas, (meta, cur) => ({
      civitaiUrl: meta.civitaiUrl || '',
      // 基底模型识别回填（F-2）：与单模型识别同一合并语义（本地已有值优先）
      baseModel: cur?.baseModel || meta.baseModel || '',
    }))
    const done = ok + notFound + failed
    const parts = []
    if (notFound > 0) parts.push(`未收录 ${notFound} 个`)
    if (failed > 0)
      parts.push(`失败 ${failed} 个${firstError ? `（${firstError}）` : ''}`)
    if (cancelled) {
      toast(
        'warn',
        `识别已取消（完成 ${done}/${ids.length}）：已识别部分已保存${parts.length ? `，${parts.join('，')}` : ''}`,
      )
      return
    }
    const text = `Civitai 识别完成：成功 ${ok} 个${parts.length ? `，${parts.join('，')}` : ''}`
    // 有成功即算完成（未收录不是失败）；存在失败则 warn 提醒查看
    if (ok > 0) toast(failed > 0 ? 'warn' : 'success', text)
    else toast('info', text)
  } finally {
    state.multiSelect.busy = false
    state.multiSelect.progress = ''
    state.multiSelect.cancelRequested = false
    civitaiBatchOpId = null
  }
}

/**
 * 批量获取示例图：对没有示例图的选中模型逐个「识别 + 导入前
 * BATCH_CIVITAI_IMAGES_PER_MODEL 张示例图」（下载/落盘/关联在主进程复用
 * 单模型导入链路）。跳过已有封面的模型——批量场景无法逐张勾选，重复导入
 * 会产生冗余封面，与「空缺才补」原则一致；识别顺带写入 civitaiUrl。
 */
export async function batchCivitaiImages() {
  const ids = [...state.multiSelect.ids]
  if (ids.length === 0 || state.multiSelect.busy) return
  const byId = modelById.value
  /** @type {string[]} */
  const targets = []
  let skippedHasCover = 0
  for (const id of ids) {
    const m = byId.get(id)
    if (!m) continue
    if (m.hasManualCover) {
      skippedHasCover += 1
      continue
    }
    targets.push(id)
  }
  if (targets.length === 0) {
    toast('info', '选中模型均已有示例图，未做改动')
    return
  }
  state.multiSelect.busy = true
  clearBatchFailures()
  civitaiBatchOpId = genCivitaiOpId()
  try {
    const metas = new Map()
    let okModels = 0
    let addedTotal = 0
    let notFound = 0
    // B20/F3：逐项失败保留真实原因
    const failures = []
    let firstError = ''
    for (let i = 0; i < targets.length; i++) {
      if (state.multiSelect.cancelRequested) break
      // i < length：下标必然有效，cast 仅收窄类型
      const id = /** @type {string} */ (targets[i])
      const m = byId.get(id)
      state.multiSelect.progress = `获取示例图 ${i + 1}/${targets.length}：${m?.alias || m?.name || ''}`
      // 识别（主进程顺带保存 civitaiUrl），失败计入 failed
      let res
      try {
        res = await window.api.models.civitaiIdentify(
          id,
          false,
          false,
          civitaiBatchOpId || undefined,
        )
      } catch (err) {
        failures.push({ id, error: errorMessage(err) || 'IPC 异常' })
        continue
      }
      // O8：在途项被取消中止——当轮收尾，由下方 done < targets 汇总取消
      if (res.canceled) break
      if (res.error) {
        failures.push({ id, error: res.error })
        if (!firstError) firstError = res.error
        continue
      }
      if (res.meta) metas.set(id, res.meta)
      const images = /** @type {Array<Record<string, any>>} */ (
        Array.isArray(res.info?.images) ? res.info.images : []
      )
      if (!res.found || images.length === 0) {
        notFound += 1
        continue
      }
      // IPC 结构化序列化不支持响应式 Proxy，仅传普通 {url}（与详情页导入同一处理）
      const picked = images
        .slice(0, BATCH_CIVITAI_IMAGES_PER_MODEL)
        .map((img) => ({ url: img.url }))
        .filter((img) => img.url)
      if (picked.length === 0) {
        notFound += 1
        continue
      }
      let imp
      try {
        imp = await window.api.models.civitaiImportImages(
          id,
          picked,
          civitaiBatchOpId || undefined,
        )
      } catch (err) {
        failures.push({ id, error: errorMessage(err) || 'IPC 异常' })
        continue
      }
      if (!imp || imp.error) {
        failures.push({ id, error: imp?.error || '未返回结果' })
        continue
      }
      // O8 收尾：在途单张下载被取消中止——当轮收尾，已落盘封面由下次
      // 扫描收敛（此处不应用封面响应，避免半份结果覆盖卡片状态）
      if (imp.canceled) break
      okModels += 1
      addedTotal += imp.added || 0
      // 封面结果就地同步（串行逐个应用；结构与 covers-store 同一约定）。
      // O2：批量循环内走 id→下标索引，避免每个模型一次全表 findIndex（O(n×m)）
      const idx = modelIndexOf(id)
      if (idx !== undefined) {
        /** @type {Array<Record<string, any>>} */
        const models = state.models
        models[idx] = {
          ...models[idx],
          cover: imp.cover,
          coverUrl: imp.coverUrl,
          covers: imp.covers || [],
          hasManualCover: (imp.covers || []).length > 0,
        }
        setModelCoverUrl(id, imp.coverUrl)
      }
    }
    applyMetaUpdates(metas, (meta, cur) => ({
      civitaiUrl: meta.civitaiUrl || '',
      baseModel: cur?.baseModel || meta.baseModel || '',
    }))
    const parts = []
    if (skippedHasCover > 0) parts.push(`已有示例图跳过 ${skippedHasCover} 个`)
    if (notFound > 0) parts.push(`未收录或无示例图 ${notFound} 个`)
    const failed = reportBatchFailures('批量获取示例图', failures)
    if (failed > 0)
      parts.push(`失败 ${failed} 个${firstError ? `（${firstError}）` : ''}`)
    const done = okModels + notFound + failed
    if (done < targets.length) {
      // 用户请求取消后提前收尾：已导入部分保留，汇总剩余未处理数量
      toast(
        'warn',
        `示例图获取已取消（完成 ${done}/${targets.length}）：已导入部分保留，未处理 ${targets.length - done} 个`,
      )
      return
    }
    if (okModels > 0) {
      const text =
        `已为 ${okModels} 个模型添加共 ${addedTotal} 张示例图` +
        (parts.length ? `（${parts.join('，')}）` : '')
      toast(failed > 0 ? 'warn' : 'success', text)
    } else {
      toast(
        'info',
        `未导入任何示例图：${parts.join('，') || '没有可导入的模型'}`,
      )
    }
  } finally {
    state.multiSelect.busy = false
    state.multiSelect.progress = ''
    state.multiSelect.cancelRequested = false
    civitaiBatchOpId = null
  }
}
