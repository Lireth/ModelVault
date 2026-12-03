import { createReadStream, createWriteStream } from 'node:fs'
import {
  Unzip,
  UnzipInflate,
  unzip,
  zip,
  Zip,
  ZipDeflate,
  ZipPassThrough,
} from 'fflate'
import { DATA_FILE } from './store'
import { LIB_COVERS_PREFIX, LIB_PREFIX, safeCoverName } from './backup-format'

/**
 * 备份 zip 流式编解码层（O2 拆分）：
 * 封装 fflate 的异步压缩/解压原语与备份包专用的流式读写，并集中实施
 * 不可信 zip 的解压限制（B-04）。不包含任何备份业务语义——调用方
 * （backup-export / backup-restore）只提供条目与回调。
 *
 * 流式设计动机（A-01/OPT-10）：
 * - 压缩/解压按分片让出事件循环，GB 级备份期间 IPC 与窗口交互不冻结；
 * - 封面逐个流经压缩流/直接落盘回调，内存峰值与封面总量解耦。
 */

/** 备份压缩级别（与历史 zipSync 一致） */
const ZIP_LEVEL = 6

/** 封面总字节上限：fflate 为内存打包，超大封面集会挤占主进程堆，超限引导手动复制 */
export const MAX_COVERS_BYTES = 1024 * 1024 * 1024

/* ---------------- 不可信 zip 解压限制（B-04） ---------------- */

/** 流式读取压缩包的块大小（1MB：解压分片让出事件循环） */
const UNZIP_CHUNK_SIZE = 1024 * 1024

/* ---------------- 解压时间片（PERF-UNZIP） ----------------
 * fflate 的 Unzip.push 是同步调用：压缩比越高，单次 push 展开的数据越多。
 * 实测 64MiB 全零条目（压缩后约 64KiB）在一次 push 内展开约 130ms，整段
 * 阻塞主线程。这里按条目压缩比把喂入切小，使单次 push 的输出有上界
 * （约 2MB、数毫秒），并在片间按时间预算让出事件循环；最终拼装同样分片
 * 拷贝，避免大条目（store.json ≤256MB、单封面 ≤64MB）形成同步长任务。
 */
/** 单次同步 inflate 的目标输出上限（字节）：按压缩比反推喂入分片 */
const UNZIP_MAX_OUTPUT_PER_PUSH = 2 * 1024 * 1024
/** 喂入分片下限（压缩比未知时的保守值；DEFLATE 最坏膨胀约 1032:1） */
const UNZIP_MIN_INGEST_SLICE = 2 * 1024
/** 喂入/拼装时间片预算（ms）：到达后让出事件循环 */
const UNZIP_TIME_SLICE_MS = 8
/** 解压结果拼装单次拷贝上限（字节） */
const UNZIP_CONCAT_SLICE = 4 * 1024 * 1024
/** ZIP 压缩方法 deflate（stored 等无需 inflate，使用最大分片减少 push 次数） */
const ZIP_METHOD_DEFLATE = 8
/** 条目数量上限：防止海量小条目拖垮解压与目录交换 */
const MAX_BACKUP_ENTRIES = 20000
/** 清单文件上限：正常仅数 KB，给足版本演进余量 */
const MAX_MANIFEST_BYTES = 256 * 1024
/** 库设置文件上限 */
const MAX_SETTINGS_BYTES = 8 * 1024 * 1024
/** store.json 上限（万级模型的标注仍远小于此值） */
const MAX_STORE_BYTES = 256 * 1024 * 1024
/** 单张封面上限（与导入封面时的 50MB 预检同量级） */
const MAX_COVER_ENTRY_BYTES = 64 * 1024 * 1024
/**
 * 解压总量上限：封面总量上限 + 元数据/设置/清单上限。
 * 该限制针对“声明大小缺失/伪造”的压缩包，以实际解出字节累计判定。
 */
const MAX_UNZIP_BYTES =
  MAX_COVERS_BYTES + MAX_STORE_BYTES + MAX_SETTINGS_BYTES + MAX_MANIFEST_BYTES

/**
 * 异步压缩备份包（A-01）：fflate 异步 zip 在无 Worker 环境下也按分片执行，
 * 每个分片之间让出事件循环——封面总量可达数百 MB 时，IPC 处理与窗口交互
 * 不再被 deflate 阻塞（同步 zipSync 会冻结整个主进程）。
 * @param {Record<string, Uint8Array>} files 条目名 → 内容字节
 * @returns {Promise<Uint8Array>} zip 字节
 */
export function zipBackupAsync(files) {
  return new Promise((resolve, reject) => {
    // fflate 对 null 入参容忍为空 zip（静默产出无内容备份，掩盖调用方错误），
    // 此处显式收窄契约
    if (!files || typeof files !== 'object') {
      reject(new Error('备份内容无效：缺少待压缩文件'))
      return
    }
    zip(files, { level: ZIP_LEVEL }, (err, data) => {
      if (err) reject(err)
      else resolve(data)
    })
  })
}

/**
 * 异步解压备份包（A-01）：与 zipBackupAsync 同理，解压 GB 级 zip 时
 * 分片让出事件循环，避免 importBackup 期间界面冻结。
 * @param {Uint8Array} bytes zip 字节
 * @returns {Promise<Record<string, Uint8Array>>} 条目名 → 内容字节
 */
export function unzipBackupAsync(bytes) {
  return new Promise((resolve, reject) => {
    unzip(bytes, (err, data) => {
      if (err) reject(err)
      else resolve(data)
    })
  })
}

/**
 * 流式写出备份 zip（OPT-10）：封面逐个读取并直接写入压缩流，不再把所有
 * 封面字节聚合进内存后再整体压缩；内存峰值从「全部封面」降为「单个读块」。
 * JSON 使用 deflate，封面通常已是压缩格式，使用 pass-through 避免无意义 CPU。
 *
 * 写盘背压（A4）：deflate 产出快于慢盘刷盘时，writeStream 会把未刷盘数据
 * 缓存在内存（峰值可逼近整个 zip）。输入侧（文本分块/封面读块）在每次喂入
 * 前等待 drain，未刷盘数据上限收敛到一个读块量级。
 *
 * @param {string} filePath 输出 zip 路径
 * @param {{settingsText: string, storeText?: string, manifestText: string,
 *   covers?: Array<{name: string, path: string}>}} contents
 * @param {{onProgress?: ((progress: {stage: string, done: number, total: number}) => void) | null}} [options]
 *   onProgress 条目级进度回调（P3-1）：每个条目（设置/元数据/封面/清单）
 *   写入完成后调用 {stage:'pack', done, total}；不传则零额外开销
 * @returns {Promise<void>} 写入完成
 */
export function writeBackupZipToFile(filePath, contents, { onProgress } = {}) {
  return new Promise((resolve, reject) => {
    const out = createWriteStream(filePath)
    let settled = false
    /** drain 等待者（写缓冲满后登记，drain 事件统一唤醒） */
    /** @type {Array<(value?: any) => void>} */
    let drainWaiters = []
    let writePending = false
    const fail = (/** @type {Error} */ err) => {
      if (settled) return
      settled = true
      const waiters = drainWaiters
      drainWaiters = []
      for (const w of waiters) w()
      out.destroy()
      reject(err)
    }
    out.on('error', fail)
    out.on('drain', () => {
      writePending = false
      const waiters = drainWaiters
      drainWaiters = []
      for (const w of waiters) w()
    })
    out.on('finish', () => {
      if (settled) return
      settled = true
      resolve()
    })

    const archive = new Zip((err, data, final) => {
      if (err) return fail(err)
      // Zip 输出回调是同步的：写缓冲满仅置位标记，由下一次输入喂入前的
      // waitDrain 拦截（超发量收敛为一个输入单元，无内存放大）
      if (data && data.length > 0 && !out.write(Buffer.from(data)))
        writePending = true
      if (final) out.end()
    })

    /** 输入侧喂入前的背压等待：写缓冲满时暂停喂压缩流直到 drain */
    const waitDrain = () =>
      writePending
        ? new Promise((r) => {
            drainWaiters.push(r)
          })
        : Promise.resolve()

    /** 文本喂入分块大小（与解压读块同量级：内存峰值与文本总量解耦） */
    const TEXT_CHUNK = UNZIP_CHUNK_SIZE

    /**
     * 分块喂入文本条目（A4）：整个文本一次性 push 会让 deflate 同步产出
     * 全部输出并在 out 写缓冲堆积；按块喂入 + 逐块等待 drain。
     * OPT-13：改为逐块 UTF-8 编码——此前 strToU8 整体编码让输入侧在喂入前
     * 同时持有全量文本（UTF-16）与全量字节副本，大 store.json 备份的内存
     * 峰值约为文本体积的 3 倍；分块后字节副本峰值降为单块大小。
     * 块边界按字符切分，块尾为高代理时回退一位保持代理对完整（astral
     * 字符不被切开产生替换字符）。
     * @param {string} name 条目名
     * @param {string} text 文本内容
     * @returns {Promise<void>}
     */
    const addText = async (name, text) => {
      const file = new ZipDeflate(name, { level: ZIP_LEVEL })
      archive.add(file)
      if (text.length === 0) {
        file.push(new Uint8Array(0), true)
        return
      }
      const encoder = new TextEncoder()
      let offset = 0
      while (offset < text.length) {
        await waitDrain()
        let end = Math.min(offset + TEXT_CHUNK, text.length)
        if (
          end < text.length &&
          text.charCodeAt(end - 1) >= 0xd800 &&
          text.charCodeAt(end - 1) < 0xdc00
        ) {
          // 块尾是高代理：回退一位保持代理对完整（TEXT_CHUNK ≥ 2 时不会死循环）
          end -= 1
        }
        const bytes = encoder.encode(text.slice(offset, end))
        const final = end >= text.length
        file.push(bytes, final)
        offset = end
      }
    }

    /**
     * 逐个封面流式写入：只保留当前读块（for-await 迭代天然尊重读流背压，
     * 写侧背压由 waitDrain 显式等待）
     * @param {{name: string, path: string}} cover 封面文件（名称 + 绝对路径）
     * @returns {Promise<void>} 写入完成（含流结束）后 resolve
     */
    const addCover = async (cover) => {
      const file = new ZipPassThrough(`${LIB_COVERS_PREFIX}${cover.name}`)
      archive.add(file)
      const stream = createReadStream(cover.path, {
        highWaterMark: UNZIP_CHUNK_SIZE,
      })
      try {
        for await (const chunk of stream) {
          // 读块为 Buffer（未设编码）；显式收窄以满足 fflate push 的 Uint8Array 形参
          await waitDrain()
          file.push(new Uint8Array(/** @type {Buffer} */ (chunk)))
        }
        file.push(new Uint8Array(0), true)
      } catch (err) {
        stream.destroy()
        throw err
      }
    }

    ;(async () => {
      // P3-1 条目级进度：总数 = 文本条目（设置/元数据/清单）+ 封面数；
      // 每完成一项推进一格，分钟级打包不再无反馈
      const coverCount = (contents.covers || []).length
      const total = 2 + (contents.storeText ? 1 : 0) + coverCount
      let done = 0
      const step = () => {
        done += 1
        onProgress?.({ stage: 'pack', done, total })
      }
      await addText('settings.json', contents.settingsText)
      step()
      if (contents.storeText) {
        await addText(`${LIB_PREFIX}${DATA_FILE}`, contents.storeText)
        step()
      }
      for (const cover of contents.covers || []) {
        await addCover(cover)
        step()
      }
      // manifest 放在最后：前面的条目均已成功加入后，清单才声明完整内容
      await addText('manifest.json', contents.manifestText)
      step()
      archive.end()
    })().catch(fail)
  })
}

/**
 * 人类可读的 MB 文案（错误提示用）
 * @param {number} bytes 字节数
 * @returns {string}
 */
function formatLimit(bytes) {
  return `${Math.floor(bytes / 1024 / 1024)}MB`
}

/**
 * 备份条目解压上限（B-04）：返回 0 表示不认识该条目，直接跳过不调用
 * start()（fflate 不会为其分配解压缓冲）。
 * @param {string} name zip 内条目名
 * @returns {number} 字节上限
 */
function backupEntryLimit(name) {
  if (name === 'manifest.json') return MAX_MANIFEST_BYTES
  if (name === 'settings.json') return MAX_SETTINGS_BYTES
  if (name === `${LIB_PREFIX}${DATA_FILE}`) return MAX_STORE_BYTES
  if (safeCoverName(name)) return MAX_COVER_ENTRY_BYTES
  return 0
}

/**
 * 让出完整事件循环轮次（PERF-UNZIP）：必须用 setTimeout 而非 setImmediate
 * ——后者的续体在同一 check 阶段继续同步执行，片间不会经过 timers 阶段，
 * 连续两次 push 之间主线程仍无让出机会。
 * @returns {Promise<void>}
 */
function yieldToEventLoop() {
  return new Promise((resolve) => {
    setTimeout(resolve, 0)
  })
}

/**
 * 当前条目的喂入分片大小（PERF-UNZIP）：
 * - 非 deflate（stored 等）没有膨胀，取最大分片减少 push 次数；
 * - deflate 且本地头含原始/压缩后大小时，按压缩比反推分片，使单次 push
 *   的输出不超过 UNZIP_MAX_OUTPUT_PER_PUSH；
 * - 压缩比未知（流式写入的 data descriptor）取保守下限，保证上界。
 * @param {{compression?: number, size?: number, originalSize?: number}} file
 *   fflate 解压条目（size=压缩后字节，originalSize=原始字节）
 * @returns {number} 分片字节数
 */
function ingestSliceFor(file) {
  if (file.compression !== ZIP_METHOD_DEFLATE) return UNZIP_CHUNK_SIZE
  const original = Number(file.originalSize)
  const compressed = Number(file.size)
  if (original > 0 && compressed > 0) {
    const ratio = Math.max(1, original / compressed)
    const bounded = Math.ceil(UNZIP_MAX_OUTPUT_PER_PUSH / ratio)
    return Math.min(UNZIP_CHUNK_SIZE, Math.max(UNZIP_MIN_INGEST_SLICE, bounded))
  }
  return UNZIP_MIN_INGEST_SLICE
}

/**
 * 分片合并解压结果（PERF-UNZIP）：旧实现在 ondata 的 final 回调内一次性
 * 拷贝整个条目，大条目会形成同步长任务；这里按 UNZIP_CONCAT_SLICE 分片
 * 拷贝并在片间让出事件循环（空/单块仍零额外分配）。
 * @param {Uint8Array[]} chunks 解压分块
 * @param {number} size 总字节数
 * @returns {Promise<Uint8Array>}
 */
async function concatBytesChunked(chunks, size) {
  if (chunks.length === 0) return new Uint8Array(0)
  // length===1 判定保证索引 0 必命中（类型 cast，运行时零改动）
  if (chunks.length === 1) return /** @type {Uint8Array} */ (chunks[0])
  const out = new Uint8Array(size)
  let offset = 0
  let sliceStartedAt = Date.now()
  for (const chunk of chunks) {
    let chunkOffset = 0
    while (chunkOffset < chunk.length) {
      const take = Math.min(UNZIP_CONCAT_SLICE, chunk.length - chunkOffset)
      out.set(chunk.subarray(chunkOffset, chunkOffset + take), offset)
      offset += take
      chunkOffset += take
      if (
        chunkOffset < chunk.length ||
        Date.now() - sliceStartedAt >= UNZIP_TIME_SLICE_MS
      ) {
        await yieldToEventLoop()
        sliceStartedAt = Date.now()
      }
    }
  }
  return out
}

/**
 * 流式解压备份 zip（B-04）：
 * - 逐块读取文件，不把整个压缩包读入内存；
 * - 只解压备份格式认识的条目，未知/不安全的封面条目直接跳过；
 * - 逐条与总量都设上限，压缩比再高也会在超限时立即中止；
 * - 重复条目直接拒绝（避免同名条目覆盖产生歧义）；
 * - PERF-UNZIP：按条目压缩比切分喂入并在片间让出事件循环，最终拼装分片
 *   拷贝——高压缩比条目不再在单个同步 push 内展开并阻塞主线程。
 *
 * @param {string} filePath zip 文件路径
 * @param {{manifestOnly?: boolean, stats?: {skippedCovers: number} | null,
 *   coverWriter?: ((name: string, data: Uint8Array) => Promise<void>) | null,
 *   skipCovers?: boolean,
 *   expectedCovers?: number,
 *   onProgress?: ((progress: {stage: string, done: number, total: number}) => void) | null}} [options]
 *   manifestOnly 仅解出 manifest.json；stats 用于回传被跳过的非法封面条目数；
 *   coverWriter 在封面条目解压完成时直接交给调用方落盘（OPT-10：不在内存
 *   聚合全部封面）；skipCovers 连封面解压也跳过（仅设置恢复场景）；
 *   expectedCovers 清单声明的封面总数（P3-1 进度分母，未知为 0）；
 *   onProgress 封面落盘完成时调用 {stage:'unpack', done, total}
 * @returns {Promise<Record<string, Uint8Array>>} 非封面条目名 → 内容
 */
export async function streamBackupZip(
  filePath,
  {
    manifestOnly = false,
    stats = null,
    coverWriter = null,
    skipCovers = false,
    expectedCovers = 0,
    onProgress = null,
  } = {},
) {
  // 无原型对象：条目名来自不可信 zip，避免任何特殊键影响查找语义
  const entries = Object.create(null)
  const seen = new Set()
  /** @type {Promise<void>[]} */
  const coverWrites = []
  /**
   * 封面写盘有界队列（O7）：此前每个封面解压完成即全并发落盘，数百封面
   * 会同时打开等量文件句柄并挤爆磁盘写队列（恢复期间整盘卡顿）。改为
   * 固定 worker 池：解压完成的条目先入 FIFO 队列，由不超过
   * COVER_WRITE_CONCURRENCY 个活跃写入领取执行；读取循环在队列积压超过
   * 阈值时暂停喂流（背压），未落盘条目的内存峰值收敛为
   * 「队列阈值 + 活跃数」个条目。结尾仍 await 全部队列任务，失败统一走 fail。
   */
  const COVER_WRITE_CONCURRENCY = 8
  const COVER_WRITE_BACKLOG_LIMIT = COVER_WRITE_CONCURRENCY
  /** @type {Array<{name: string, data: Uint8Array, settle: () => void}>} */
  const writeQueue = []
  let activeWrites = 0
  /** @type {((value?: void) => void) | null} */
  let backlogWaiter = null

  /** 队列积压回落到阈值内（或已失败）时唤醒解压读取循环 */
  const wakeBacklog = () => {
    if (!backlogWaiter) return
    if (!failure && writeQueue.length > COVER_WRITE_BACKLOG_LIMIT) return
    const wake = backlogWaiter
    backlogWaiter = null
    wake()
  }

  /** 封面落盘完成计数（P3-1 进度） */
  let coversDone = 0
  const reportCoverProgress = () => {
    coversDone += 1
    onProgress?.({ stage: 'unpack', done: coversDone, total: expectedCovers })
  }

  /** 活跃写入有空位时从队首领取任务执行（完成后再领取，失败统一 fail） */
  const startQueuedCoverWrites = () => {
    const writer = coverWriter
    if (!writer) return
    while (activeWrites < COVER_WRITE_CONCURRENCY && writeQueue.length > 0) {
      const task =
        /** @type {{name: string, data: Uint8Array, settle: () => void}} */ (
          writeQueue.shift()
        )
      activeWrites += 1
      Promise.resolve()
        .then(() => writer(task.name, task.data))
        .catch((writeErr) => {
          fail(writeErr)
        })
        .then(() => {
          activeWrites -= 1
          task.settle()
          reportCoverProgress()
          startQueuedCoverWrites()
          wakeBacklog()
        })
    }
  }
  let entryCount = 0
  let totalBytes = 0
  /** @type {unknown} */
  let failure = null
  const fail = (/** @type {unknown} */ err) => {
    if (!failure) failure = err
  }

  /**
   * 已完成解压、等待异步拼装的条目（PERF-UNZIP）：ondata 在 Unzip.push
   * 的同步调用栈内执行，不能在其中 await——大条目拼装交回读取循环分片完成。
   * @type {Array<{name: string, isCover: boolean,
   *   chunks: Uint8Array[], received: number}>}
   */
  const pendingFinalizes = []
  /**
   * 当前条目的喂入分片（onfile 按压缩比更新；跨条目边界即时生效）。
   * 初值取保守下限：解析到条目头之前无法得知压缩比，首个 push 必须足够小，
   * 否则整个高压缩比条目会在同一次同步调用里展开。
   */
  let ingestSlice = UNZIP_MIN_INGEST_SLICE

  /**
   * 拼装一个已完成解压的条目：分片拷贝（片间让出事件循环）后按封面/普通
   * 条目分流。
   * @param {{name: string, isCover: boolean, chunks: Uint8Array[],
   *   received: number}} job 待拼装条目
   */
  const finalizeEntry = async (job) => {
    const data = await concatBytesChunked(job.chunks, job.received)
    if (failure) return
    if (job.isCover && coverWriter) {
      // 封面在解压完成时交给有界写队列落盘（O7）；chunks 引用随条目结束
      // 释放，不会像旧实现那样把全部封面留在 entries 中直到恢复结束。
      // settle 经队列任务在写盘完成后兑现，结尾 Promise.all 才能覆盖
      // 尚未开始执行的排队任务
      const name = safeCoverName(job.name)
      /** @type {(value?: void) => void} */
      let settle = () => {}
      coverWrites.push(
        new Promise((resolve) => {
          settle = resolve
        }),
      )
      writeQueue.push({ name, data, settle })
      startQueuedCoverWrites()
      return
    }
    entries[job.name] = data
  }

  /** 依次拼装已完成的条目（保持条目顺序；失败后停止后续工作） */
  const drainPendingFinalizes = async () => {
    while (pendingFinalizes.length > 0 && !failure) {
      // 循环长度判定保证 shift 必命中（类型 cast，运行时零改动）
      const job =
        /** @type {{name: string, isCover: boolean, chunks: Uint8Array[],
         *   received: number}} */ (pendingFinalizes.shift())
      await finalizeEntry(job)
    }
  }

  const unzipper = new Unzip()
  unzipper.register(UnzipInflate)
  unzipper.onfile = (file) => {
    if (failure) return
    entryCount += 1
    if (entryCount > MAX_BACKUP_ENTRIES) {
      fail(new Error(`备份条目数量超过上限（${MAX_BACKUP_ENTRIES}）`))
      return
    }
    const isCover = file.name.startsWith(LIB_COVERS_PREFIX)
    if (isCover && skipCovers) {
      if (stats) stats.skippedCovers += 1
      return
    }
    const limit = manifestOnly
      ? file.name === 'manifest.json'
        ? MAX_MANIFEST_BYTES
        : 0
      : backupEntryLimit(file.name)
    // 不认识的条目（含路径穿越的封面名）不解压，直接跳过
    if (!limit) {
      if (!manifestOnly && stats && isCover) {
        stats.skippedCovers += 1
      }
      return
    }
    if (seen.has(file.name)) {
      fail(new Error(`备份包含重复条目: ${file.name}`))
      return
    }
    seen.add(file.name)
    // 头部声明大小可提前拒绝明显的压缩炸弹（缺失时由实际字节上限兜底）
    if (typeof file.originalSize === 'number' && file.originalSize > limit) {
      fail(
        new Error(
          `备份条目 ${file.name} 解压后超过 ${formatLimit(limit)} 上限`,
        ),
      )
      return
    }

    /** @type {Uint8Array[]} */
    const chunks = []
    let received = 0
    file.ondata = (err, chunk, final) => {
      if (failure) return
      if (err) {
        fail(err)
        return
      }
      if (chunk && chunk.length > 0) {
        received += chunk.length
        totalBytes += chunk.length
        if (received > limit) {
          fail(
            new Error(
              `备份条目 ${file.name} 解压后超过 ${formatLimit(limit)} 上限`,
            ),
          )
          file.terminate?.()
          return
        }
        if (totalBytes > MAX_UNZIP_BYTES) {
          fail(
            new Error(`备份解压总量超过 ${formatLimit(MAX_UNZIP_BYTES)} 上限`),
          )
          file.terminate?.()
          return
        }
        chunks.push(chunk)
      }
      if (!final) return
      // PERF-UNZIP：拼装移出同步回调（ondata 在 Unzip.push 内执行），
      // 由读取循环在 push 返回后分片完成，避免大条目阻塞主线程
      pendingFinalizes.push({
        name: file.name,
        isCover,
        chunks,
        received,
      })
    }
    // 按压缩比选择喂入分片：使单次 push 的展开量有上界（见 ingestSliceFor）
    ingestSlice = ingestSliceFor(file)
    try {
      file.start()
    } catch (err) {
      fail(err)
    }
  }

  const stream = createReadStream(filePath, { highWaterMark: UNZIP_CHUNK_SIZE })
  try {
    let sliceStartedAt = Date.now()
    for await (const chunk of stream) {
      if (failure) break
      // O7 背压：解压快于封面落盘时暂停喂流，等待写队列消化积压，
      // 避免未落盘条目在内存中无限堆积
      while (!failure && writeQueue.length > COVER_WRITE_BACKLOG_LIMIT) {
        await new Promise((resolve) => {
          backlogWaiter = resolve
        })
      }
      if (failure) break
      try {
        // PERF-UNZIP：按当前条目压缩比切分喂入，单次 push 的同步 inflate
        // 输出有上界；片间按时间预算让出事件循环（渲染/IPC 不被长任务阻塞）
        let offset = 0
        while (offset < chunk.length) {
          if (failure) break
          const end = Math.min(offset + ingestSlice, chunk.length)
          unzipper.push(chunk.subarray(offset, end), false)
          offset = end
          if (pendingFinalizes.length > 0) await drainPendingFinalizes()
          if (Date.now() - sliceStartedAt >= UNZIP_TIME_SLICE_MS) {
            await yieldToEventLoop()
            sliceStartedAt = Date.now()
          }
        }
      } catch (err) {
        fail(err)
        break
      }
    }
    // 结束流：触发剩余条目收尾（空条目在 final 时入待拼装队列）。
    // 即使中途已记录失败，也先等待已开始的封面写盘结束，再由调用方清理临时目录，
    // 避免删除目录时仍有写入在途。
    if (!failure) unzipper.push(new Uint8Array(0), true)
    await drainPendingFinalizes()
    if (coverWrites.length > 0) await Promise.all(coverWrites)
    if (failure) throw failure
    return entries
  } finally {
    stream.destroy()
  }
}

/**
 * 第一遍：只读 manifest.json（B-04 manifest-first）。
 * 校验格式/版本通过后再进行完整解压，避免为无效备份付出解压成本。
 * @param {string} filePath zip 文件路径
 * @returns {Promise<Uint8Array|null>} 清单内容；不存在返回 null
 */
export async function readBackupManifest(filePath) {
  const entries = await streamBackupZip(filePath, { manifestOnly: true })
  return entries['manifest.json'] || null
}

/**
 * 第二遍：解出恢复所需的设置/元数据/封面（带逐条与总量上限）。
 * @param {string} filePath zip 文件路径
 * @param {{coverWriter?: ((name: string, data: Uint8Array) => Promise<void>) | null,
 *   skipCovers?: boolean}} [options] coverWriter 封面落盘回调；skipCovers
 *   连封面解压也跳过（仅设置恢复场景）
 * @returns {Promise<{files: Record<string, Uint8Array>, skippedCovers: number}>}
 */
export async function unzipBackupEntries(filePath, options = {}) {
  const stats = { skippedCovers: 0 }
  const files = await streamBackupZip(filePath, {
    stats,
    coverWriter: options.coverWriter || null,
    skipCovers: options.skipCovers === true,
  })
  return { files, skippedCovers: stats.skippedCovers }
}
