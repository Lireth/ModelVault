import { computed, reactive } from 'vue'
import { isLibraryBusy, state } from './state'
import { confirmDialog, toast } from './toast'
import { formatSize } from './format'
import { errorMessage } from '../../../shared/error-text'

/**
 * 跨库移动/复制（F-3，自 appStore 按域拆分的独立小仓库）：
 * 库选择浮层状态与传输编排。目标库列表来自已保存库（settings.modelsFolders
 * 去掉当前库）；传输经主进程 models:transferToLibrary（保持相对路径与元数据
 * 关联），成功后整表重扫收敛（move 模式源 id 已变化）。
 */

export const transferState = reactive({
  /** 选择浮层可见性 */
  visible: false,
  /** 待传输的当前库模型绝对路径 */
  ids: /** @type {string[]} */ ([]),
  /** 传输模式：'copy' 复制（源不动）/ 'move' 移动（成功后清理源） */
  mode: 'copy',
  /** 传输进行中（浮层确认按钮防连点） */
  busy: false,
  /** 传输进度（OPT-18：主进程 transferProgress 事件快照；null = 无进行中传输） */
  progress:
    /** @type {{ done: number, total: number, bytes: number, totalBytes: number, canceled?: boolean } | null} */
    (null),
})

/** 在途传输的取消令牌（OPT-18：models:cancelOp 据此中止，浮层取消按钮触发） */
/** @type {string|null} */
let activeTransferOpId = null

/**
 * 请求取消在途跨库传输：主进程在模型间隙收尾，已完成部分保留
 * （计划内未传输条目的目标元数据由主进程回滚）。
 */
export function cancelTransfer() {
  if (!activeTransferOpId) return
  window.api.models.cancelOp(activeTransferOpId).catch(() => {
    /* 取消通道异常不影响传输主流程（结果由传输响应兜底） */
  })
}

/** 可选目标库：已保存库列表去掉当前库（大小写不敏感，#191：与
 * removeRoot/switchRoot 的 toLowerCase 语义一致——modelsFolders 与
 * res.root 存在大小写漂移时，当前库不得以「其他库」身份出现在目标列表） */
export const transferTargets = computed(() =>
  /** @type {string[]} */ (state.settings.modelsFolders || []).filter(
    (f) =>
      typeof f === 'string' &&
      f &&
      f.toLowerCase() !== state.folder.toLowerCase(),
  ),
)

/**
 * 库名显示（目录名；盘符根回退完整路径）
 * @param {string} folder 库根目录绝对路径
 */
export function targetDisplayName(folder) {
  const norm = String(folder || '').replace(/[\\/]+$/, '')
  const base = norm.split(/[\\/]/).pop()
  return base || norm
}

/**
 * 打开跨库传输浮层（右键菜单/批量操作入口）。
 * @param {string[]|string} ids 单个模型路径或路径数组
 */
export function openTransferToLibrary(ids) {
  const list = Array.isArray(ids)
    ? ids.filter((x) => typeof x === 'string' && x)
    : [ids]
  if (list.length === 0) return
  if (transferTargets.value.length === 0) {
    toast('info', '当前只有这一个模型库，请先在侧栏添加其他模型库')
    return
  }
  transferState.ids = list
  // 批量默认复制（安全），单模型默认移动（整理语义）
  transferState.mode = list.length > 1 ? 'copy' : 'move'
  transferState.visible = true
}

/** 关闭浮层（传输进行中不可关闭） */
export function closeTransfer() {
  if (transferState.busy) return
  transferState.visible = false
  transferState.ids = []
}

/**
 * 传输收尾的收敛重扫（move 模式源 id 已变化 / copy 后目标库待扫描）。
 * 与切库、重扫等入口共用 isLibraryBusy 判定：任一在途任务持有扫描锁时
 * scanModels 会被入口守卫直接拒绝；旧实现只枚举三种标志（漏后台校验、
 * 识别队列、批量操作），被拒后静默返回，列表陈旧且无任何解释（#181）
 */
async function convergeAfterTransfer() {
  if (isLibraryBusy()) {
    toast(
      'warn',
      '传输已完成，但当前有其它任务在运行，请稍后重新扫描以刷新列表',
    )
    return
  }
  const { scanModels } = await import('./library')
  await scanModels()
}

/**
 * 预检风险摘要（F5）：无风险返回空串（不打断用户）；有风险时返回一句可确认
 * 的说明，覆盖「会被跳过 / 会失败 / 空间不足」三类后果。
 * @param {{conflicts: any[], missing: any[], outside: any[], spaceOk: boolean,
 *   totalBytes: number, freeBytes: number|null}} report 预检报告
 */
function describePrecheckRisks(report) {
  const parts = []
  if (report.conflicts.length > 0) {
    parts.push(`${report.conflicts.length} 个在目标库已有同名文件（将被跳过）`)
  }
  if (report.missing.length > 0) {
    parts.push(`${report.missing.length} 个源文件已不存在（将失败）`)
  }
  if (report.outside.length > 0) {
    parts.push(`${report.outside.length} 个不在当前库内（将失败）`)
  }
  if (report.spaceOk === false) {
    const need = formatSize(report.totalBytes)
    const free =
      report.freeBytes === null ? '未知' : formatSize(report.freeBytes)
    parts.push(`目标盘空间不足（需 ${need}，可用 ${free}）`)
  }
  return parts.join('；')
}

/**
 * 确认传输到目标库：调主进程链路并汇总反馈，成功后整表重扫。
 * @param {string} targetRoot 目标库根目录（浮层选择）
 */
export async function confirmTransfer(targetRoot) {
  if (!targetRoot || transferState.busy || transferState.ids.length === 0)
    return
  // 与切库/重扫/重定位同一忙态闸门：扫描、后台校验、导入、批量操作或识别
  // 队列在途时发起传输，收尾的收敛重扫必被 scanModels 入口守卫拒绝，
  // move 模式源已删而列表停留在旧快照（#181）
  if (isLibraryBusy()) {
    toast('warn', '正在扫描、校验、导入或批量操作中，请稍候')
    return
  }
  transferState.busy = true
  try {
    // F5 预检：确认前先把「会被跳过 / 会失败 / 空间不足」讲清楚，
    // 仅在有风险时追加一次确认（无风险路径不增加任何交互）
    const pre = await window.api.models.transferPrecheck({
      ids: transferState.ids,
      targetRoot,
      mode: transferState.mode,
    })
    if (pre?.error) {
      toast('error', pre.error)
      return
    }
    const risks = describePrecheckRisks(pre)
    if (risks) {
      const verb = pre.mode === 'move' ? '移动' : '复制'
      const proceed = await confirmDialog(
        `跨库${verb} ${pre.total} 个模型：${risks}。是否继续？`,
      )
      if (!proceed) return
    }
    // OPT-18：附带取消令牌，浮层取消按钮经 models:cancelOp 中止
    const opId =
      typeof crypto !== 'undefined' && crypto.randomUUID
        ? crypto.randomUUID()
        : `${Date.now()}-${Math.random()}`
    activeTransferOpId = opId
    transferState.progress = {
      done: 0,
      total: transferState.ids.length,
      bytes: 0,
      totalBytes: 0,
    }
    const res = await window.api.models.transferToLibrary(
      /**
       * @type {{ ids: string[], targetRoot: string, mode: string }}
       *   （opId 取消令牌实际透传主进程，preload 声明未记账：跨范围点位，
       *   就地 cast 保持运行时载荷不变）
       */
      ({
        ids: transferState.ids,
        targetRoot,
        mode: transferState.mode,
        opId,
      }),
    )
    if (res?.error) {
      toast('error', res.error)
      return
    }
    const verb = res.mode === 'move' ? '移动' : '复制'
    if (res?.canceled) {
      // 已取消：已完成部分保留（move 已清理源、copy 目标库待扫描），仍需重扫收敛
      toast(
        'warn',
        res.transferred > 0
          ? `跨库传输已取消（已完成 ${res.transferred} 个，已完成部分保留）`
          : '跨库传输已取消',
      )
      transferState.visible = false
      transferState.ids = []
      if (res.transferred > 0) await convergeAfterTransfer()
      return
    }
    const parts = []
    if (res.transferred > 0) parts.push(`${verb} ${res.transferred} 个`)
    if (res.skipped?.length > 0) parts.push(`跳过 ${res.skipped.length} 个`)
    if (res.failed?.length > 0) parts.push(`失败 ${res.failed.length} 个`)
    if (res.transferred > 0) {
      toast(
        res.failed?.length > 0 ? 'warn' : 'success',
        `跨库传输完成：${parts.join('，')}`,
      )
    } else {
      toast('info', `未传输任何模型：${parts.join('，') || '无可用项'}`)
    }
    transferState.visible = false
    transferState.ids = []
    // move 模式源 id 已变化、copy 后目标库待扫描：整表重扫收敛
    await convergeAfterTransfer()
  } catch (err) {
    toast('error', `跨库传输失败: ${errorMessage(err)}`)
  } finally {
    activeTransferOpId = null
    transferState.progress = null
    transferState.busy = false
  }
}
