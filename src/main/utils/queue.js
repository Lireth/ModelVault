/**
 * 带 head 下标的数组任务队列（PERF-QUEUE）：
 *
 * 大 backlog 下 `Array.shift` 每次都要移动全部剩余元素，n 次出队的最坏成本
 * 为 O(n²)（哈希预热队列/线程池等待队列可达数万条）。本队列用 head 下标
 * 消费：出队只推进下标并清引用，均摊 O(1)；已消费前缀达到一半时一次性压缩
 * （slice），把残余元素移动摊平。头部入队（优先任务插队）在 head>0 时直接
 * 占用空位，O(1)；仅 head=0 时退化为 Array.unshift（优先任务罕见，成本有界）。
 * 移除类操作（removeFirst/removeWhere）为 O(n)，只服务取消/降级等低频路径。
 */

/**
 * 任务队列接口。
 * @template T
 * @typedef {object} TaskQueue
 * @property {number} length 存活任务数（不含已消费前缀）
 * @property {(item: T) => void} push 尾部入队
 * @property {(item: T) => void} unshift 头部入队（优先任务插队）
 * @property {() => T|undefined} shift 头部出队（空队列返回 undefined）
 * @property {() => T|undefined} peek 查看队首（空队列返回 undefined）
 * @property {(predicate: (item: T) => boolean) => boolean} removeFirst
 *   移除首个匹配任务（成功返回 true）
 * @property {(predicate: (item: T) => boolean) => void} removeWhere
 *   移除全部匹配任务（保持其余元素相对顺序）
 * @property {() => void} clear 清空
 */

/**
 * 创建任务队列。
 * @template T = any
 * @returns {TaskQueue<T>}
 */
export function createTaskQueue() {
  /** @type {T[]} */
  let items = []
  let head = 0

  /** 已消费前缀达到存活量级时压缩一次，使元素移动摊还为 O(1) */
  function compact() {
    if (head === 0) return
    if (head >= items.length) {
      items = []
      head = 0
      return
    }
    if (head * 2 >= items.length) {
      items = items.slice(head)
      head = 0
    }
  }

  return {
    get length() {
      return items.length - head
    },
    push(item) {
      items.push(item)
    },
    unshift(item) {
      if (head > 0) items[--head] = item
      else items.unshift(item)
    },
    shift() {
      if (head >= items.length) return undefined
      const item = items[head]
      // 清引用：已消费任务不再被队列持有（大对象及时可回收）
      items[head] = /** @type {T} */ (undefined)
      head += 1
      compact()
      return item
    },
    peek() {
      return head < items.length ? items[head] : undefined
    },
    removeFirst(predicate) {
      for (let i = head; i < items.length; i += 1) {
        // 循环边界保证索引必命中（noUncheckedIndexedAccess 收窄）
        if (predicate(/** @type {T} */ (items[i]))) {
          items.splice(i, 1)
          return true
        }
      }
      return false
    },
    removeWhere(predicate) {
      /** @type {T[]} */
      const kept = []
      for (let i = head; i < items.length; i += 1) {
        // 循环边界保证索引必命中（noUncheckedIndexedAccess 收窄）
        const item = /** @type {T} */ (items[i])
        if (!predicate(item)) kept.push(item)
      }
      items = kept
      head = 0
    },
    clear() {
      items = []
      head = 0
    },
  }
}
