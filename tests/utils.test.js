import { describe, it, expect } from 'vitest'
import path from 'node:path'
import {
  isAllowedExternalUrl,
  parseWaitForPid,
  readResponseBytesLimited,
  relativeWithin,
  runWithConcurrency,
  samePathIgnoreCase,
  sameResolvedPathIgnoreCase,
  sanitizeLogText,
  waitForProcessExit,
  createTaskQueue,
} from '../src/main/utils'

/**
 * utils.isAllowedExternalUrl 单元测试（B3）：
 * 主进程唯一的外链拉起出口收敛点——setWindowOpenHandler（渲染进程
 * 可控的 window.open）与 updater 的下载页地址均经此校验：仅放行
 * https + 域名白名单，防止渲染层可控/上游 API 异常把用户引向任意站点。
 */

describe('createTaskQueue（PERF-QUEUE 大队列出队）', () => {
  it('FIFO 出入队、length/peek 与空队列行为', () => {
    const queue = createTaskQueue()
    expect(queue.length).toBe(0)
    expect(queue.shift()).toBeUndefined()
    expect(queue.peek()).toBeUndefined()
    queue.push('a')
    queue.push('b')
    expect(queue.length).toBe(2)
    expect(queue.peek()).toBe('a')
    expect(queue.shift()).toBe('a')
    expect(queue.shift()).toBe('b')
    expect(queue.length).toBe(0)
    expect(queue.shift()).toBeUndefined()
  })

  it('unshift 插队优先于已排队任务，消费后仍保持顺序', () => {
    const queue = createTaskQueue()
    queue.push('b0')
    queue.push('b1')
    // 先消费一项推进 head，再插队：验证空位复用不破坏顺序
    expect(queue.shift()).toBe('b0')
    queue.unshift('hot')
    queue.push('b2')
    expect([queue.shift(), queue.shift(), queue.shift()]).toEqual([
      'hot',
      'b1',
      'b2',
    ])
  })

  it('removeFirst/removeWhere 保持其余任务相对顺序并同步 length', () => {
    const queue = createTaskQueue()
    for (const id of ['a', 'b', 'c', 'd']) queue.push(id)
    expect(queue.removeFirst((item) => item === 'c')).toBe(true)
    expect(queue.removeFirst((item) => item === 'missing')).toBe(false)
    queue.removeWhere((item) => item === 'a' || item === 'd')
    expect(queue.length).toBe(1)
    expect(queue.shift()).toBe('b')
    expect(queue.shift()).toBeUndefined()
  })

  it('大量出队触发压缩后顺序不变（head 回收正确）', () => {
    const queue = createTaskQueue()
    for (let i = 0; i < 10; i += 1) queue.push(i)
    const drained = []
    for (let i = 0; i < 5; i += 1) drained.push(queue.shift())
    for (let i = 10; i < 15; i += 1) queue.push(i)
    while (queue.length > 0) drained.push(queue.shift())
    expect(drained).toEqual([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14])
  })

  it('clear 清空全部任务并复位长度', () => {
    const queue = createTaskQueue()
    queue.push(1)
    queue.push(2)
    queue.clear()
    expect(queue.length).toBe(0)
    expect(queue.shift()).toBeUndefined()
    queue.push(3)
    expect(queue.peek()).toBe(3)
  })
})

describe('isAllowedExternalUrl（B3 外链白名单）', () => {
  it('放行白名单域名的 https 地址', () => {
    expect(
      isAllowedExternalUrl(
        'https://github.com/Lireth/ModelVault/releases/latest',
      ),
    ).toBe(true)
    expect(isAllowedExternalUrl('https://github.com/')).toBe(true)
  })

  it('放行 Civitai 站点链接（red 识别站 + com 历史数据兼容）', () => {
    expect(
      isAllowedExternalUrl('https://civitai.red/models/123?modelVersionId=456'),
    ).toBe(true)
    expect(isAllowedExternalUrl('https://civitai.com/models/123')).toBe(true)
  })

  it('拒绝非 https 协议', () => {
    expect(isAllowedExternalUrl('http://github.com/x')).toBe(false)
    expect(isAllowedExternalUrl('file:///C:/Windows/system32/cmd.exe')).toBe(
      false,
    )
    expect(isAllowedExternalUrl('smb://nas/share')).toBe(false)
    expect(isAllowedExternalUrl('javascript:alert(1)')).toBe(false)
  })

  it('拒绝白名单外域名：含用户信息诱饵与外形相似域名', () => {
    // 用户信息段伪装（真实主机是 evil.com）
    expect(isAllowedExternalUrl('https://github.com@evil.com/')).toBe(false)
    // 外形相似/子域/端口变体
    expect(isAllowedExternalUrl('https://github.com.evil.com/')).toBe(false)
    expect(isAllowedExternalUrl('https://notgithub.com/')).toBe(false)
    expect(isAllowedExternalUrl('https://api.github.com/')).toBe(false)
    expect(isAllowedExternalUrl('https://github.com:8443/x')).toBe(false)
  })

  it('非法或空输入拒绝', () => {
    expect(isAllowedExternalUrl('not a url')).toBe(false)
    expect(isAllowedExternalUrl('')).toBe(false)
    expect(isAllowedExternalUrl(undefined)).toBe(false)
    expect(isAllowedExternalUrl(null)).toBe(false)
    expect(isAllowedExternalUrl(42)).toBe(false)
  })
})

/** 手动放行的延迟 Promise（控制 worker 时序用） */
function deferred() {
  let resolve
  const promise = new Promise((r) => {
    resolve = r
  })
  return { promise, resolve }
}

describe('runWithConcurrency（O-6 固定并发任务池）', () => {
  it('同时在途数不超过并发上限，且并发被用满', async () => {
    const tasks = Array.from({ length: 20 }, (_, i) => i)
    const gates = tasks.map(() => deferred())
    let inFlight = 0
    let maxInFlight = 0
    const processed = new Set()
    const pool = runWithConcurrency(
      tasks,
      async (task) => {
        inFlight += 1
        maxInFlight = Math.max(maxInFlight, inFlight)
        await gates[task].promise
        inFlight -= 1
        processed.add(task)
      },
      4,
    )
    // 全部放行后等待池排空
    for (const g of gates) g.resolve()
    await pool
    expect(maxInFlight).toBe(4)
    expect(processed.size).toBe(20)
  })

  it('任务数少于并发数时按任务数收敛（不空转）', async () => {
    const gates = Array.from({ length: 2 }, () => deferred())
    const started = []
    const pool = runWithConcurrency(
      [0, 1],
      async (task) => {
        started.push(task)
        await gates[task].promise
      },
      8,
    )
    gates.forEach((g) => g.resolve())
    await pool
    expect(started.length).toBe(2)
  })

  it('空任务列表与 0 并发均立即完成且不调用 worker', async () => {
    let calls = 0
    await runWithConcurrency(
      [],
      async () => {
        calls += 1
      },
      4,
    )
    await runWithConcurrency(
      [1, 2],
      async () => {
        calls += 1
      },
      0,
    )
    expect(calls).toBe(0)
  })

  it('按序消费任务（调度顺序与任务顺序一致）', async () => {
    const gates = Array.from({ length: 3 }, () => deferred())
    const order = []
    const pool = runWithConcurrency(
      ['a', 'b', 'c'],
      async (task) => {
        order.push(task)
        await gates[order.length - 1].promise
      },
      3,
    )
    gates.forEach((g) => g.resolve())
    await pool
    expect(order).toEqual(['a', 'b', 'c'])
  })

  it('worker 抛错时 reject（错误处理由调用方 worker 内负责）', async () => {
    await expect(
      runWithConcurrency(
        [1],
        async () => {
          throw new Error('boom')
        },
        2,
      ),
    ).rejects.toThrow('boom')
  })

  it('worker 失败后停止调度新任务，并等待在途任务全部完成才 reject（#44）', async () => {
    const gate = deferred()
    const started = []
    let outcome = null
    const pool = runWithConcurrency(
      [0, 1, 2, 3],
      async (task) => {
        started.push(task)
        if (task === 0) throw new Error('boom')
        await gate.promise
      },
      2,
    )
    pool.then(
      () => {
        outcome = 'resolved'
      },
      (err) => {
        outcome = err.message
      },
    )
    // 任务 0 已失败、任务 1 仍在途：2/3 不得再被调度，池也不得提前 settle
    // （修复前 Promise.all 立即 reject，在途任务逃逸调用方的清理窗口）
    await new Promise((resolve) => setImmediate(resolve))
    expect(started).toEqual([0, 1])
    expect(outcome).toBeNull()
    // 放行在途任务：池等待其完成后才以首个错误拒绝
    gate.resolve()
    await new Promise((resolve) => setImmediate(resolve))
    expect(outcome).toBe('boom')
  })
})

describe('网络响应体积上限（V-06）', () => {
  it('Content-Length 超限时立即拒绝，不读取响应体', async () => {
    const response = new Response('{}', {
      status: 200,
      headers: { 'Content-Length': String(2048) },
    })
    await expect(
      readResponseBytesLimited(response, 1024, '测试响应'),
    ).rejects.toThrow('测试响应过大')
  })

  it('无 Content-Length 时按实际读取字节中止', async () => {
    const response = new Response('x'.repeat(2048), { status: 200 })
    await expect(
      readResponseBytesLimited(response, 1024, '测试响应'),
    ).rejects.toThrow('测试响应过大')
  })

  it('未超限时返回完整内容', async () => {
    const response = new Response('hello', { status: 200 })
    await expect(
      readResponseBytesLimited(response, 1024, '测试响应'),
    ).resolves.toEqual(Buffer.from('hello'))
  })

  it('启用空闲超时后停滞的响应体按 TimeoutError 中止（OPT-17①）', async () => {
    // 先出一块字节后永久停滞：模拟 TCP 停滞。以毫秒级真实时钟窗口驱动
    // （假定时器会伪造流的微任务调度，见 store.test.js OPT-15 同款取舍）
    const stream = new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode('head'))
      },
    })
    const response = new Response(stream, { status: 200 })
    await expect(
      readResponseBytesLimited(response, 1024, '测试响应', {
        idleTimeoutMs: 30,
      }),
    ).rejects.toMatchObject({
      name: 'TimeoutError',
      message: expect.stringContaining('测试响应停滞'),
    })
  })

  it('持续到达的慢速流不受空闲超时影响，正常读满（OPT-17①）', async () => {
    // 每 5ms 到达一段、共 3 段，空闲窗口 50ms：合法慢速传输必须完整读满
    const stream = new ReadableStream({
      start(controller) {
        setTimeout(() => controller.enqueue(new TextEncoder().encode('a')), 5)
        setTimeout(() => controller.enqueue(new TextEncoder().encode('b')), 10)
        setTimeout(() => {
          controller.enqueue(new TextEncoder().encode('c'))
          controller.close()
        }, 15)
      },
    })
    const response = new Response(stream, { status: 200 })
    await expect(
      readResponseBytesLimited(response, 1024, '测试响应', {
        idleTimeoutMs: 50,
      }),
    ).resolves.toEqual(Buffer.from('abc'))
  })

  it('未启用空闲超时时保持原语义（停滞流由请求级 signal 兜底）', async () => {
    const stream = new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode('x'))
      },
    })
    const response = new Response(stream, { status: 200 })
    const pending = readResponseBytesLimited(response, 1024, '测试响应')
    await expect(
      Promise.race([
        pending,
        new Promise((resolve) =>
          setTimeout(() => resolve('still-pending'), 50),
        ),
      ]),
    ).resolves.toBe('still-pending')
  })
})

describe('更新启动等待（V-06）', () => {
  it('解析 --wait-for-pid，忽略非法值/自身 pid', () => {
    expect(parseWaitForPid(['electron', '.', '--wait-for-pid=12345'])).toBe(
      12345,
    )
    expect(parseWaitForPid(['--wait-for-pid=abc'])).toBe(0)
    expect(parseWaitForPid(['--wait-for-pid=-1'])).toBe(0)
    expect(parseWaitForPid([`--wait-for-pid=${process.pid}`])).toBe(0)
    expect(parseWaitForPid([])).toBe(0)
  })

  it('目标进程退出后返回 true', async () => {
    let checks = 0
    const exited = await waitForProcessExit(123, {
      timeoutMs: 500,
      intervalMs: 10,
      isAlive: () => {
        checks += 1
        return checks < 2
      },
    })
    expect(exited).toBe(true)
    expect(checks).toBeGreaterThanOrEqual(2)
  })

  it('超时仍存活返回 false', async () => {
    const exited = await waitForProcessExit(123, {
      timeoutMs: 30,
      intervalMs: 10,
      isAlive: () => true,
    })
    expect(exited).toBe(false)
  })
})

/**
 * relativeWithin 单元测试（O-1 路径归属判定单一实现）：
 * 该函数是扫描子树校验、关联存储相对键换算、mvimg 协议放行、导入目标校验、
 * 快照越界防御共用的唯一归属判定——大小写策略不一致曾是安全边界与数据关联
 * 边界漂移的根源，此处锁定各分支语义。
 */
describe('relativeWithin（O-1 路径归属判定）', () => {
  const root = path.join(path.sep, 'vault', 'library')

  it('根目录内返回相对路径，相等返回空串，越界返回 null', () => {
    expect(relativeWithin(path.join(root, 'lora', 'a.safetensors'), root)).toBe(
      path.join('lora', 'a.safetensors'),
    )
    expect(relativeWithin(root, root)).toBe('')
    expect(relativeWithin(path.join(path.sep, 'vault', 'other'), root)).toBe(
      null,
    )
    expect(relativeWithin(root, path.join(root, 'lora'))).toBe(null)
  })

  it('同前缀的兄弟目录不算包含（拒绝 ..evil 式前缀伪装）', () => {
    expect(
      relativeWithin(path.join(path.sep, 'vault', 'library-old', 'x'), root),
    ).toBe(null)
  })

  it('名为 ..foo 的合法子目录不被误判为越界', () => {
    expect(relativeWithin(path.join(root, '..foo', 'x'), root)).toBe(
      path.join('..foo', 'x'),
    )
  })

  it('大小写不敏感：仅大小写不同仍判定为包含，且返回值保留原始大小写', () => {
    const upper = path.join(
      path.sep,
      'Vault',
      'Library',
      'LoRA',
      'A.safetensors',
    )
    expect(relativeWithin(upper, root)).toBe(path.join('LoRA', 'A.safetensors'))
  })

  it('非字符串/空输入一律越界（防御渲染层传入的异常值）', () => {
    expect(relativeWithin('', root)).toBe(null)
    expect(relativeWithin(root, '')).toBe(null)
    expect(relativeWithin(undefined, root)).toBe(null)
    expect(relativeWithin(root, null)).toBe(null)
    expect(relativeWithin(42, root)).toBe(null)
  })
})

describe('路径大小写不敏感比较（C2 单一来源）', () => {
  it('samePathIgnoreCase：原样比较，仅大小写不敏感', () => {
    const p = path.resolve('mv-cmp-a', 'sub')
    expect(samePathIgnoreCase(p, p.toUpperCase())).toBe(true)
    // 原语层不做 resolve：尾斜杠视为不同（两侧来自同一内部来源时形态一致）
    expect(samePathIgnoreCase(p, p + path.sep)).toBe(false)
    expect(samePathIgnoreCase(p, path.resolve('mv-cmp-b'))).toBe(false)
    // 非字符串输入按 String 规整，不抛异常
    expect(samePathIgnoreCase(undefined, undefined)).toBe(true)
  })

  it('sameResolvedPathIgnoreCase：resolve 消除尾斜杠与相对段差异', () => {
    const p = path.resolve('mv-cmp-a', 'sub')
    expect(sameResolvedPathIgnoreCase(p, p + path.sep)).toBe(true)
    expect(
      sameResolvedPathIgnoreCase(path.dirname(p), path.join(p, '..')),
    ).toBe(true)
    expect(sameResolvedPathIgnoreCase(p, p.toUpperCase())).toBe(true)
    expect(sameResolvedPathIgnoreCase(p, path.resolve('mv-cmp-b'))).toBe(false)
  })
})

describe('sanitizeLogText（#66 日志伪造面）', () => {
  it('换行与回车替换为可见转义，日志保持单行', () => {
    expect(sanitizeLogText('a\nb')).toBe('a\\nb')
    expect(sanitizeLogText('a\r\nb')).toBe('a\\r\\nb')
    expect(sanitizeLogText('a\rb')).toBe('a\\rb')
    // %0A 解码后注入伪造 [INFO] 行的形态：换行被转义后无法拆行
    expect(sanitizeLogText('x.jpeg\n[INFO] 伪造日志行')).toBe(
      'x.jpeg\\n[INFO] 伪造日志行',
    )
  })

  it('制表符与其余 C0/C1 控制字符转义，普通文本原样保留', () => {
    expect(sanitizeLogText('a\tb')).toBe('a\\tb')
    // ESC（终端转义序列前缀）与 DEL 按 \xHH 呈现
    expect(sanitizeLogText('a\u001b[31mb')).toBe('a\\x1b[31mb')
    expect(sanitizeLogText('a\u007fb')).toBe('a\\x7fb')
    expect(sanitizeLogText('a\u009fb')).toBe('a\\x9fb')
    expect(sanitizeLogText('D:\\lib\\model.preview.png')).toBe(
      'D:\\lib\\model.preview.png',
    )
    expect(sanitizeLogText('https://image.civitai.com/a/b.jpeg')).toBe(
      'https://image.civitai.com/a/b.jpeg',
    )
    expect(sanitizeLogText('')).toBe('')
  })
})
