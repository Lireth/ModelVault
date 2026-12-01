import fs from 'node:fs/promises'
import path from 'node:path'
import { BrowserWindow } from 'electron'
import logger from '../../logger'
import {
  getModelMeta,
  getSettings,
  setModelMeta,
  toRelKey,
} from '../../services/store'
import { classifyModel } from '../../services/scanner'
import { saveCoverBuffer } from '../../services/covers'
import {
  CIVITAI_DISABLED_ERROR,
  civitaiCompletePatch,
  downloadCivitaiImage,
  fetchCivitaiModelType,
  fetchCivitaiVersionByHash,
  parseCivitaiModelId,
} from '../../services/civitai'
import { createBatchedSender } from './batched-sender'
import {
  civitaiTagsToTag,
  civitaiTypeToTag,
} from '../../../shared/model-categories'
// OPT-13：单次导入的示例图数量上限与 schema 共用 shared 单一来源
import {
  CIVITAI_MISS_TTL_MS,
  MAX_IMPORT_IMAGES,
} from '../../../shared/app-enums'
import {
  computeAndCacheHash,
  requestHashWarmup,
  setWarmupProgressListener,
} from '../../services/hash-warmup'
import {
  appendCoverMeta,
  buildCoverResponse,
  refreshCoverThumbnail,
} from './covers'
import { resolveCoverSafe } from './decorate'
import { wrapHandler, checkModelIdInRoot } from '../handler'
import { errorName } from '../../../shared/error-text'

/**
 * Civitai 在线识别链路：
 * - identify：按文件 SHA256 反查 Civitai 模型版本，成功时把页面 URL 写入
 *   元数据（civitaiUrl）并回传识别信息（含示例图列表）；
 * - complete：重新反查后对空缺字段（触发词/备注）生成补丁并落盘，
 *   绝不覆盖用户已有标注；
 * - importImages：下载勾选的 Civitai 示例图（仅官方 CDN 白名单）并追加
 *   到模型封面列表（复用封面上传的落盘/关联/缩略图刷新链路）。
 * 大文件哈希计算可能耗时数十秒，渲染层需提供忙碌提示；哈希结果缓存于
 * 元数据的 hash/hashMtime 字段（文件未变更时免重算，与 relink 履书共用）。
 */

/**
 * Civitai 网络入口统一隐私门禁（OPT-03）：设置页的 civitaiEnabled 此前
 * 只控制渲染层入口显隐，主进程 handler 仍可被调用并发起网络请求。
 * 每个会触网的 handler 在业务逻辑之前同步读取当前库设置并 fail-closed。
 * @returns {{error: string}|null} 关闭时返回统一错误；开启时返回 null
 */
function rejectIfCivitaiDisabled() {
  return getSettings().civitaiEnabled === false
    ? { error: CIVITAI_DISABLED_ERROR }
    : null
}

/**
 * 确保拿到模型文件当前有效的 SHA256（命中 hashMtime 缓存时零读取），
 * 未命中时经预热服务统一入口计算（与后台预热共享进行中任务，同一模型
 * 同 mtime 只读盘计算一次，结果回写元数据缓存）。
 * @param {string} id 模型绝对路径
 * @param {Record<string, any>} meta 当前元数据（可为空对象）
 * @param {number} mtimeMs 文件当前 mtime
 * @returns {Promise<{hash: string, meta: object}>} 哈希与（可能已更新缓存字段的）最新元数据
 */
async function ensureHash(id, meta, mtimeMs) {
  if (meta.hash && meta.hashMtime === mtimeMs) {
    return { hash: meta.hash, meta }
  }
  let hash
  try {
    hash = await computeAndCacheHash(id, mtimeMs, { priority: true })
  } catch (err) {
    // 共享的后台任务可能被另一个前台任务抢占：本次识别重试一次（前台通道）
    if (errorName(err) !== 'PreemptedError') throw err
    hash = await computeAndCacheHash(id, mtimeMs, { priority: true })
  }
  // 重读最新元数据：哈希计算期间用户可能已并发保存其他字段
  return { hash, meta: getModelMeta(id) || meta }
}

/**
 * 未收录负缓存是否命中（OP-D）：同哈希识别 404（模型未被 Civitai 收录）
 * 后，静默期内跳过网络反查——全库批量识别对自训/其他来源模型零请求
 * （此前每轮重付 1.2s 节流 + API 往返，800 个未收录模型即 16 分钟纯 404）。
 * 失效条件任一即不命中：哈希变化（文件替换，miss 绑定的 civitaiMissHash
 * 不再匹配）、静默期到期（模型可能已被作者上架）。详情页手动识别 force
 * 绕过缓存（用户显式请求最新结果），命中后仍会刷新静默期。
 * @param {Record<string, any>} meta 最新元数据（ensureHash 返回）
 * @param {string} hash 本次识别的文件 SHA256
 * @returns {boolean}
 */
function isCivitaiMissCached(meta, hash) {
  return Boolean(
    meta?.civitaiMissHash === hash &&
    Number.isFinite(meta?.civitaiMissAt) &&
    meta.civitaiMissAt > 0 &&
    Date.now() - meta.civitaiMissAt < CIVITAI_MISS_TTL_MS,
  )
}

/** 注册 Civitai 识别链路的 IPC 处理器 */
export function registerCivitaiHandlers() {
  // 在线识别：哈希反查 Civitai，成功时保存模型页 URL。
  // FEAT-9：fillMissing=true 时顺带补全空缺触发词/备注（复用同一次反查
  // 结果生成补丁，与「一键补全」同一「绝不覆盖用户标注」原则；详情页
  // 单模型链路不传该字段，行为不变）
  // OP-D：force=true（详情页手动识别）绕过未收录负缓存取最新结果；
  // 批量链路不传 force——已确认未收录的模型零网络快速返回
  wrapHandler(
    'models:civitaiIdentify',
    async (event, { id, fillMissing, force } = {}, { signal } = {}) => {
      const disabled = rejectIfCivitaiDisabled()
      if (disabled) return disabled
      const invalid = checkModelIdInRoot(id)
      if (invalid) return { error: invalid }
      let stat
      try {
        stat = await fs.stat(id)
      } catch {
        return { error: '模型文件不存在' }
      }
      const { hash, meta } = await ensureHash(
        id,
        getModelMeta(id) || {},
        stat.mtimeMs,
      )
      if (force !== true && isCivitaiMissCached(meta, hash)) {
        logger.info(`Civitai 未收录负缓存命中（跳过网络反查）: ${id}`)
        return { found: false, cachedMiss: true }
      }
      // O8：opId 取消信号透传到网络反查——哈希计算不可中止（磁盘任务），
      // 取消在网络等待/节流/退避阶段即刻生效；中止以 AbortError 抛出，
      // wrapHandler 归一为 {canceled:true}
      const res = await fetchCivitaiVersionByHash(hash, signal)
      if (res.error) return { error: res.error }
      if (!res.found) {
        // 404 记入负缓存（写盘前重读最新元数据，与既有写模式一致）：
        // 静默期内批量识别不再为该哈希重复付网络成本
        const missed = getModelMeta(id) || meta
        setModelMeta(id, {
          ...missed,
          civitaiMissAt: Date.now(),
          civitaiMissHash: hash,
        })
        logger.info(`Civitai 无匹配记录: ${id}`)
        return { found: false }
      }
      // URL 写盘前重读最新元数据，避免覆盖哈希计算期间的用户并发保存。
      // baseModel 一并回填（F-2 筛选数据源）：已有值不覆盖（宁留旧不覆盖）；
      // 识别成功即清除未收录记录（模型上架后重新识别的自愈即刻生效）
      const latest = getModelMeta(id) || meta
      /** @type {Record<string, any>|null} */
      let patch = null
      /** @type {string[]} */
      let applied = []
      if (fillMissing === true) {
        const complete = civitaiCompletePatch(latest, res.info)
        patch = complete.patch || null
        applied = Array.isArray(complete.applied) ? complete.applied : []
      }
      const saved = setModelMeta(id, {
        ...latest,
        civitaiUrl: res.info.url,
        baseModel: latest.baseModel || res.info.baseModel || '',
        civitaiMissAt: 0,
        civitaiMissHash: '',
        ...(patch || {}),
      })
      logger.info(
        `Civitai 识别成功: ${id} -> ${res.info.url}${
          patch
            ? `（补全 ${applied.length ? applied.join('/') : '无空缺字段'}）`
            : ''
        }`,
      )
      return {
        found: true,
        url: res.info.url,
        info: {
          modelName: res.info.modelName,
          versionName: res.info.versionName,
          baseModel: res.info.baseModel,
          trainedWords: res.info.trainedWords,
          description: res.info.description,
          images: res.info.images,
        },
        ...(patch ? { applied } : null),
        meta: saved || null,
      }
    },
    { errorPrefix: 'Civitai 识别失败' },
  )

  // 一键补全：反查后仅填充空缺字段（触发词/备注），不覆盖任何用户标注
  wrapHandler(
    'models:civitaiComplete',
    async (event, { id } = {}, { signal } = {}) => {
      const disabled = rejectIfCivitaiDisabled()
      if (disabled) return disabled
      const invalid = checkModelIdInRoot(id)
      if (invalid) return { error: invalid }
      let stat
      try {
        stat = await fs.stat(id)
      } catch {
        return { error: '模型文件不存在' }
      }
      const { hash, meta } = await ensureHash(
        id,
        getModelMeta(id) || {},
        stat.mtimeMs,
      )
      const res = await fetchCivitaiVersionByHash(hash, signal)
      if (res.error) return { error: res.error }
      if (!res.found) return { found: false }
      const latest = getModelMeta(id) || meta
      const { patch, applied } = civitaiCompletePatch(latest, res.info)
      const saved = setModelMeta(id, {
        ...latest,
        civitaiUrl: res.info.url,
        baseModel: latest.baseModel || res.info.baseModel || '',
        ...patch,
      })
      logger.info(
        `Civitai 一键补全完成（${applied.length ? applied.join('/') : '无空缺字段'}）: ${id}`,
      )
      return {
        found: true,
        applied,
        meta: saved || null,
        info: {
          modelName: res.info.modelName,
          versionName: res.info.versionName,
        },
      }
    },
    { errorPrefix: 'Civitai 补全失败' },
  )

  // 一键分配标签（按 Civitai 分类，仅 LoRA 模型）：读取已保存的模型页链接，
  // 查询 Civitai 模型信息并映射为本地分类标签写盘。仅对扫描分类为 lora 的
  // 模型生效（7 类标签是 LoRA 专属维度）；Civitai API 的 type 字段只有
  // Lora/Checkpoint 等模型种类，character/style 等 7 类分类挂在 tags 里，
  // 故先查 type 再回退 tags。无链接/非 LoRA/未映射/失败的模型不做改动
  // （渲染层汇总提示）；映射成功时覆盖已有标签（分配语义）。
  wrapHandler(
    'models:civitaiCategory',
    async (event, { id } = {}, { signal } = {}) => {
      const disabled = rejectIfCivitaiDisabled()
      if (disabled) return disabled
      const invalid = checkModelIdInRoot(id)
      if (invalid) return { error: invalid }
      // 模型类型限制：按相对路径复算扫描分类，非 LoRA 直接跳过
      const rel = toRelKey(id)
      const segments = rel ? rel.split('/') : []
      if (classifyModel(segments.slice(0, -1), path.basename(id)) !== 'lora') {
        return { skipped: true, reason: 'not-lora' }
      }
      const meta = getModelMeta(id) || {}
      if (!meta.civitaiUrl) {
        return { skipped: true }
      }
      const modelId = parseCivitaiModelId(meta.civitaiUrl)
      if (!modelId) {
        return { skipped: true, reason: 'invalid-url' }
      }
      const res = await fetchCivitaiModelType(modelId, signal)
      if (res.error) return { error: res.error }
      if (!res.found) return { found: false }
      const tag = civitaiTypeToTag(res.type) || civitaiTagsToTag(res.tags)
      if (!tag) {
        // Civitai 模型的 type/tags 均不属于 7 个分类标签：保持现状
        return { found: true, unmapped: true, type: res.type }
      }
      // 写盘前重读最新元数据，避免覆盖查询期间的用户并发保存
      const latest = getModelMeta(id) || meta
      const saved = setModelMeta(id, { ...latest, subCategory: tag })
      logger.info(`Civitai 分类标签分配: ${id} -> ${tag}（${res.type}）`)
      return {
        found: true,
        subCategory: tag,
        type: res.type,
        meta: saved || null,
      }
    },
    { errorPrefix: 'Civitai 分类标签分配失败' },
  )

  // 示例图导入：下载勾选的图片（仅 Civitai CDN 白名单域名）并追加到封面列表。
  // 逐张串行下载/落盘/关联；单张失败不中断整批，结果按图反馈
  wrapHandler(
    'models:civitaiImportImages',
    async (event, { id, images } = {}, { signal } = {}) => {
      const disabled = rejectIfCivitaiDisabled()
      if (disabled) return disabled
      const invalid = checkModelIdInRoot(id)
      if (invalid) return { error: invalid }
      if (!Array.isArray(images) || images.length === 0) {
        return { error: '未选择要导入的示例图' }
      }
      if (images.length > MAX_IMPORT_IMAGES) {
        return { error: `单次最多导入 ${MAX_IMPORT_IMAGES} 张示例图` }
      }
      const win = BrowserWindow.fromWebContents(event.sender)
      const failed = []
      let added = 0
      /** @type {Record<string, any>|null} */
      let lastMeta = null
      for (const item of images) {
        // O8：取消信号在图片间隙检查——在途单张下载不打断，已导入部分保留
        if (signal?.aborted) {
          return { canceled: true, added, failed }
        }
        const url = item && typeof item.url === 'string' ? item.url : ''
        // O8 收尾：取消信号透传到单张下载（头部等待/响应体读取即刻中止），
        // 中止以 AbortError 上抛——已导入部分保留，响应归一为 canceled
        let dl
        try {
          dl = await downloadCivitaiImage(url, signal)
        } catch (err) {
          if (errorName(err) === 'AbortError') {
            return { canceled: true, added, failed }
          }
          throw err
        }
        if (dl.error) {
          failed.push({ url, error: dl.error })
          continue
        }
        const saved = await saveCoverBuffer(dl.buf, dl.ext)
        if (saved.error) {
          failed.push({ url, error: saved.error })
          continue
        }
        const applied = appendCoverMeta(id, saved.cover)
        if ('error' in applied) {
          failed.push({ url, error: applied.error })
          continue
        }
        added += 1
        lastMeta = applied.meta
      }
      if (added === 0) {
        return { error: failed[0]?.error || '示例图导入失败', failed }
      }
      logger.info(
        `Civitai 示例图导入完成: ${id}（成功 ${added} / 失败 ${failed.length}）`,
      )
      // added > 0  ⟹ 循环至少成功一次，lastMeta 必已赋值
      const finalMeta = /** @type {Record<string, any>} */ (lastMeta)
      await refreshCoverThumbnail(win, id, resolveCoverSafe(finalMeta.cover))
      return {
        added,
        failed,
        ...buildCoverResponse(resolveCoverSafe(finalMeta.cover), finalMeta),
      }
    },
    { errorPrefix: '示例图导入失败' },
  )

  // 哈希预热（详情页打开时由渲染层触发）：优先入队并立即开始后台计算，
  // 用户随后点击识别时哈希多半已缓存，识别秒回。入队即返回，不等待计算。
  wrapHandler('models:warmupHash', (event, { id } = {}) => {
    const invalid = checkModelIdInRoot(id)
    if (invalid) return { error: invalid }
    requestHashWarmup([id], { priority: true })
    return { ok: true }
  })
}

/**
 * 哈希完成事件合批（O2，OPT-22 起机器收敛于 batched-sender 单一实现）：
 * 预热服务对每个模型完成都会推送一条 active=false + id/hash 的事件。
 * 万级模型首轮预热时逐条 IPC 会让渲染层反复执行 O(n) 回填；
 * 这里在时间窗内累积为 { completions: [{id, hash}] } 一次送达。
 * 进行中进度（active=true）与队列状态事件仍即时转发——收到非完成事件前
 * 先刷新批次，保证「批次完成 → 后续 active 进度」的顺序不会倒置。
 */
const HASH_COMPLETION_FLUSH_MS = 150
const HASH_COMPLETION_MAX_BATCH = 200

/**
 * 预热进度事件：WarmupProgress 形状；合批完成事件额外携带 completions 列表
 * @typedef {import('../../services/hash-warmup').WarmupProgress & {completions?: Array<{id: string, hash: string}>}} WarmupProgressEvent
 */

/**
 * 向全部存活窗口广播预热事件
 * @param {WarmupProgressEvent} progress 进度快照
 */
function broadcastWarmupProgress(progress) {
  for (const win of BrowserWindow.getAllWindows()) {
    if (!win.isDestroyed()) {
      win.webContents.send('models:warmupProgress', progress)
    }
  }
}

const warmupCompletionSender = createBatchedSender({
  flushMs: HASH_COMPLETION_FLUSH_MS,
  maxBatch: HASH_COMPLETION_MAX_BATCH,
  // 载荷整形：批次事件的 done/remaining 取最后一条进度计数；
  // 广播到全部存活窗口（无单窗口上下文）
  deliver: (items) => {
    const meta = items[items.length - 1] || {}
    broadcastWarmupProgress({
      active: false,
      id: '',
      percent: 0,
      hashedBytes: 0,
      totalBytes: 0,
      done: Number.isFinite(meta.done) ? meta.done : 0,
      remaining: Number.isFinite(meta.remaining) ? meta.remaining : 0,
      hash: '',
      completions: items.map((c) => ({ id: c.id, hash: c.hash })),
    })
  },
})

/** 立即送达已累积的哈希完成批次 */
function flushWarmupCompletionBatch() {
  warmupCompletionSender.flush()
}

/**
 * 累积一个完成项；达到阈值立即发送，否则在时间窗后合并发送
 * @param {WarmupProgressEvent} progress 完成事件进度快照
 */
function queueHashCompletion(progress) {
  warmupCompletionSender.push(progress)
}

/**
 * 注册预热进度的跨窗口广播（与 setupStoreErrorForwarding 同一副作用注册模式）：
 * 预热在主进程后台进行，进度快照经 models:warmupProgress 事件推送渲染进程，
 * 渲染层据此在详情页展示当前模型的哈希进度标识。
 * 完成事件（active=false 且携带 hash）合批发送；其余事件即时转发。
 * 副作用注册：仅可由 registerModelIpcHandlers 调用时触发，严禁漂移到模块 import 时。
 */
export function setupWarmupProgressForwarding() {
  setWarmupProgressListener((progress) => {
    if (progress?.active === false && progress.id && progress.hash) {
      queueHashCompletion(progress)
      return
    }
    // 非完成事件：先刷新既有完成批次，避免旧的 active=false 覆盖随后到达的
    // active=true 进度（详情页进度标识会误清空）
    flushWarmupCompletionBatch()
    broadcastWarmupProgress(progress)
  })
}
