import {
  afterAll,
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  vi,
} from 'vitest'
import fs from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import {
  atomicWriteFile,
  beginRootReloadWindow,
  endRootReloadWindow,
  flushSettingsSave,
  flushStoreSave,
  getModelMeta,
  getModelIdsByAbsPath,
  getSettings,
  getCurrentRoot,
  getStorePersistenceStatus,
  isLibrarySettingsUnavailable,
  isInRoot,
  isRegisteredLibrary,
  loadData,
  loadSettings,
  normalizeStoreData,
  normalizeStoreDataAsync,
  reloadCurrentRootData,
  reloadLibrarySettings,
  removeModelMeta,
  renameModelMeta,
  repairMetaStore,
  resetSettingsSaveRetryForTests,
  resolveCover,
  saveStoreNow,
  saveStoreDeltaNow,
  setDataRoot,
  setModelMeta,
  setSettingsFlushAwaitTimeoutForTests,
  setSettingsSaveRetryDelayForTests,
  setStoreSaveErrorListener,
  suppressLibrarySettingsSave,
  switchDataRoot,
  updateSettings,
} from '../src/main/services/store'
import logger from '../src/main/logger'
import {
  normalizeLibrarySettings,
  setSettingsSaveDelayForTests,
} from '../src/main/services/store-settings'
import { normalizeBootstrapSettings } from '../src/main/services/store-settings-normalize'
import { LIBRARY_SETTING_KEYS } from '../src/shared/defaults'
import {
  computeJournalCompactThreshold,
  setSaveRetryDelayForTests,
  setSnapshotWorkerThresholdForTests,
} from '../src/main/services/store-meta-persist'
import { metaState } from '../src/main/services/store-meta-state'
import { fakeUserData } from './setup'

/**
 * store.js 单元测试（黑盒）：
 * - 元数据规范化（别名/标签/评分/参数旧版迁移/未知字段剔除）
 * - 路径关联（相对键、Windows 大小写不敏感兜底、越界拒绝）
 * - 哈希持久化校验
 * - atomicWriteFile 原子写入
 * 说明：模块级内存状态按 beforeEach 重置（切换临时根目录）。
 */

let root
const roots = []

/** 写入一个模型文件占位（仅为路径关联，不要求真实模型内容） */
async function touchModel(rel) {
  const abs = path.join(root, rel)
  await fs.mkdir(path.dirname(abs), { recursive: true })
  await fs.writeFile(abs, 'x')
  return abs
}

beforeEach(async () => {
  root = await fs.mkdtemp(path.join(os.tmpdir(), 'modelvault-store-'))
  roots.push(root)
  setDataRoot(root)
  await loadData()
})

// OPT-4：updateSettings 的落盘经防抖合并——用例结束后冲刷待写快照，
// 防止迟到的落盘把前序用例的设置写进共享夹具路径，干扰后续读盘断言
afterEach(async () => {
  await flushSettingsSave()
  setSettingsSaveDelayForTests(500)
  // OPT-15：落盘失败用例（含下方 B1 既有用例）会排程 10s 起的自动重试
  // 定时器——不清理则在后续用例的新根上触发补写，干扰他用例的磁盘断言
  if (metaState.offlineRetryTimer) {
    clearTimeout(metaState.offlineRetryTimer)
    metaState.offlineRetryTimer = null
  }
  metaState.saveRetryFailures = 0
  // O4：设置写盘重试/扣押状态一并复位，防止跨用例的迟到补写与扣押残留
  resetSettingsSaveRetryForTests()
})

// 只清理本文件创建的临时目录：删除整个系统临时目录会连带摧毁
// 并行运行的其他测试文件临时目录与 vite 转换缓存，造成偶发 ENOENT 失败
afterAll(async () => {
  for (const dir of roots) {
    await fs.rm(dir, { recursive: true, force: true }).catch(() => {})
  }
})

describe('元数据规范化', () => {
  it('基础字段：别名修剪、备注截断、未知字段剔除', async () => {
    const abs = await touchModel('a.safetensors')
    const meta = setModelMeta(abs, {
      alias: '  我的大模型  ',
      note: 'x'.repeat(3000),
      unknownField: 'should be dropped',
      params: { steps: 20 },
    })
    expect(meta.alias).toBe('我的大模型')
    expect(meta.note).toHaveLength(2000)
    expect(meta.unknownField).toBeUndefined()
    expect(meta.params.steps).toBe(20)
    // 重新读取（内存规范化结果一致）
    expect(getModelMeta(abs).alias).toBe('我的大模型')
  })

  it('评分越界回退 0，收藏仅接受 true', async () => {
    const abs = await touchModel('c.safetensors')
    expect(setModelMeta(abs, { rating: 9, favorite: 'yes' }).rating).toBe(0)
    expect(getModelMeta(abs).favorite).toBe(false)
    expect(setModelMeta(abs, { rating: 5, favorite: true }).favorite).toBe(true)
  })

  it('旧版参数迁移：cfg 单值 -> 区间，resMinW/resMinH -> 单值区间', async () => {
    const abs = await touchModel('d.safetensors')
    const meta = setModelMeta(abs, {
      params: { cfg: 7, resMinW: 512, resMinH: 768, steps: 25 },
    })
    expect(meta.params.cfgMin).toBe(7)
    expect(meta.params.cfgMax).toBe(7)
    expect(meta.params.resMin).toBe(512)
    expect(meta.params.steps).toBe(25)
  })

  it('旧版单封面字段迁移为多封面列表', async () => {
    const abs = await touchModel('e.safetensors')
    const meta = setModelMeta(abs, { cover: '.modelvault/covers/old.png' })
    expect(meta.covers).toEqual(['.modelvault/covers/old.png'])
    expect(meta.cover).toBe('.modelvault/covers/old.png')
  })

  it('sidecar 来源标记仅接受 sidecar，非法值剔除', async () => {
    const abs = await touchModel('src.safetensors')
    const meta = setModelMeta(abs, {
      note: 'n',
      noteSource: 'sidecar',
      triggerWords: 't',
      triggerWordsSource: 'sidecar',
    })
    expect(meta.noteSource).toBe('sidecar')
    expect(meta.triggerWordsSource).toBe('sidecar')
    const bad = setModelMeta(abs, {
      noteSource: 'other',
      triggerWordsSource: 1,
    })
    expect(bad.noteSource).toBe('')
    expect(bad.triggerWordsSource).toBe('')
  })

  it('使用轨迹字段规范化：时间取整、非法值/负数回退 0', async () => {
    const abs = await touchModel('usage.safetensors')
    const meta = setModelMeta(abs, {
      lastOpenedAt: 1700000000000.7,
      openCount: 3,
    })
    expect(meta.lastOpenedAt).toBe(1700000000001)
    expect(meta.openCount).toBe(3)

    const bad = setModelMeta(abs, {
      lastOpenedAt: -5,
      openCount: -2,
    })
    expect(bad.lastOpenedAt).toBe(0)
    expect(bad.openCount).toBe(0)

    const invalid = setModelMeta(abs, {
      lastOpenedAt: 'x',
      openCount: 2.5,
    })
    expect(invalid.lastOpenedAt).toBe(0)
    expect(invalid.openCount).toBe(0)
  })

  it('quickHash 快指纹缓存规范化：hex 小写收口、非法值清空（OP-C）', async () => {
    const abs = await touchModel('fp.safetensors')
    const meta = setModelMeta(abs, {
      quickHash: 'AB'.repeat(32),
      quickHashMtime: 12345,
    })
    expect(meta.quickHash).toBe('ab'.repeat(32))
    expect(meta.quickHashMtime).toBe(12345)
    // 非法指纹清空、非法 mtime 归零（与 hash/hashMtime 同款契约）
    const bad = setModelMeta(abs, {
      quickHash: 'not-a-hash',
      quickHashMtime: Number.NaN,
    })
    expect(bad.quickHash).toBe('')
    expect(bad.quickHashMtime).toBe(0)
  })

  it('civitaiMiss 负缓存字段规范化：哈希小写收口、时间取整、非法值清空（OP-D）', async () => {
    const abs = await touchModel('miss.safetensors')
    const meta = setModelMeta(abs, {
      civitaiMissHash: 'CD'.repeat(32),
      civitaiMissAt: 1700000000000.7,
    })
    expect(meta.civitaiMissHash).toBe('cd'.repeat(32))
    expect(meta.civitaiMissAt).toBe(1700000000001)
    const bad = setModelMeta(abs, {
      civitaiMissHash: 'nope',
      civitaiMissAt: -1,
    })
    expect(bad.civitaiMissHash).toBe('')
    expect(bad.civitaiMissAt).toBe(0)
  })
})

describe('不可信 store.json 清洗（B-04）', () => {
  it('normalizeStoreData 剔除 __proto__/constructor/prototype 键', () => {
    const parsed = JSON.parse(
      '{"models":{"__proto__":{"alias":"pwn"},"constructor":{"alias":"c"},' +
        '"prototype":{"alias":"p"},"ok.safetensors":{"note":"ok"}}}',
    )
    const data = normalizeStoreData(parsed)
    expect(Object.keys(data.models)).toEqual(['ok.safetensors'])
    expect(Object.getPrototypeOf(data.models)).toBe(Object.prototype)
    expect({}.alias).toBeUndefined()
  })

  it('normalizeModelMeta 截断 params.sampler/scheduler（#90）：自由字符串无界入库', () => {
    const data = normalizeStoreData({
      models: {
        'm.safetensors': {
          params: { sampler: 'x'.repeat(5000), scheduler: 'y'.repeat(5000) },
        },
      },
    })
    const params = data.models['m.safetensors'].params
    expect(params.sampler).toHaveLength(100)
    expect(params.scheduler).toHaveLength(100)
  })

  it('normalizeStoreData 剔除库外穿越形态键（.. 段/反斜杠/绝对形态）', () => {
    const parsed = JSON.parse(
      JSON.stringify({
        models: {
          '../evil.safetensors': { alias: 'up' },
          'a/../b.safetensors': { alias: 'mid' },
          'a\\b.safetensors': { alias: 'backslash' },
          '/abs.safetensors': { alias: 'abs' },
          'C:x.safetensors': { alias: 'drive' },
          'dir/model.safetensors': { alias: 'nested-ok' },
          'ok.safetensors': { alias: 'ok' },
        },
      }),
    )
    const data = normalizeStoreData(parsed)
    expect(Object.keys(data.models).sort()).toEqual([
      'dir/model.safetensors',
      'ok.safetensors',
    ])
  })

  it('normalizeStoreDataAsync 与同步实现逐字段一致（PERF-NORMALIZE）', async () => {
    const models = {
      '../evil.safetensors': { alias: 'up' },
      'a\\b.safetensors': { alias: 'backslash' },
      'ok.safetensors': {
        alias: '  ok  ',
        tags: [' 角色 ', '角色', '  '],
        nsfw: 'yes',
        params: { sampler: 'x'.repeat(5000), cfg: 7 },
        covers: ['.modelvault/covers/a.webp', 42],
      },
    }
    // 对象字面量的 __proto__ 只会改原型，须以自有属性构造后经 JSON 往返
    Object.defineProperty(models, '__proto__', {
      value: { alias: 'pwn' },
      enumerable: true,
      configurable: true,
      writable: true,
    })
    const parsed = JSON.parse(JSON.stringify({ version: 1, models }))
    const sync = normalizeStoreData(parsed)
    const asyncResult = await normalizeStoreDataAsync(parsed)
    expect(asyncResult).toEqual(sync)
    expect(Object.keys(asyncResult.models)).toEqual(['ok.safetensors'])
    expect(asyncResult.models['ok.safetensors'].params.sampler).toHaveLength(
      100,
    )
  })

  it('normalizeStoreDataAsync 在分片间让出事件循环（PERF-NORMALIZE）', async () => {
    const models = {}
    for (let i = 0; i < 20; i += 1) {
      models[`m${i}.safetensors`] = { note: `n${i}` }
    }
    const order = []
    // 先排一个宏任务：若规范化同步完成，结果 promise 的 then 会在微任务中
    // 先于任何宏任务落地（done 先入列）；分片让出后宏任务必然先执行
    setImmediate(() => order.push('immediate'))
    const result = await normalizeStoreDataAsync(
      { models },
      { chunkEntries: 1 },
    ).then((value) => {
      order.push('done')
      return value
    })
    expect(Object.keys(result.models)).toHaveLength(20)
    expect(order[0]).toBe('immediate')
  })

  it('磁盘加载时剔除危险键，后续保存也不会把危险键写回', async () => {
    await fs.mkdir(path.join(root, '.modelvault'), { recursive: true })
    await fs.writeFile(
      path.join(root, '.modelvault', 'store.json'),
      JSON.stringify({
        version: 1,
        models: {
          ['__proto__']: { alias: 'pwn' },
          'ok.safetensors': { note: 'ok' },
        },
      }),
    )

    await loadData()
    expect(getModelMeta(path.join(root, 'ok.safetensors'))?.note).toBe('ok')
    // 危险键未成为 data.models 的自有属性
    expect(getModelMeta(path.join(root, 'anything.safetensors'))).toBeNull()

    setModelMeta(path.join(root, 'ok.safetensors'), { note: 'ok2' })
    await flushStoreSave()
    const disk = JSON.parse(
      await fs.readFile(path.join(root, '.modelvault', 'store.json'), 'utf-8'),
    )
    expect(Object.prototype.hasOwnProperty.call(disk.models, '__proto__')).toBe(
      false,
    )
    expect(disk.models['ok.safetensors'].note).toBe('ok2')
  })
})

describe('路径关联', () => {
  it('越界路径拒绝保存', async () => {
    const outside = path.join(path.dirname(root), 'outside.safetensors')
    expect(setModelMeta(outside, { alias: 'x' })).toBeNull()
    expect(setModelMeta('', { alias: 'x' })).toBeNull()
  })

  it('Windows 大小写不敏感：路径仅大小写不同仍可关联', async () => {
    const abs = await touchModel('Case-Model.safetensors')
    const lower = abs.toLowerCase()
    if (lower === abs) return // 文件系统大小写不敏感时大小写变化无意义
    expect(isInRoot(lower)).toBe(true)
    const meta = setModelMeta(lower, { alias: '小写路径' })
    expect(meta).not.toBeNull()
    // 键按传入路径的相对形式记录，同一变体读取一致
    expect(getModelMeta(lower).alias).toBe('小写路径')
  })

  it('删除元数据', async () => {
    const abs = await touchModel('del.safetensors')
    setModelMeta(abs, { alias: '待删除' })
    expect(removeModelMeta(abs)).toBe(true)
    expect(getModelMeta(abs)).toBeNull()
    expect(removeModelMeta(abs)).toBe(false)
  })

  it('模型 id 列表按绝对路径返回（启动预热用，O1）', async () => {
    const a = await touchModel('id-a.safetensors')
    const b = await touchModel('nested/id-b.safetensors')
    setModelMeta(a, { alias: 'a' })
    setModelMeta(b, { alias: 'b' })
    expect(getModelIdsByAbsPath().sort()).toEqual([a, b].sort())
  })

  it('改名/移动后元数据键整体迁移：标注与哈希履历无缝跟随（F10/F11）', async () => {
    const oldAbs = await touchModel('move-old.safetensors')
    setModelMeta(oldAbs, {
      alias: '跟着走',
      rating: 5,
      hash: 'f'.repeat(64),
      hashMtime: 123,
    })
    const newAbs = path.join(root, 'move-new.safetensors.disabled')
    expect(renameModelMeta(oldAbs, newAbs)).toBe(true)
    // 旧键消失，新键携带全部标注（含哈希履历）
    expect(getModelMeta(oldAbs)).toBeNull()
    const moved = getModelMeta(newAbs)
    expect(moved?.alias).toBe('跟着走')
    expect(moved?.rating).toBe(5)
    expect(moved?.hash).toBe('f'.repeat(64))
    // 无旧数据/越界目标返回 false
    expect(
      renameModelMeta(
        path.join(root, 'none.safetensors'),
        path.join(root, 'x.safetensors'),
      ),
    ).toBe(false)
    expect(renameModelMeta(newAbs, 'D:\\库外\\x.safetensors')).toBe(false)
  })

  it('不安全键（__proto__）拒绝迁移：双向防线上下文一致（FIX-6）', async () => {
    const oldAbs = await touchModel('safe-old.safetensors')
    setModelMeta(oldAbs, { alias: '防护验证', rating: 4 })

    // newKey 为字面名 __proto__：旧实现会执行 models.__proto__ = meta 的
    // 原型写入（内存污染直至重载；journal/快照写侧不持久化但内存失真）
    expect(renameModelMeta(oldAbs, path.join(root, '__proto__'))).toBe(false)
    // 裸读 models['__proto__'] 恒返回对象原型（Object.prototype，无 alias
    // 字段）；若旧实现污染了原型，此处会读到迁移过去的源标注
    expect(getModelMeta(path.join(root, '__proto__'))?.alias).toBeUndefined()

    // oldKey 为字面名 __proto__：裸读返回 Object.prototype（真值），旧实现
    // 会把它当作 meta 顶替目标键的真实标注（数据损坏）
    expect(renameModelMeta(path.join(root, '__proto__'), oldAbs)).toBe(false)
    // 源标注完好：拒绝 ≠ 丢失，真实 meta 未被原型对象覆盖
    expect(getModelMeta(oldAbs)?.alias).toBe('防护验证')
    expect(getModelMeta(oldAbs)?.rating).toBe(4)
  })

  it('迁移目标键已有幽灵标注时被源标注顶替，且告警不静默（防标注丢失）', async () => {
    const oldAbs = await touchModel('ghost-old.safetensors')
    setModelMeta(oldAbs, { alias: '真实跟随', rating: 5 })
    const newAbs = path.join(root, 'ghost-new.safetensors')
    // 目标键预置幽灵标注（曾占用地路径的旧文件删除后残留）
    setModelMeta(newAbs, { alias: '幽灵残留', note: '旧文件的数据' })
    const warnSpy = vi.spyOn(logger, 'warn')
    try {
      expect(renameModelMeta(oldAbs, newAbs)).toBe(true)
    } finally {
      vi.restoreAllMocks()
    }
    const merged = getModelMeta(newAbs)
    // 跟随实际文件字节的源标注胜出；规范化字段集合固定，幽灵侧字段不混入
    expect(merged?.alias).toBe('真实跟随')
    expect(merged?.rating).toBe(5)
    expect(merged?.note).toBe('')
    expect(getModelMeta(oldAbs)).toBeNull()
    // 顶替必须留痕：日志携带被顶替侧摘要，供排查与诊断
    expect(warnSpy).toHaveBeenCalledWith(expect.stringContaining('幽灵标注'))
  })
})

describe('atomicWriteFile', () => {
  it('写入内容完整且不残留临时文件', async () => {
    const file = path.join(root, 'nested', 'dir', 'out.json')
    await atomicWriteFile(file, '{"ok":true}')
    expect(await fs.readFile(file, 'utf-8')).toBe('{"ok":true}')
    const siblings = await fs.readdir(path.dirname(file))
    expect(siblings.every((n) => !n.includes('.tmp'))).toBe(true)
  })

  it('并发写入同一文件使用互不相同的临时文件，内容不交错（A1）', async () => {
    const file = path.join(root, 'concurrent.json')
    const realRename = fs.rename.bind(fs)
    const renameSources = []
    vi.spyOn(fs, 'rename').mockImplementation(async (src, dst) => {
      renameSources.push(src)
      return realRename(src, dst)
    })
    try {
      await Promise.all([
        atomicWriteFile(file, '{"who":"first"}'),
        atomicWriteFile(file, '{"who":"second"}'),
      ])
    } finally {
      vi.restoreAllMocks()
    }
    // 若共享同一临时文件：后写方的 writeFile 会截断前写方内容、
    // 先行方的 rename 又会移走临时文件使后行方 ENOENT——两次写的临时路径必须不同
    // （rename 重试不改变临时路径，故按去重后集合断言）；
    // 此外 Windows 上并发替换同一目标会确定性 EPERM，atomicWriteFile 须退避重试使两次写均成功
    expect(new Set(renameSources).size).toBe(2)
    // 最终内容必为其中之一的完整内容（无交错字节）
    const final = await fs.readFile(file, 'utf-8')
    expect(['{"who":"first"}', '{"who":"second"}']).toContain(final)
    expect(() => JSON.parse(final)).not.toThrow()
  })

  it('rename 前对临时文件 fsync，确保断电后目标为完整内容（A2）', async () => {
    const file = path.join(root, 'durable.json')
    // 事件时间线：记录 fsync 与 rename 的先后（当前实现无 fsync，rename 先于一切）
    const timeline = []
    const realOpen = fs.open.bind(fs)
    const realRename = fs.rename.bind(fs)
    vi.spyOn(fs, 'open').mockImplementation(async (target, ...rest) => {
      const fh = await realOpen(target, ...rest)
      const realSync = fh.sync.bind(fh)
      fh.sync = async () => {
        timeline.push('sync')
        return realSync()
      }
      return fh
    })
    vi.spyOn(fs, 'rename').mockImplementation(async (src, dst) => {
      timeline.push('rename')
      return realRename(src, dst)
    })
    try {
      await atomicWriteFile(file, '{"durable":true}')
    } finally {
      vi.restoreAllMocks()
    }
    // 数据块必须先刷盘再更名：否则断电时 rename 可能已持久化而数据块未落盘，
    // 目标文件呈现"已更名但内容不完整/全零"
    expect(timeline.filter((e) => e === 'sync')).toHaveLength(1)
    expect(timeline.indexOf('sync')).toBeLessThan(timeline.indexOf('rename'))
    expect(await fs.readFile(file, 'utf-8')).toBe('{"durable":true}')
    const siblings = await fs.readdir(root)
    expect(siblings.every((n) => !n.includes('.tmp'))).toBe(true)
  })
})

describe('落盘失败通知（B1）', () => {
  // 说明：直接调用 saveStoreNow 触发落盘而非依赖 scheduleSave 的防抖 timer——
  // 全量并行跑测试时事件循环积压会无限推迟 timer 回调，轮询等待会产生竞态
  it('写入失败时经监听器上报错误', async () => {
    const abs = await touchModel('save-fail.safetensors')
    // 用同名普通文件占位 .modelvault 目录，使原子写临时文件必然失败（EEXIST/ENOTDIR）
    const dataDir = path.join(root, '.modelvault')
    await fs.rm(dataDir, { recursive: true, force: true })
    await fs.writeFile(dataDir, 'x')

    const errors = []
    setStoreSaveErrorListener((err) => errors.push(err))
    try {
      setModelMeta(abs, { alias: '测试' })
      await saveStoreNow()
      expect(errors.length).toBeGreaterThanOrEqual(1)
      expect(errors[0]).toBeInstanceOf(Error)
      expect(errors[0].message).toBeTruthy()
    } finally {
      setStoreSaveErrorListener(null)
    }
  })

  it('监听器自身抛异常时仅降级为日志，不中断保存流程', async () => {
    const abs = await touchModel('listener-throw.safetensors')
    const dataDir = path.join(root, '.modelvault')
    await fs.rm(dataDir, { recursive: true, force: true })
    await fs.writeFile(dataDir, 'x')

    let notified = 0
    setStoreSaveErrorListener(() => {
      notified += 1
      throw new Error('监听器内部错误')
    })
    try {
      setModelMeta(abs, { alias: '测试' })
      await saveStoreNow()
      // 失败已上报且保存流程未被监听器异常中断：内存态已更新，无未捕获异常
      expect(notified).toBeGreaterThanOrEqual(1)
      expect(getModelMeta(abs).alias).toBe('测试')
    } finally {
      setStoreSaveErrorListener(null)
    }
  })
})

describe('写盘异常自动重试（OPT-15）', () => {
  // 重试链路含真实 fs IO：vitest 假定时器的推进不让路给真实 IO 宏任务，
  // 在途写入会饿死到 useRealTimers 才续跑——故注入毫秒级基准间隔走真实
  // 时钟，以轮询等待替代 advanceTimersByTimeAsync（注入模式同
  // setSettingsSaveDelayForTests / setSnapshotWorkerThresholdForTests）
  const RETRY_BASE_MS = 20

  /** 将 .modelvault 占位为普通文件，使原子写临时文件必然失败（ENOTDIR） */
  async function occupyDataDir() {
    const dataDir = path.join(root, '.modelvault')
    await fs.rm(dataDir, { recursive: true, force: true })
    await fs.writeFile(dataDir, 'x')
    return dataDir
  }

  /** 轮询等待条件成立（真实时钟；deadline 内不成立返回 false） */
  async function waitFor(fn, deadlineMs = 5000) {
    const start = Date.now()
    while (!fn()) {
      if (Date.now() - start > deadlineMs) return false
      await new Promise((resolve) => setTimeout(resolve, 10))
    }
    return true
  }

  /** 丢弃 setModelMeta 附带的防抖定时器：失败计数只由显式保存与重试链驱动 */
  function discardDebouncedSave() {
    if (metaState.saveTimer) {
      clearTimeout(metaState.saveTimer)
      metaState.saveTimer = null
    }
  }

  beforeEach(() => {
    setSaveRetryDelayForTests(RETRY_BASE_MS)
  })

  afterEach(() => {
    setSaveRetryDelayForTests()
  })

  it('写盘异常后安排自动重试，恢复后补写成功并清零计数', async () => {
    const abs = await touchModel('retry-recover.safetensors')
    const dataDir = await occupyDataDir()
    const errors = []
    setStoreSaveErrorListener((err) => errors.push(err))
    try {
      setModelMeta(abs, { alias: '占用期修改' })
      discardDebouncedSave()
      await saveStoreNow()
      expect(errors.length).toBeGreaterThanOrEqual(1)
      // 异常路径与离线路径同等对待：脏数据保留在内存并排程自动补写
      expect(metaState.saveRetryFailures).toBe(1)
      expect(metaState.offlineRetryTimer).not.toBeNull()

      // 解除占用（目录由重试路径自行重建）：退避重试应自动补写成功
      await fs.rm(dataDir, { force: true })
      expect(
        await waitFor(
          () =>
            metaState.saveRetryFailures === 0 && !metaState.offlineRetryTimer,
        ),
      ).toBe(true)
      const text = await fs.readFile(
        path.join(root, '.modelvault', 'store.json'),
        'utf-8',
      )
      const key = path.relative(root, abs).split(path.sep).join('/')
      expect(JSON.parse(text).models[key].alias).toBe('占用期修改')
    } finally {
      setStoreSaveErrorListener(null)
    }
  })

  it('连续失败按指数退避，超限后暂停；再次编辑仍尝试但不再排程', async () => {
    const abs = await touchModel('retry-cap.safetensors')
    await occupyDataDir()
    setStoreSaveErrorListener(() => {})
    try {
      setModelMeta(abs, { alias: '首版' })
      discardDebouncedSave()
      await saveStoreNow()
      // 首次失败 + 5 次重试失败：退避 20/40/80/160/320ms 逐级翻倍
      expect(await waitFor(() => metaState.saveRetryFailures >= 6)).toBe(true)
      // 第 6 次重试（退避 640ms）失败后超上限：暂停自动重试，不再排程
      expect(
        await waitFor(
          () =>
            metaState.saveRetryFailures >= 7 && !metaState.offlineRetryTimer,
        ),
      ).toBe(true)

      // 用户再次编辑仍会尝试落盘（失败后内存数据保留，不排程新重试）
      setModelMeta(abs, { alias: '超限后编辑' })
      discardDebouncedSave()
      await saveStoreNow()
      expect(metaState.saveRetryFailures).toBeGreaterThanOrEqual(8)
      expect(metaState.offlineRetryTimer).toBeNull()
      expect(getModelMeta(abs).alias).toBe('超限后编辑')
    } finally {
      setStoreSaveErrorListener(null)
    }
  })
})

describe('持久化状态快照（O16 持久化状态中心）', () => {
  /** 丢弃 setModelMeta 附带的防抖定时器：状态断言只由显式保存驱动 */
  function discardDebouncedSave() {
    if (metaState.saveTimer) {
      clearTimeout(metaState.saveTimer)
      metaState.saveTimer = null
    }
  }

  it('映射内存状态：脏键/增量日志/写入保护/重试暂停', async () => {
    const abs = await touchModel('persist-status.safetensors')
    try {
      // 首次保存建立快照基线（此后增量保存才走日志路径）
      setModelMeta(abs, { alias: '基线' })
      discardDebouncedSave()
      await saveStoreNow()

      // 防抖窗口内的修改：内存脏键 > 0，落盘进度随保存链收敛
      setModelMeta(abs, { alias: '待落盘' })
      discardDebouncedSave()
      expect(getStorePersistenceStatus().dirtyKeys).toBeGreaterThan(0)
      await saveStoreDeltaNow()
      const afterDelta = getStorePersistenceStatus()
      expect(afterDelta.dirtyKeys).toBe(0)
      expect(afterDelta.journalEntries).toBeGreaterThan(0)
      await saveStoreNow()
      const afterSnapshot = getStorePersistenceStatus()
      expect(afterSnapshot.journalEntries).toBe(0)
      expect(afterSnapshot.dirtyKeys).toBe(0)

      // 写入保护（O1 fail-closed）与重试暂停直接映射 metaState
      metaState.loadUnavailable = true
      expect(getStorePersistenceStatus().loadUnavailable).toBe(true)
      metaState.loadUnavailable = false
      metaState.saveRetryFailures = 99
      expect(getStorePersistenceStatus().retryPaused).toBe(true)
      metaState.saveRetryFailures = 1
      expect(getStorePersistenceStatus().retryPaused).toBe(false)
    } finally {
      discardDebouncedSave()
      metaState.saveRetryFailures = 0
    }
  })

  it('落盘失败记录最近错误快照（at/message 供状态中心展示）', async () => {
    const abs = await touchModel('persist-status-error.safetensors')
    // 将 .modelvault 占位为普通文件，使原子写必然失败（ENOTDIR）
    const dataDir = path.join(root, '.modelvault')
    await fs.rm(dataDir, { recursive: true, force: true })
    await fs.writeFile(dataDir, 'x')
    try {
      setModelMeta(abs, { alias: '占用期修改' })
      discardDebouncedSave()
      await saveStoreNow()
      const status = getStorePersistenceStatus()
      expect(status.lastErrorAt).toBeGreaterThan(0)
      expect(status.lastErrorMessage).not.toBe('')
      expect(status.saveRetryFailures).toBeGreaterThanOrEqual(1)
    } finally {
      discardDebouncedSave()
      setStoreSaveErrorListener(null)
      await fs.rm(dataDir, { force: true })
    }
  })
})

describe('增量日志损坏恢复（O1 repairMetaStore）', () => {
  it('隔离损坏批次后可按内存健康状态重建快照', async () => {
    const dataDir = path.join(root, '.modelvault')
    const journalDir = path.join(dataDir, 'journal')
    await fs.mkdir(journalDir, { recursive: true })
    await fs.writeFile(
      path.join(dataDir, 'store.json'),
      JSON.stringify({
        version: 1,
        journalSeq: 0,
        models: { 'snap.safetensors': { alias: '快照' } },
      }),
      'utf-8',
    )
    await fs.writeFile(
      path.join(journalDir, 'delta-000000000001.json'),
      JSON.stringify({
        seq: 1,
        entries: [
          { op: 'set', key: 'good.safetensors', meta: { alias: '增量' } },
        ],
      }),
      'utf-8',
    )
    await fs.writeFile(
      path.join(journalDir, 'delta-000000000002.json'),
      '{broken',
      'utf-8',
    )

    await loadData()

    // 加载后：健康批次已回放、损坏批次已隔离并登记（O1 用户可感知）
    expect(metaState.data.models['good.safetensors'].alias).toBe('增量')
    expect(metaState.journalQuarantined).toEqual(['delta-000000000002.json'])
    expect(getStorePersistenceStatus().journalQuarantined).toBe(1)

    const res = await repairMetaStore()
    expect(res.repaired).toBe(true)
    // 修复后：日志目录清理、隔离记录清零、磁盘快照包含回放结果
    await expect(fs.access(journalDir)).rejects.toThrow()
    expect(getStorePersistenceStatus().journalQuarantined).toBe(0)
    expect(getStorePersistenceStatus().dirtyKeys).toBe(0)
    const onDisk = JSON.parse(
      await fs.readFile(path.join(dataDir, 'store.json'), 'utf-8'),
    )
    expect(onDisk.models['snap.safetensors'].alias).toBe('快照')
    expect(onDisk.models['good.safetensors'].alias).toBe('增量')
  })

  it('存储暂不可读时拒绝修复（防空数据覆盖磁盘）', async () => {
    const storeFile = path.join(root, '.modelvault', 'store.json')
    await fs.mkdir(path.join(root, '.modelvault'), { recursive: true })
    await fs.writeFile(storeFile, JSON.stringify({ version: 1, models: {} }))
    metaState.loadUnavailable = true
    try {
      const res = await repairMetaStore()
      expect(res.error).toContain('暂不可读')
      // 磁盘文件未被覆盖
      expect(JSON.parse(await fs.readFile(storeFile, 'utf-8')).version).toBe(1)
    } finally {
      metaState.loadUnavailable = false
    }
  })
})

describe('磁盘空间不足降级（O2）', () => {
  it('快照前空间预检不通过时保留脏数据并标记 diskFull，不排自动重试', async () => {
    const abs = await touchModel('disk-full.safetensors')
    const statfsSpy = vi
      .spyOn(fs, 'statfs')
      .mockResolvedValue(/** @type {any} */ ({ bavail: 0, bsize: 4096 }))
    try {
      setModelMeta(abs, { alias: '空间不足' })
      if (metaState.saveTimer) {
        clearTimeout(metaState.saveTimer)
        metaState.saveTimer = null
      }
      await saveStoreNow()

      const status = getStorePersistenceStatus()
      expect(status.diskFull).toBe(true)
      // 修改仍留在内存（不丢），且不再以 10s 周期重试必然失败的写入
      expect(status.dirtyKeys).toBeGreaterThan(0)
      expect(metaState.offlineRetryTimer).toBeNull()
      expect(status.lastErrorMessage).toContain('磁盘空间不足')

      // 空间恢复后的下一次落盘成功即解除降级
      statfsSpy.mockRestore()
      await saveStoreNow()
      const recovered = getStorePersistenceStatus()
      expect(recovered.diskFull).toBe(false)
      expect(recovered.dirtyKeys).toBe(0)
    } finally {
      statfsSpy.mockRestore()
      if (metaState.offlineRetryTimer) {
        clearTimeout(metaState.offlineRetryTimer)
        metaState.offlineRetryTimer = null
      }
      if (metaState.saveTimer) {
        clearTimeout(metaState.saveTimer)
        metaState.saveTimer = null
      }
    }
  })
})

describe('退出落盘 flushStoreSave', () => {
  it('取消未触发的防抖定时器，最新数据立即落盘', async () => {
    const abs = await touchModel('flush-idle.safetensors')
    setModelMeta(abs, { alias: '防抖中' })
    // saveTimer 尚未触发（SAVE_DELAY 500ms）：flush 应取消定时器并发起写入
    await flushStoreSave()
    const text = await fs.readFile(
      path.join(root, '.modelvault', 'store.json'),
      'utf-8',
    )
    const key = path.relative(root, abs).split(path.sep).join('/')
    expect(JSON.parse(text).models[key].alias).toBe('防抖中')
  })

  it('与进行中的写入并发时等待写盘链静止，返回后磁盘必为最新数据', async () => {
    const abs = await touchModel('flush-race.safetensors')
    setModelMeta(abs, { alias: '第一版' })
    const first = saveStoreNow() // 有意不 await：构造写盘进行中的场景
    setModelMeta(abs, { alias: '第二版' })
    // 无论首次写入是否已结束（在途则 flush 登记补写并等待），
    // flush 返回后磁盘都必须包含最后一次修改——退出路径不丢数据的语义保证
    await Promise.all([first, flushStoreSave()])
    const text = await fs.readFile(
      path.join(root, '.modelvault', 'store.json'),
      'utf-8',
    )
    const key = path.relative(root, abs).split(path.sep).join('/')
    expect(JSON.parse(text).models[key].alias).toBe('第二版')
  })
})

describe('O5 增量落盘与快照合并', () => {
  const journalDir = () => path.join(root, '.modelvault', 'journal')
  const storeFile = () => path.join(root, '.modelvault', 'store.json')

  it('背景保存只写变化键日志；重新加载回放日志；flush 合并为紧凑快照', async () => {
    const abs = await touchModel('delta.safetensors')
    const key = path.relative(root, abs).split(path.sep).join('/')
    setModelMeta(abs, { alias: 'v1' })
    await saveStoreNow()

    // 快照为紧凑 JSON（不再 pretty 缩进）
    const snapshotText = await fs.readFile(storeFile(), 'utf-8')
    expect(snapshotText).not.toContain('\n  ')

    setModelMeta(abs, { alias: 'v2', note: '增量备注' })
    await saveStoreDeltaNow()
    const batches = await fs.readdir(journalDir())
    expect(batches).toHaveLength(1)
    const batch = JSON.parse(
      await fs.readFile(path.join(journalDir(), batches[0]), 'utf-8'),
    )
    expect(batch.entries).toEqual([expect.objectContaining({ op: 'set', key })])
    // 未合并前 store.json 仍是旧值
    const diskBefore = JSON.parse(await fs.readFile(storeFile(), 'utf-8'))
    expect(diskBefore.models[key].alias).toBe('v1')

    // 模拟重启：快照 + 增量日志回放
    await loadData()
    expect(getModelMeta(abs).alias).toBe('v2')
    expect(getModelMeta(abs).note).toBe('增量备注')

    // flush（退出/备份/切库路径）强制合并
    await flushStoreSave()
    const diskAfter = JSON.parse(await fs.readFile(storeFile(), 'utf-8'))
    expect(diskAfter.models[key].alias).toBe('v2')
    await expect(fs.access(journalDir())).rejects.toThrow()
  })

  it('增量条目达到阈值时自动写全量快照并清空日志', async () => {
    await saveStoreNow() // 建立基线快照
    for (let i = 0; i < 200; i++) {
      setModelMeta(path.join(root, `bulk-${i}.safetensors`), { alias: `m${i}` })
    }
    await saveStoreDeltaNow()

    const disk = JSON.parse(await fs.readFile(storeFile(), 'utf-8'))
    expect(Object.keys(disk.models)).toHaveLength(200)
    await expect(fs.access(journalDir())).rejects.toThrow()
  })

  it('合并阈值按快照体积换算，并夹在 200~1000 条', () => {
    expect(computeJournalCompactThreshold(0)).toBe(200)
    expect(computeJournalCompactThreshold(NaN)).toBe(200)
    // 1MB 快照：1MB/8KB = 128，低于下限仍取 200
    expect(computeJournalCompactThreshold(1024 * 1024)).toBe(200)
    // 4MB：512；8MB 起封顶 1000
    expect(computeJournalCompactThreshold(4 * 1024 * 1024)).toBe(512)
    expect(computeJournalCompactThreshold(8 * 1024 * 1024)).toBe(1000)
    expect(computeJournalCompactThreshold(64 * 1024 * 1024)).toBe(1000)
  })

  it('快照写入/加载记录体积，作为阈值换算的数据来源', async () => {
    const abs = await touchModel('meta-size.safetensors')
    setModelMeta(abs, { alias: '体积' })
    await saveStoreNow()

    const size = (await fs.stat(storeFile())).size
    expect(metaState.snapshotBytes).toBe(size)
    // 小库快照远低于 8KB×200，阈值取下限
    expect(computeJournalCompactThreshold()).toBe(200)

    await loadData()
    expect(metaState.snapshotBytes).toBe(size)
    expect(computeJournalCompactThreshold()).toBe(200)
  })

  it('大快照不会在 200 条就整库重写：阈值放宽后仅追加日志', async () => {
    await saveStoreNow() // 建立基线快照
    // 模拟大库：上次快照体积 8MB（阈值封顶 1000 条）
    metaState.snapshotBytes = 8 * 1024 * 1024
    expect(computeJournalCompactThreshold()).toBe(1000)

    for (let i = 0; i < 200; i++) {
      setModelMeta(path.join(root, `big-${i}.safetensors`), { alias: `m${i}` })
    }
    await saveStoreDeltaNow()

    // 200 条未达 1000 条阈值：只写日志，store.json 未被整库重写
    const disk = JSON.parse(await fs.readFile(storeFile(), 'utf-8'))
    expect(Object.keys(disk.models)).toHaveLength(0)
    expect(metaState.journalEntryCount).toBe(200)
    expect((await fs.readdir(journalDir())).length).toBeGreaterThan(0)

    // 体积回落后阈值回到下限：同一累计量在下次保存即触发合并
    metaState.snapshotBytes = 0
    setModelMeta(path.join(root, 'trigger.safetensors'), { alias: 'trigger' })
    await saveStoreDeltaNow()
    const merged = JSON.parse(await fs.readFile(storeFile(), 'utf-8'))
    expect(Object.keys(merged.models)).toHaveLength(201)
    await expect(fs.access(journalDir())).rejects.toThrow()
  })

  it('增量日志记录删除操作并在回放中生效；无脏键时不写空批次', async () => {
    const abs = await touchModel('delete-delta.safetensors')
    setModelMeta(abs, { alias: '待删' })
    await saveStoreNow()
    await saveStoreDeltaNow() // 无脏键：不产生日志
    await expect(fs.access(journalDir())).rejects.toThrow()

    removeModelMeta(abs)
    await saveStoreDeltaNow()
    const batches = await fs.readdir(journalDir())
    const batch = JSON.parse(
      await fs.readFile(path.join(journalDir(), batches[0]), 'utf-8'),
    )
    expect(batch.entries).toEqual([
      { op: 'del', key: path.relative(root, abs).split(path.sep).join('/') },
    ])

    await loadData()
    expect(getModelMeta(abs)).toBeNull()
  })

  it('损坏的日志批次被隔离，后续批次仍正常回放', async () => {
    await saveStoreNow()
    await fs.mkdir(journalDir(), { recursive: true })
    await fs.writeFile(
      path.join(journalDir(), 'delta-000000000001.json'),
      '{broken!!',
    )
    await fs.writeFile(
      path.join(journalDir(), 'delta-000000000002.json'),
      JSON.stringify({
        seq: 2,
        entries: [
          { op: 'set', key: 'b.safetensors', meta: { alias: '后续批次' } },
        ],
      }),
    )
    // 合法 JSON 但缺少 entries：同样隔离并继续后续批次
    await fs.writeFile(
      path.join(journalDir(), 'delta-000000000003.json'),
      JSON.stringify({ seq: 3 }),
    )
    await fs.writeFile(
      path.join(journalDir(), 'delta-000000000004.json'),
      JSON.stringify({
        seq: 4,
        entries: [
          { op: 'set', key: 'c.safetensors', meta: { alias: '再后续' } },
        ],
      }),
    )

    await loadData()

    expect(getModelMeta(path.join(root, 'b.safetensors')).alias).toBe(
      '后续批次',
    )
    expect(getModelMeta(path.join(root, 'c.safetensors')).alias).toBe('再后续')
    await expect(
      fs.access(path.join(journalDir(), 'delta-000000000001.json')),
    ).rejects.toThrow()
    await expect(
      fs.access(path.join(journalDir(), 'delta-000000000003.json')),
    ).rejects.toThrow()
  })

  it('增量写盘期间的再次修改保留为脏，并由下一次增量补写最新值', async () => {
    const abs = await touchModel('race-delta.safetensors')
    setModelMeta(abs, { alias: 'base' })
    await saveStoreNow()

    setModelMeta(abs, { alias: 'v1' })
    const realRename = fs.rename.bind(fs)
    let releaseRename = () => {}
    const gate = new Promise((resolve) => {
      releaseRename = resolve
    })
    let gated = false
    vi.spyOn(fs, 'rename').mockImplementation(async (src, dst) => {
      if (!gated && src.includes('journal')) {
        gated = true
        await gate
      }
      return realRename(src, dst)
    })

    try {
      const first = saveStoreDeltaNow()
      await vi.waitFor(() => expect(gated).toBe(true))
      // 日志已按 v1 序列化但尚未改名完成：此刻的新修改不得被清出脏集合
      setModelMeta(abs, { alias: 'v2' })
      releaseRename()
      await first
      await saveStoreDeltaNow()
    } finally {
      vi.restoreAllMocks()
    }

    await loadData()
    expect(getModelMeta(abs).alias).toBe('v2')
  })

  it('快照代际之前的旧日志批次被跳过，不覆盖新快照', async () => {
    await fs.mkdir(path.join(root, '.modelvault'), { recursive: true })
    await fs.writeFile(
      storeFile(),
      JSON.stringify({
        version: 1,
        journalSeq: 2,
        models: { 'a.safetensors': { alias: 'snapshot' } },
      }),
    )
    await fs.mkdir(journalDir(), { recursive: true })
    const writeBatch = (seq, alias) =>
      fs.writeFile(
        path.join(journalDir(), `delta-${String(seq).padStart(12, '0')}.json`),
        JSON.stringify({
          seq,
          entries: [{ op: 'set', key: 'a.safetensors', meta: { alias } }],
        }),
      )
    await writeBatch(1, 'stale-1')
    await writeBatch(2, 'stale-2')
    await writeBatch(3, 'fresh')

    await loadData()

    expect(getModelMeta(path.join(root, 'a.safetensors')).alias).toBe('fresh')
  })

  it('快照 journalSeq 越界（外部编辑/损坏）回退 0，从头回放增量自愈', async () => {
    await fs.mkdir(path.join(root, '.modelvault'), { recursive: true })
    await fs.writeFile(
      storeFile(),
      JSON.stringify({
        version: 1,
        // 超大有限代际：不收口时后续正常增量全部被「快照已包含」跳过
        journalSeq: 1e15,
        models: { 'a.safetensors': { alias: 'snapshot' } },
      }),
    )
    await fs.mkdir(journalDir(), { recursive: true })
    await fs.writeFile(
      path.join(journalDir(), 'delta-000000000001.json'),
      JSON.stringify({
        seq: 1,
        entries: [
          { op: 'set', key: 'a.safetensors', meta: { alias: 'fresh' } },
        ],
      }),
    )

    await loadData()

    // 代际回退 0 → 批次重放，终态与代际合法时一致；不静默跳过增量
    expect(getModelMeta(path.join(root, 'a.safetensors')).alias).toBe('fresh')
    // 自愈后新批次从实际最大代际继续，保持 12 位零填充文件名
    setModelMeta(path.join(root, 'b.safetensors'), { alias: 'next' })
    await saveStoreDeltaNow()
    expect(await fs.readdir(journalDir())).toContain('delta-000000000002.json')
  })

  it('批次 seq 与文件名不一致或越界时按损坏隔离，条目不应用', async () => {
    await fs.mkdir(path.join(root, '.modelvault'), { recursive: true })
    await fs.writeFile(storeFile(), JSON.stringify({ version: 1, models: {} }))
    await fs.mkdir(journalDir(), { recursive: true })
    // 内容 seq 与文件名 seq 不一致：无法安全判定代际新旧
    await fs.writeFile(
      path.join(journalDir(), 'delta-000000000001.json'),
      JSON.stringify({
        seq: 999,
        entries: [
          { op: 'set', key: 'x.safetensors', meta: { alias: 'mismatch' } },
        ],
      }),
    )
    // seq 超出上界（文件名与内容一致）：按不可信输入隔离
    await fs.writeFile(
      path.join(journalDir(), 'delta-2000000001.json'),
      JSON.stringify({
        seq: 2000000001,
        entries: [
          { op: 'set', key: 'y.safetensors', meta: { alias: 'overflow' } },
        ],
      }),
    )

    await loadData()

    expect(getModelMeta(path.join(root, 'x.safetensors'))).toBeNull()
    expect(getModelMeta(path.join(root, 'y.safetensors'))).toBeNull()
    await expect(
      fs.access(path.join(journalDir(), 'delta-000000000001.json')),
    ).rejects.toThrow()
    await expect(
      fs.access(path.join(journalDir(), 'delta-2000000001.json')),
    ).rejects.toThrow()
  })

  it('空批次收尾不清目录探测 await 间隙新登记的脏键（#154）', async () => {
    const abs = await touchModel('delta-empty.safetensors')
    const key = path.relative(root, abs).split(path.sep).join('/')
    await saveStoreNow() // 建立基线快照，使下一次保存走增量日志分支

    // 直接注入不可写键构造「全批命中 isUnsafeModelKey 过滤 → 空 entries」
    // 批次（data 键恒为安全键，正常写入流程不会自然产生该批次）
    metaState.dirtyKeys.add('__proto__')

    // 门控 ensureDataDir 的目录探测：在 await 间隙登记新变更
    const realMkdir = fs.mkdir.bind(fs)
    let releaseMkdir = () => {}
    const gate = new Promise((resolve) => {
      releaseMkdir = resolve
    })
    let gated = false
    const mkdirSpy = vi
      .spyOn(fs, 'mkdir')
      .mockImplementation(async (p, opts) => {
        if (!gated && String(p).endsWith('.modelvault')) {
          gated = true
          await gate
        }
        return realMkdir(p, opts)
      })

    try {
      const save = saveStoreDeltaNow()
      await vi.waitFor(() => expect(gated).toBe(true))
      // await 间隙的并发变更：正常标记脏键并调度防抖
      setModelMeta(abs, { note: '间隙内的新变更' })
      releaseMkdir()
      await save

      // 未修复时空批次收尾会无条件清空 dirtyKeys，间隙内登记的键被抹掉、
      // 变更永不落盘；守卫后必须保留，由后续落盘轮次持久化
      expect(metaState.dirtyKeys.has(key)).toBe(true)
      await flushStoreSave()
      const disk = JSON.parse(await fs.readFile(storeFile(), 'utf-8'))
      expect(disk.models[key].note).toBe('间隙内的新变更')
    } finally {
      mkdirSpy.mockRestore()
    }
  })
})

describe('reloadCurrentRootData（备份恢复到当前根后的内存重载，B1）', () => {
  /** 直接整文件替换磁盘 store.json（备份恢复目录交换的等价形态） */
  async function replaceStoreOnDisk(models) {
    await fs.mkdir(path.join(root, '.modelvault'), { recursive: true })
    await fs.writeFile(
      path.join(root, '.modelvault', 'store.json'),
      JSON.stringify({ version: 1, models }),
    )
  }

  it('重载后内存反映磁盘上的替换内容，而非恢复前的旧内存', async () => {
    const abs = await touchModel('old.safetensors')
    setModelMeta(abs, { note: '恢复前的旧数据' })
    await replaceStoreOnDisk({ 'restored.safetensors': { note: '恢复数据' } })

    await reloadCurrentRootData()

    // 旧内存条目被磁盘上的替换内容取代：没有它，下一次 setModelMeta →
    // saveStoreNow 会用旧内存原子覆盖刚恢复的文件（恢复被静默回滚）
    expect(getModelMeta(abs)).toBeNull()
    expect(getModelMeta(path.join(root, 'restored.safetensors'))?.note).toBe(
      '恢复数据',
    )
  })

  it('重载丢弃的在途防抖定时器不再落盘：磁盘保持恢复内容', async () => {
    const abs = await touchModel('pending.safetensors')
    setModelMeta(abs, { note: '先落盘一版' })
    await saveStoreNow()
    await replaceStoreOnDisk({ 'restored.safetensors': { note: '恢复数据' } })
    // 恢复完成瞬间的在途防抖（恢复前用户刚做的修改）：必须被重载丢弃
    setModelMeta(abs, { note: '恢复前的最后修改' })

    vi.useFakeTimers()
    try {
      await reloadCurrentRootData()
      // 越过防抖延迟：被丢弃的定时器不得把旧内存覆盖到恢复内容上
      await vi.advanceTimersByTimeAsync(700)
    } finally {
      vi.useRealTimers()
    }
    const text = await fs.readFile(
      path.join(root, '.modelvault', 'store.json'),
      'utf-8',
    )
    const disk = JSON.parse(text)
    expect(disk.models['restored.safetensors']?.note).toBe('恢复数据')
    expect(
      disk.models[path.relative(root, abs).split(path.sep).join('/')],
    ).toBeUndefined()
  })

  it('等待在途原子写结束后再读取磁盘，避免重载与 rename 交错（B-02）', async () => {
    const abs = await touchModel('inflight.safetensors')
    setModelMeta(abs, { alias: '在途写入' })

    const realRename = fs.rename.bind(fs)
    let releaseRename = () => {}
    const gate = new Promise((resolve) => {
      releaseRename = resolve
    })
    let gated = false
    vi.spyOn(fs, 'rename').mockImplementation(async (src, dst) => {
      if (!gated && src.includes('store.json')) {
        gated = true
        await gate
      }
      return realRename(src, dst)
    })

    try {
      const write = saveStoreNow() // 卡在 rename，构造在途写入
      await vi.waitFor(() => expect(gated).toBe(true))

      let reloaded = false
      const reload = reloadCurrentRootData().then(() => {
        reloaded = true
      })
      await new Promise((resolve) => setTimeout(resolve, 20))
      // 在途写入未结束：重载必须等待，不能先读到旧文件
      expect(reloaded).toBe(false)

      releaseRename()
      await Promise.all([write, reload])
      expect(getModelMeta(abs)?.alias).toBe('在途写入')
    } finally {
      vi.restoreAllMocks()
    }
  })

  it('重载窗口内的并发元数据写入不丢失：重载完成后重放进新数据（#73）', async () => {
    const abs = await touchModel('concurrent.safetensors')
    await replaceStoreOnDisk({ 'concurrent.safetensors': { note: '恢复数据' } })

    const realReadFile = fs.readFile.bind(fs)
    let releaseRead = () => {}
    const gate = new Promise((resolve) => {
      releaseRead = resolve
    })
    let gated = false
    vi.spyOn(fs, 'readFile').mockImplementation(async (p, opts) => {
      if (!gated && String(p).includes('store.json')) {
        gated = true
        await gate
      }
      return realReadFile(p, opts)
    })

    try {
      const reload = reloadCurrentRootData()
      // 屏障在 loadData 的 readFile 期间仍未释放：此刻的 IPC 并发写入
      // （维护锁已在恢复返回时释放）不得调度落盘，也不得随整体替换丢失
      await vi.waitFor(() => expect(gated).toBe(true))
      const saved = setModelMeta(abs, { note: '重载窗口内的并发修改' })
      expect(saved?.note).toBe('重载窗口内的并发修改')
      expect(metaState.saveSuppressedRoot).toBe(root)

      releaseRead()
      await reload
      // 重放：窗口内的并发写入补进重载后的新数据，屏障已解除
      expect(getModelMeta(abs)?.note).toBe('重载窗口内的并发修改')
      expect(metaState.saveSuppressedRoot).toBe('')

      // 重载完成瞬间磁盘仍保持恢复内容（窗口内未调度任何落盘）
      const storePath = path.join(root, '.modelvault', 'store.json')
      const before = JSON.parse(await realReadFile(storePath, 'utf-8'))
      expect(before.models['concurrent.safetensors']?.note).toBe('恢复数据')

      // 重放的写入经落盘链持久化
      await flushStoreSave()
      const disk = JSON.parse(await realReadFile(storePath, 'utf-8'))
      expect(disk.models['concurrent.safetensors']?.note).toBe(
        '重载窗口内的并发修改',
      )
    } finally {
      vi.restoreAllMocks()
    }
  })
})

describe('恢复屏障窗口 beginRootReloadWindow/endRootReloadWindow（#152）', () => {
  /** 另建一个临时根目录（切库目标） */
  async function makeOtherRoot() {
    const other = await fs.mkdtemp(
      path.join(os.tmpdir(), 'modelvault-otherroot-'),
    )
    roots.push(other)
    return other
  }

  // 屏障是跨用例的全局状态：任何用例遗留开启窗口都会吞掉后续用例的落盘
  afterEach(() => {
    endRootReloadWindow()
  })

  it('begin 建立屏障：防抖被丢弃、写入登记；end 解除并重放 + 调度落盘', async () => {
    const abs = await touchModel('barrier.safetensors')
    const storeFile = path.join(root, '.modelvault', 'store.json')
    await saveStoreNow() // 先落一版快照，窗口期内磁盘必须保持不变

    expect(beginRootReloadWindow(root)).toBe(true)
    expect(metaState.saveSuppressedRoot).toBe(root)

    setModelMeta(abs, { alias: '窗口内的修改' })
    // 屏障内防抖被丢弃（不排队）：无挂起定时器，磁盘保持恢复前内容
    expect(metaState.saveTimer).toBeNull()
    expect(JSON.parse(await fs.readFile(storeFile, 'utf-8')).models).toEqual({})

    // 屏障内直接 end（未重载，等价恢复失败后的兜底解除）：登记重放进
    // 当前内存并调度一次落盘——修改不因屏障而丢失
    expect(endRootReloadWindow()).toBe(true)
    expect(metaState.saveSuppressedRoot).toBe('')
    expect(getModelMeta(abs)?.alias).toBe('窗口内的修改')
    expect(metaState.saveTimer).not.toBeNull()
    await flushStoreSave()
    const disk = JSON.parse(await fs.readFile(storeFile, 'utf-8'))
    expect(disk.models['barrier.safetensors'].alias).toBe('窗口内的修改')
  })

  it('begin/end 幂等：重复 begin 保留既有登记，重复 end 为空操作', async () => {
    const abs = await touchModel('idempotent.safetensors')
    expect(beginRootReloadWindow(root)).toBe(true)
    setModelMeta(abs, { alias: '首次登记' })
    // 已开启时再次 begin：不重置登记（restoreLibraryLocked 与
    // reloadCurrentRootData 嵌套复用同一窗口）
    expect(beginRootReloadWindow(root)).toBe(true)
    setModelMeta(abs, { alias: '二次登记' })

    expect(endRootReloadWindow()).toBe(true)
    expect(getModelMeta(abs)?.alias).toBe('二次登记')
    // 未开启时再次 end：幂等空操作（善后链 finally 与重载 finally 重复解除）
    expect(endRootReloadWindow()).toBe(false)
  })

  it('屏障按根作用域：切到其他根后新根保存照常调度落盘', async () => {
    const abs = await touchModel('scoped-a.safetensors')
    const other = await makeOtherRoot()
    const otherStoreFile = path.join(other, '.modelvault', 'store.json')
    expect(beginRootReloadWindow(root)).toBe(true)

    // 屏障内旧根写入被抑制（不调度防抖）
    setModelMeta(abs, { alias: '被抑制的旧根写入' })
    expect(metaState.saveTimer).toBeNull()

    // 窗口中途切库（switchDataRoot 的 flush 在屏障内为空操作）
    await switchDataRoot(other)
    expect(getCurrentRoot()).toBe(other)

    // 新根写入不受屏障影响：正常调度并落盘
    const otherAbs = path.join(other, 'scoped-b.safetensors')
    await fs.mkdir(path.dirname(otherAbs), { recursive: true })
    await fs.writeFile(otherAbs, 'x')
    setModelMeta(otherAbs, { alias: '新根照常写入' })
    expect(metaState.saveTimer).not.toBeNull()
    await flushStoreSave()
    expect(
      JSON.parse(await fs.readFile(otherStoreFile, 'utf-8')).models[
        'scoped-b.safetensors'
      ].alias,
    ).toBe('新根照常写入')
  })

  it('窗口中途切库：跨根登记在重放时被丢弃，不污染新根数据', async () => {
    const abs = await touchModel('cross-a.safetensors')
    const other = await makeOtherRoot()
    const otherStoreFile = path.join(other, '.modelvault', 'store.json')
    expect(beginRootReloadWindow(root)).toBe(true)
    setModelMeta(abs, { alias: '旧根的窗口写入' })

    // 裸切根 + 重载（等价恢复窗口中途用户切库）：内存替换为新根数据
    setDataRoot(other)
    await loadData()

    // end 时登记携带的旧根与新根不符：条目被丢弃，无重放则不调度落盘
    expect(endRootReloadWindow()).toBe(true)
    expect(metaState.saveSuppressedRoot).toBe('')
    expect(getModelMeta(abs)).toBeNull()
    expect(metaState.saveTimer).toBeNull()
    await expect(fs.access(otherStoreFile)).rejects.toThrow()
  })

  it('外部已开启窗口内 reloadCurrentRootData：登记保留、重放恰一次', async () => {
    const abs = await touchModel('nested.safetensors')
    // 直接整文件替换磁盘 store.json（恢复目录交换的等价形态）
    await fs.mkdir(path.join(root, '.modelvault'), { recursive: true })
    await fs.writeFile(
      path.join(root, '.modelvault', 'store.json'),
      JSON.stringify({
        version: 1,
        models: { 'restored.safetensors': { note: '恢复数据' } },
      }),
    )

    expect(beginRootReloadWindow(root)).toBe(true)
    // 屏障内的并发写入（等价善后链 awaitThumbDrain 期间的 IPC 标注）
    setModelMeta(abs, { alias: '窗口内并发修改' })

    await reloadCurrentRootData()

    // 嵌套 begin 未重置登记：窗口写入重放进重载后的数据，恢复内容并存
    expect(getModelMeta(abs)?.alias).toBe('窗口内并发修改')
    expect(getModelMeta(path.join(root, 'restored.safetensors'))?.note).toBe(
      '恢复数据',
    )
    expect(metaState.saveSuppressedRoot).toBe('')
    // 重载 finally 已解除屏障：再次 end 为幂等空操作
    expect(endRootReloadWindow()).toBe(false)
  })

  it('窗口内的删除不复活：重载后删除意图重放进新数据（#153）', async () => {
    const abs = await touchModel('del-resurrect.safetensors')
    const storeFile = path.join(root, '.modelvault', 'store.json')
    setModelMeta(abs, { note: '将被删除的条目' })
    await saveStoreNow() // 磁盘与内存一致（等价恢复副本仍含该条目）

    expect(beginRootReloadWindow(root)).toBe(true)
    // 窗口内的 IPC 删除（等价善后链期间用户删除模型）
    expect(removeModelMeta(abs)).toBe(true)
    expect(metaState.saveTimer).toBeNull() // 屏障丢弃防抖

    await reloadCurrentRootData()

    // loadData 从恢复副本读回条目，删除重放使其保持删除状态——
    // 未登记删除意图时它会原样复活并写回磁盘
    expect(getModelMeta(abs)).toBeNull()
    expect(metaState.saveSuppressedRoot).toBe('')
    await flushStoreSave()
    expect(JSON.parse(await fs.readFile(storeFile, 'utf8')).models).toEqual({})
  })

  it('屏障内删除经 end 解除时同样重放：当前内存条目保持删除（#153）', async () => {
    const abs = await touchModel('del-barrier.safetensors')
    const storeFile = path.join(root, '.modelvault', 'store.json')
    setModelMeta(abs, { note: '待删除' })
    await saveStoreNow()

    expect(beginRootReloadWindow(root)).toBe(true)
    expect(removeModelMeta(abs)).toBe(true)
    expect(endRootReloadWindow()).toBe(true)
    expect(getModelMeta(abs)).toBeNull()
    expect(metaState.saveTimer).not.toBeNull() // 重放调度落盘
    await flushStoreSave()
    expect(JSON.parse(await fs.readFile(storeFile, 'utf8')).models).toEqual({})
  })
})

describe('切换根目录与落盘链（A6）', () => {
  /** 另建一个临时根目录（切库目标） */
  async function makeOtherRoot() {
    const other = await fs.mkdtemp(
      path.join(os.tmpdir(), 'modelvault-otherroot-'),
    )
    roots.push(other)
    return other
  }

  it('switchDataRoot 先把旧根待落盘数据写入旧目录，再切换根目录', async () => {
    const abs = await touchModel('switch-a.safetensors')
    const other = await makeOtherRoot()
    setModelMeta(abs, { alias: '切库前抢救' }) // 防抖中（500ms 内不会自动落盘）

    await switchDataRoot(other)

    // 旧根数据已立即落盘（不必等防抖定时器）
    const text = await fs.readFile(
      path.join(root, '.modelvault', 'store.json'),
      'utf-8',
    )
    const key = path.relative(root, abs).split(path.sep).join('/')
    expect(JSON.parse(text).models[key].alias).toBe('切库前抢救')
    // 新根已生效且未发生写盘（无迟到定时器把旧数据写进新目录）
    expect(getCurrentRoot()).toBe(other)
    await expect(
      fs.access(path.join(other, '.modelvault', 'store.json')),
    ).rejects.toThrow()
  })

  it('切库后迟到的防抖保存被丢弃：不把旧根数据写进新根目录', async () => {
    const abs = await touchModel('stale-timer.safetensors')
    const other = await makeOtherRoot()
    const otherStoreFile = path.join(other, '.modelvault', 'store.json')
    vi.useFakeTimers()
    try {
      setModelMeta(abs, { alias: '旧根的修改' }) // 防抖调度于旧根
      // 绕过 switchDataRoot 直接裸切根（兜底场景）：此刻 data 仍是旧根数据
      setDataRoot(other)
      // 迟到定时器在 loadData 之前触发：旧实现会把旧根数据写进新根 store.json
      await vi.advanceTimersByTimeAsync(500)
    } finally {
      vi.useRealTimers()
    }
    // fake timers 不拦截真实 fs I/O：轮询等待在途写盘落定后再判定，
    // 未修复时新根 store.json 会被创建且含旧根数据（跨库污染）
    const deadline = Date.now() + 1000
    let polluted = false
    while (Date.now() < deadline && !polluted) {
      try {
        if ((await fs.readFile(otherStoreFile, 'utf-8')).includes('旧根的修改'))
          polluted = true
      } catch {
        await new Promise((resolve) => setTimeout(resolve, 25))
      }
    }
    expect(polluted).toBe(false)
  })

  it('根目录仅大小写不同时不误判跨根：迟到防抖照常落盘（P0-7）', async () => {
    const abs = await touchModel('case-variant.safetensors')
    // 构造同一目录的另一种大小写拼写（Windows 文件系统大小写不敏感，
    // 对话框与设置文件对同一根目录可能给出不同拼写）
    const letterIndex = [...root].findIndex((ch) => /[a-z]/.test(ch))
    const variant =
      root.slice(0, letterIndex) +
      root[letterIndex].toUpperCase() +
      root.slice(letterIndex + 1)
    expect(variant).not.toBe(root)
    expect(variant.toLowerCase()).toBe(root.toLowerCase())

    // 全新根无快照，首个防抖保存走 writeSnapshot 落 store.json（与上一用例
    // 的污染判定目标同一路径）
    const storeFile = path.join(root, '.modelvault', 'store.json')
    vi.useFakeTimers()
    try {
      setModelMeta(abs, { alias: '大小写变体根的修改' }) // 防抖调度于原拼写根
      // 裸切根到大小写变体：守卫不应视为跨根丢弃（对照上一用例的真跨根）
      setDataRoot(variant)
      await vi.advanceTimersByTimeAsync(500)
    } finally {
      vi.useRealTimers()
    }
    // fake timers 不拦截真实 fs I/O：轮询等待在途写盘落定后再判定
    const deadline = Date.now() + 1000
    let saved = false
    while (Date.now() < deadline && !saved) {
      try {
        if (
          (await fs.readFile(storeFile, 'utf-8')).includes('大小写变体根的修改')
        )
          saved = true
      } catch {
        await new Promise((resolve) => setTimeout(resolve, 25))
      }
    }
    expect(saved).toBe(true)
  })
})

describe('应用设置规范化', () => {
  // OPT-4：updateSettings 落盘经防抖合并——磁盘往返断言前先冲刷待写快照，
  // 使 loadSettings 能读到刚写入的值（冲刷无待写时为零开销空操作）
  const loadSettingsFlushed = async () => {
    await flushSettingsSave()
    return loadSettings()
  }
  it('库设置规范化输出与共享字段清单一致（新增设置项不漏注册）', () => {
    expect(Object.keys(normalizeLibrarySettings({})).sort()).toEqual(
      [...LIBRARY_SETTING_KEYS].sort(),
    )
  })

  it('autoBackup 默认开启，显式关闭保留，非法值回退开启（OPT-07）', async () => {
    let s = await loadSettingsFlushed()
    expect(s.autoBackup).toBe(true)
    await updateSettings({ autoBackup: false })
    s = await loadSettingsFlushed()
    expect(s.autoBackup).toBe(false)
    await updateSettings({ autoBackup: 'no' })
    s = await loadSettingsFlushed()
    expect(s.autoBackup).toBe(true)
    // 恢复默认，避免影响后续用例
    await updateSettings({ autoBackup: true })
  })

  it('excludeDirs 统一小写并大小写不敏感去重（与 scanner 匹配约定一致）', async () => {
    await updateSettings({
      excludeDirs: ['Loras', '  LORAS ', 'Embeds', '', '.modelvault'],
    })
    const { excludeDirs } = await loadSettingsFlushed()
    expect(excludeDirs).toEqual(['loras', 'embeds', '.modelvault'])
  })

  it('收藏/评分排序合法（U2 白名单扩展），未知排序回退 name，sortAsc 仅接受布尔', async () => {
    await updateSettings({ sortBy: 'favorite', sortAsc: false })
    let s = await loadSettingsFlushed()
    expect(s.sortBy).toBe('favorite')
    expect(s.sortAsc).toBe(false)
    // sortAsc 非布尔回退默认 true
    await updateSettings({ sortAsc: 'yes' })
    s = await loadSettingsFlushed()
    expect(s.sortAsc).toBe(true)
  })

  it('theme 接受 dark/light/system，未知值回退默认 system', async () => {
    await updateSettings({ theme: 'light' })
    let s = await loadSettingsFlushed()
    expect(s.theme).toBe('light')
    await updateSettings({ theme: 'neon' })
    s = await loadSettingsFlushed()
    expect(s.theme).toBe('system')
  })

  it('hashWarmup 接受 candidates/full/off，未知值回退 candidates', async () => {
    for (const mode of ['full', 'off', 'candidates']) {
      await updateSettings({ hashWarmup: mode })
      const s = await loadSettingsFlushed()
      expect(s.hashWarmup).toBe(mode)
    }
    await updateSettings({ hashWarmup: 'turbo' })
    const s = await loadSettingsFlushed()
    expect(s.hashWarmup).toBe('candidates')
  })

  it('autoCheckUpdate 缺省视为开启，显式关闭后持久生效（O-3）', async () => {
    let s = await loadSettingsFlushed()
    expect(s.autoCheckUpdate).toBe(true)
    await updateSettings({ autoCheckUpdate: false })
    s = await loadSettingsFlushed()
    expect(s.autoCheckUpdate).toBe(false)
    // 与 civitaiEnabled 同款宽松语义：仅显式 false 关闭，缺省/其余值回退开启
    await updateSettings({ autoCheckUpdate: undefined })
    s = await loadSettingsFlushed()
    expect(s.autoCheckUpdate).toBe(true)
  })

  it('viewMode 接受 grid/list，未知值回退 grid', async () => {
    await updateSettings({ viewMode: 'list' })
    let s = await loadSettingsFlushed()
    expect(s.viewMode).toBe('list')
    await updateSettings({ viewMode: 'kanban' })
    s = await loadSettingsFlushed()
    expect(s.viewMode).toBe('grid')
  })

  it('accentColor 规范化：预设 key 与 #rrggbb 自定义色合法，非法回退默认', async () => {
    await updateSettings({ accentColor: 'violet' })
    let s = await loadSettingsFlushed()
    expect(s.accentColor).toBe('violet')
    // 自定义 hex 统一小写
    await updateSettings({ accentColor: '#FF8800' })
    s = await loadSettingsFlushed()
    expect(s.accentColor).toBe('#ff8800')
    // 非法形态（含 # 但非 hex / 超长 / 非字符串）回退默认 blue
    for (const bad of ['#12345', '#1234567', 'x'.repeat(21), 42]) {
      await updateSettings({ accentColor: bad })
      s = await loadSettingsFlushed()
      expect(s.accentColor).toBe('blue')
    }
  })

  it('savedViews 规范化：非法条目剔除、id 去重、缺省字段与未知排序回退', async () => {
    await updateSettings({
      savedViews: [
        {
          id: 'v1',
          name: ' LoRA收藏 ',
          search: '动漫',
          typeFilter: 'lora',
          subFilter: 'role',
          tagFilters: ['角色', '风格', '角色'],
          showFavoritesOnly: true,
          showDuplicatesOnly: true,
          showSuspectOnly: true,
          sortBy: 'mtime',
          sortAsc: false,
        },
        { id: '', name: '无id' }, // 缺 id：剔除
        { id: 'v2', name: '  ' }, // 空白名称：剔除
        { id: 'v1', name: '重复id' }, // id 去重（首条保留）
        { id: 'v3', name: '缺省字段' }, // 其余字段回退默认
        {
          id: 'v4',
          name: '未知排序',
          tagFilter: '旧标签',
          sortBy: 'xxx',
          sortAsc: 'yes',
        },
        'not-an-object', // 非对象：剔除
      ],
    })
    const s = await loadSettingsFlushed()
    expect(s.savedViews).toHaveLength(3)
    expect(s.savedViews[0]).toEqual({
      id: 'v1',
      name: 'LoRA收藏',
      search: '动漫',
      typeFilter: 'lora',
      subFilter: 'role',
      baseFilter: '',
      tagFilters: ['角色', '风格'],
      showFavoritesOnly: true,
      showDuplicatesOnly: true,
      showSuspectOnly: true,
      sortBy: 'mtime',
      sortAsc: false,
    })
    expect(s.savedViews[1]).toEqual({
      id: 'v3',
      name: '缺省字段',
      search: '',
      typeFilter: 'all',
      subFilter: '',
      baseFilter: '',
      tagFilters: [],
      showFavoritesOnly: false,
      showDuplicatesOnly: false,
      showSuspectOnly: false,
      sortBy: 'name',
      sortAsc: true,
    })
    // 未知排序/非布尔方向回退默认
    expect(s.savedViews[2].sortBy).toBe('name')
    expect(s.savedViews[2].sortAsc).toBe(true)
    // 旧视图单标签字符串迁移为数组（FEAT-01）
    expect(s.savedViews[2].tagFilters).toEqual(['旧标签'])
  })

  it('hashWarmupConcurrency 规范化：0 自动档 + 1-4 手动档收口，非法值回退（OPT-3/OP-B）', async () => {
    await updateSettings({ hashWarmupConcurrency: 3 })
    let s = await loadSettingsFlushed()
    expect(s.hashWarmupConcurrency).toBe(3)
    // 越界钳制到上限；0（自动档哨兵）合法保留
    await updateSettings({ hashWarmupConcurrency: 9 })
    s = await loadSettingsFlushed()
    expect(s.hashWarmupConcurrency).toBe(4)
    await updateSettings({ hashWarmupConcurrency: 0 })
    s = await loadSettingsFlushed()
    expect(s.hashWarmupConcurrency).toBe(0)
    // 负数向下收口进自动档；非数值回退基准值（自动）；小数向下取整
    await updateSettings({ hashWarmupConcurrency: -3 })
    s = await loadSettingsFlushed()
    expect(s.hashWarmupConcurrency).toBe(0)
    await updateSettings({ hashWarmupConcurrency: 'oops' })
    s = await loadSettingsFlushed()
    expect(s.hashWarmupConcurrency).toBe(0)
    await updateSettings({ hashWarmupConcurrency: 2.9 })
    s = await loadSettingsFlushed()
    expect(s.hashWarmupConcurrency).toBe(2)
  })

  it('savedViews 缺失或非数组时回退空数组，上限 20 个', async () => {
    await updateSettings({ savedViews: 'oops' })
    let s = await loadSettingsFlushed()
    expect(s.savedViews).toEqual([])

    const many = Array.from({ length: 25 }, (_, i) => ({
      id: `v${i}`,
      name: `视图${i}`,
    }))
    await updateSettings({ savedViews: many })
    s = await loadSettingsFlushed()
    expect(s.savedViews).toHaveLength(20)
    expect(s.savedViews[19].id).toBe('v19')
  })
})

describe('应用设置文件损坏恢复（B2）', () => {
  const settingsFile = path.join(fakeUserData, 'settings.json')

  /** 列出损坏备份（settings.json.bak-<时间戳>，字典序即时间序） */
  async function listBaks() {
    try {
      return (await fs.readdir(fakeUserData))
        .filter((name) => name.startsWith('settings.json.bak-'))
        .sort()
    } catch {
      return []
    }
  }

  afterEach(async () => {
    await fs.rm(settingsFile, { force: true }).catch(() => {})
    for (const name of await listBaks()) {
      await fs
        .rm(path.join(fakeUserData, name), { force: true })
        .catch(() => {})
    }
  })

  it('settings.json 损坏时备份为带时间戳的 .bak 后重置，不直接覆盖原文件', async () => {
    await fs.mkdir(fakeUserData, { recursive: true })
    await fs.writeFile(settingsFile, '{corrupted!!')
    const s = await loadSettings()
    // 返回默认设置（modelsFolder 丢失但可手动从备份恢复）
    expect(s.modelsFolder).toBe('')
    // 原文件被备份，损坏内容原样保留，供用户手动抢救
    const baks = await listBaks()
    expect(baks.length).toBe(1)
    expect(await fs.readFile(path.join(fakeUserData, baks[0]), 'utf-8')).toBe(
      '{corrupted!!',
    )
    // settings.json 已被 rename 移走，待下次 updateSettings 重写新文件
    await expect(fs.access(settingsFile)).rejects.toThrow()
  })

  it('合法 JSON 但根节点非对象时同样备份重置', async () => {
    await fs.mkdir(fakeUserData, { recursive: true })
    await fs.writeFile(settingsFile, '123')
    const s = await loadSettings()
    expect(s.theme).toBe('system')
    const baks = await listBaks()
    expect(baks.length).toBe(1)
    expect(await fs.readFile(path.join(fakeUserData, baks[0]), 'utf-8')).toBe(
      '123',
    )
    await expect(fs.access(settingsFile)).rejects.toThrow()
  })

  it('连续损坏各留独立现场不被覆盖，滚动仅保留最近 3 份', async () => {
    await fs.mkdir(fakeUserData, { recursive: true })
    for (let i = 1; i <= 5; i++) {
      await fs.writeFile(settingsFile, `corrupt-${i}`)
      await loadSettings()
    }
    const baks = await listBaks()
    expect(baks.length).toBe(3)
    const contents = []
    for (const name of baks) {
      contents.push(await fs.readFile(path.join(fakeUserData, name), 'utf-8'))
    }
    // 最早的 corrupt-1/2 已被滚动清理；修复前单一 .bak 只剩最后一份现场
    expect(contents).toEqual(['corrupt-3', 'corrupt-4', 'corrupt-5'])
  })

  it('引导层设置落盘失败同样上报，且写盘链保持可等待（C7）', async () => {
    // 占位引导层设置文件为目录：原子写 rename 到目录必然失败
    await fs.mkdir(fakeUserData, { recursive: true })
    await fs.rm(settingsFile, { force: true })
    await fs.mkdir(settingsFile, { recursive: true })
    const errors = []
    setStoreSaveErrorListener((err) => errors.push(err))
    try {
      await updateSettings({ modelsFolder: root })
      // OPT-4：落盘经防抖合并，冲刷待写后失败才上报（通知随写盘任务挂接）
      await flushSettingsSave()
      expect(errors).toHaveLength(1)
      expect(errors[0].message).toContain('设置保存失败')
      // 失败的写盘已由链内 catch 消化：flush 不会 reject
      await expect(flushSettingsSave()).resolves.toBeUndefined()
    } finally {
      setStoreSaveErrorListener(null)
      await fs.rm(settingsFile, { recursive: true, force: true })
    }
  })

  it('设置落盘失败经监听器通知（C7），内存值运行时仍生效', async () => {
    // 占位库设置文件为目录：库层原子写 rename 到目录必然失败（设置随模型库走）
    const libSettingsFile = path.join(root, '.modelvault', 'settings.json')
    await fs.mkdir(libSettingsFile, { recursive: true })
    const errors = []
    setStoreSaveErrorListener((err) => errors.push(err))
    try {
      await updateSettings({ sortBy: 'mtime' })
      // OPT-4：落盘经防抖合并，冲刷待写后失败才上报
      await flushSettingsSave()
      // 失败已上报且信息可辨识
      expect(errors).toHaveLength(1)
      expect(errors[0].message).toContain('设置保存失败')
      // 内存 settings 已更新：本次运行内排序切换仍然生效（重启后才会丢失并经 Toast 提示）
      expect(getSettings().sortBy).toBe('mtime')
    } finally {
      setStoreSaveErrorListener(null)
    }
  })
})

describe('库设置并发落盘串行化（A1）', () => {
  it('窗口内多次 updateSettings 合并为一次库层落盘：最终文件为最新合并快照，且不产生失败上报（OPT-4）', async () => {
    // 库设置落盘到当前根目录的 .modelvault/settings.json（设置随模型库走）
    const libSettingsFile = path.join(root, '.modelvault', 'settings.json')
    const settingsRenames = []
    const realRename = fs.rename.bind(fs)
    vi.spyOn(fs, 'rename').mockImplementation(async (src, dst) => {
      if (String(dst).includes('settings.json')) settingsRenames.push(dst)
      return realRename(src, dst)
    })

    const errors = []
    setStoreSaveErrorListener((err) => errors.push(err))
    try {
      await updateSettings({ theme: 'light' })
      await updateSettings({ cardSize: 'large' })
      await flushSettingsSave()

      // 串行化后无任何写失败
      expect(errors).toEqual([])
      // 最终落盘包含两次更新的合并结果
      const onDisk = JSON.parse(await fs.readFile(libSettingsFile, 'utf-8'))
      expect(onDisk.theme).toBe('light')
      expect(onDisk.cardSize).toBe('large')
      // 防抖合并生效：两次补丁只产生一次库层落盘（旧实现逐次全量写盘）
      expect(settingsRenames).toHaveLength(1)
    } finally {
      setStoreSaveErrorListener(null)
      vi.restoreAllMocks()
    }
  })

  it('排队中的库设置写入使用调度时快照与根目录：切根后不会把新库补丁写进旧库（B-02）', async () => {
    const libA = path.join(root, '.modelvault', 'settings.json')
    const other = await fs.mkdtemp(
      path.join(os.tmpdir(), 'modelvault-snapshot-'),
    )
    roots.push(other)
    const libB = path.join(other, '.modelvault', 'settings.json')

    // 两次补丁之间切换根：各补丁的快照与 root 在调用同步段捕获（B-02），
    // 防抖冲刷后各写各的库——若实现回退为「执行时读取全局 library」，
    // 第二次补丁会随旧库写入一起落进 A（cardSize 变 large），本用例即失败
    await updateSettings({ theme: 'light', cardSize: 'normal' })
    setDataRoot(other)
    await updateSettings({ cardSize: 'large' })
    await flushSettingsSave()

    const onA = JSON.parse(await fs.readFile(libA, 'utf-8'))
    const onB = JSON.parse(await fs.readFile(libB, 'utf-8'))
    expect(onA.theme).toBe('light')
    expect(onA.cardSize).toBe('normal')
    expect(onB.cardSize).toBe('large')
  })

  it('恢复抑制窗口内丢弃目标根的库设置待写快照，解除后同链路恢复落盘（#47）', async () => {
    const libDir = path.join(root, '.modelvault')
    const libSettingsFile = path.join(libDir, 'settings.json')
    // 清出干净基线：抑制生效的判据是「不产生任何 mkdir/写盘」，
    // 目录被重建出只含 settings.json 的空壳正是 #47 的故障形态
    await fs.rm(libDir, { recursive: true, force: true })

    suppressLibrarySettingsSave(root)
    try {
      await updateSettings({ theme: 'dark' })
      await flushSettingsSave()

      // 抑制窗口内零落盘：待写快照在入队时被丢弃（修改仅保留在内存）
      await expect(fs.access(libSettingsFile)).rejects.toThrow()
      await expect(fs.access(libDir)).rejects.toThrow()
    } finally {
      suppressLibrarySettingsSave(null)
    }

    // 解除后同一写盘链正常落盘；快照为全量，窗口内驻留内存的 dark 一并写入
    // （取值须异于当前内存态——变更检测（OPT-4）下相同快照不入队）
    await updateSettings({ cardSize: 'compact' })
    await flushSettingsSave()
    const onDisk = JSON.parse(await fs.readFile(libSettingsFile, 'utf-8'))
    expect(onDisk.theme).toBe('dark')
    expect(onDisk.cardSize).toBe('compact')
  })

  it('抑制开启前已排队、冲刷时机落入抑制窗口的残留快照同样丢弃（#47）', async () => {
    const libSettingsFile = path.join(root, '.modelvault', 'settings.json')
    await fs.rm(path.join(root, '.modelvault'), {
      recursive: true,
      force: true,
    })

    // 待写先入队（模拟防抖窗口内的存量），随后恢复开启抑制、防抖到期冲刷
    await updateSettings({ theme: 'light' })
    suppressLibrarySettingsSave(root)
    try {
      await flushSettingsSave()
      await expect(fs.access(libSettingsFile)).rejects.toThrow()
    } finally {
      suppressLibrarySettingsSave(null)
    }
  })

  it('抑制按目标根判定：窗口内其他根的库设置照常落盘（#47）', async () => {
    const other = await fs.mkdtemp(path.join(os.tmpdir(), 'modelvault-supp-'))
    roots.push(other)
    suppressLibrarySettingsSave(other)
    try {
      // 当前根未被抑制：待写照常入队并落盘（取值须异于前序用例遗留的
      // 内存态——变更检测（OPT-4）下相同快照零落盘）
      await updateSettings({ theme: 'dark' })
      await flushSettingsSave()
      const onDisk = JSON.parse(
        await fs.readFile(
          path.join(root, '.modelvault', 'settings.json'),
          'utf-8',
        ),
      )
      expect(onDisk.theme).toBe('dark')
      // 被抑制的 other 根零写入（目录未重建）
      await expect(fs.access(path.join(other, '.modelvault'))).rejects.toThrow()
    } finally {
      suppressLibrarySettingsSave(null)
    }
  })

  it('flushSettingsSave 冲刷防抖待写并等待在途库设置写入完成后再返回（B-02）', async () => {
    // 先建立与目标值不同的内存态：变更检测（OPT-4）下仅真实变更才入队写盘，
    // 直接写 light 可能命中前序用例遗留的相同内存值而零落盘。
    // 预置冲刷必须在门桩安装前完成——否则 'dark' 写入触发门并在本用例内挂死
    await updateSettings({ theme: 'dark' })
    await flushSettingsSave()

    const realRename = fs.rename.bind(fs)
    let releaseRename = () => {}
    const gate = new Promise((resolve) => {
      releaseRename = resolve
    })
    let gated = false
    vi.spyOn(fs, 'rename').mockImplementation(async (src, dst) => {
      if (!gated && src.includes('settings.json')) {
        gated = true
        await gate
      }
      return realRename(src, dst)
    })

    try {
      const write = updateSettings({ theme: 'light' })
      let flushed = false
      // OPT-4：写盘经防抖——flush 先冲刷待写入队，rename 随即进入在途
      const flush = flushSettingsSave().then(() => {
        flushed = true
      })
      await vi.waitFor(() => expect(gated).toBe(true))

      await new Promise((resolve) => setTimeout(resolve, 20))
      expect(flushed).toBe(false)

      releaseRename()
      await Promise.all([write, flush])
      expect(flushed).toBe(true)
    } finally {
      vi.restoreAllMocks()
    }
  })

  it('loadSettings 的写盘静止等待有上限：超时降级继续加载而非永久阻塞（#171）', async () => {
    // 无界 flushSettingsSave 的 for(;;) 引用比较收敛循环在写链持续在途时
    // 永不结束——loadSettings 是会话中期重入路径，改用有界变体后超时必须
    // 降级继续（B3 底线：绝不卡死加载链路）。首个 rename 自限 50ms：
    // 有界 flush（0ms 注入）必然先超时降级并告警，写链随后自愈（手动放行
    // 不可行——链上后续任务会排队等待首个任务，用例失败时将级联卡死）
    let gated = false
    const realRename = fs.rename.bind(fs)
    vi.spyOn(fs, 'rename').mockImplementation(async (src, dst) => {
      if (gated) return realRename(src, dst)
      gated = true
      await new Promise((r) => setTimeout(r, 50))
      return realRename(src, dst)
    })
    setSettingsFlushAwaitTimeoutForTests(0)
    const warnSpy = vi.spyOn(logger, 'warn')
    try {
      // 产生待写快照：loadSettings 内的有界 flush 冲刷入队后遭遇在途写盘，
      // 注入的 0ms 上限随即到期 → 降级继续加载并告警
      await updateSettings({ theme: 'dark' })
      const res = await loadSettings()
      expect(res).toBeTruthy()
      expect(
        warnSpy.mock.calls.some((c) =>
          String(c[0]).includes('按未静止继续加载'),
        ),
      ).toBe(true)
      expect(gated).toBe(true)
      await flushSettingsSave()
    } finally {
      vi.restoreAllMocks()
      warnSpy.mockRestore()
      setSettingsFlushAwaitTimeoutForTests()
    }
  })

  it('reloadLibrarySettings 等待旧库在途写入结束后再切换内存视图（B-02）', async () => {
    const other = await fs.mkdtemp(path.join(os.tmpdir(), 'modelvault-reload-'))
    roots.push(other)

    const realRename = fs.rename.bind(fs)
    let releaseRename = () => {}
    const gate = new Promise((resolve) => {
      releaseRename = resolve
    })
    let gated = false
    vi.spyOn(fs, 'rename').mockImplementation(async (src, dst) => {
      if (!gated && src.includes('settings.json')) {
        gated = true
        await gate
      }
      return realRename(src, dst)
    })

    try {
      const pendingWrite = updateSettings({ theme: 'light' })
      // OPT-4：写盘经防抖——reload 内部的 flushSettingsSave 先冲刷待写入队
      let reloaded = false
      const reload = reloadLibrarySettings(other).then(() => {
        reloaded = true
      })
      await vi.waitFor(() => expect(gated).toBe(true))

      await new Promise((resolve) => setTimeout(resolve, 20))
      // 旧库写在途：重载必须等待，否则会先读到旧状态再被迟到写入影响
      expect(reloaded).toBe(false)

      releaseRename()
      await Promise.all([pendingWrite, reload])
      // 已切到 other：库设置为该库的默认值
      expect(getSettings().theme).toBe('system')
    } finally {
      vi.restoreAllMocks()
    }
  })

  describe('设置写盘防抖与变更检测（OPT-4）', () => {
    it('纯重复更新零落盘：不进入防抖队列、不产生任何写入', async () => {
      await updateSettings({ theme: 'light' })
      await flushSettingsSave() // 首次变更落盘，建立磁盘基准
      const settingsRenames = []
      const realRename = fs.rename.bind(fs)
      vi.spyOn(fs, 'rename').mockImplementation(async (src, dst) => {
        if (String(dst).includes('settings.json')) settingsRenames.push(dst)
        return realRename(src, dst)
      })

      try {
        // 与内存值相同的重复提交（UI 重复点击/状态回写）与空补丁
        await updateSettings({ theme: 'light' })
        await updateSettings({ viewMode: getSettings().viewMode })
        await updateSettings({})
        await flushSettingsSave()

        expect(settingsRenames).toHaveLength(0)
        expect(getSettings().theme).toBe('light')
      } finally {
        vi.restoreAllMocks()
      }
    })

    it('防抖窗口到期自动落盘（无需显式 flush），连续切换合并为一次写', async () => {
      setSettingsSaveDelayForTests(10)
      const libSettingsFile = path.join(root, '.modelvault', 'settings.json')
      const settingsRenames = []
      const realRename = fs.rename.bind(fs)
      vi.spyOn(fs, 'rename').mockImplementation(async (src, dst) => {
        if (String(dst).includes('settings.json')) settingsRenames.push(dst)
        return realRename(src, dst)
      })

      try {
        // 模拟滑块/连续切换：短窗口内多次变更（取值均为合法枚举）
        await updateSettings({ cardSize: 'large' })
        await updateSettings({ viewMode: 'list' })
        await updateSettings({ cardSize: 'compact' })
        // 不调用 flush：防抖到期自行冲刷
        await new Promise((resolve) => setTimeout(resolve, 60))

        expect(settingsRenames).toHaveLength(1)
        const onDisk = JSON.parse(await fs.readFile(libSettingsFile, 'utf-8'))
        // 合并结果为最后一次全量快照
        expect(onDisk.cardSize).toBe('compact')
        expect(onDisk.viewMode).toBe('list')
        // 内存即时生效（写盘延后不改变运行时可见性）
        expect(getSettings().cardSize).toBe('compact')
      } finally {
        vi.restoreAllMocks()
      }
    })
  })
})

describe('库设置随模型库存储（双层设置）', () => {
  const settingsFile = path.join(fakeUserData, 'settings.json')

  afterEach(async () => {
    // OPT-4：先冲刷防抖待写再清理，防迟到落盘在删除后重建文件污染下个用例
    await flushSettingsSave()
    await fs.rm(settingsFile, { force: true }).catch(() => {})
    await fs.rm(`${settingsFile}.bak`, { force: true }).catch(() => {})
  })

  it('旧版全局设置一次性迁移：激活库生成库设置文件，全局文件精简为引导字段', async () => {
    await fs.mkdir(fakeUserData, { recursive: true })
    // 旧版布局：全局 settings.json 承载全部字段
    await fs.writeFile(
      settingsFile,
      JSON.stringify({
        modelsFolder: root,
        modelsFolders: [root],
        theme: 'light',
        cardSize: 'large',
      }),
    )
    const s = await loadSettings()
    expect(s.theme).toBe('light')
    expect(s.modelsFolder).toBe(root)
    // 库设置文件已生成并携带迁移的库字段（引导字段不入库文件）
    const libOnDisk = JSON.parse(
      await fs.readFile(
        path.join(root, '.modelvault', 'settings.json'),
        'utf-8',
      ),
    )
    expect(libOnDisk.theme).toBe('light')
    expect(libOnDisk.cardSize).toBe('large')
    expect(libOnDisk.modelsFolder).toBeUndefined()
    expect(libOnDisk.modelsFolders).toBeUndefined()
    // 全局文件已精简为仅引导字段
    const globalOnDisk = JSON.parse(await fs.readFile(settingsFile, 'utf-8'))
    expect(globalOnDisk.modelsFolder).toBe(root)
    expect(globalOnDisk.theme).toBeUndefined()
  })

  it('切库后库设置随目标库切换（reloadLibrarySettings）', async () => {
    const libFile = path.join(root, '.modelvault', 'settings.json')
    await fs.mkdir(path.dirname(libFile), { recursive: true })
    await fs.writeFile(
      libFile,
      JSON.stringify({ theme: 'light', viewMode: 'list' }),
    )

    await reloadLibrarySettings(root)
    expect(getSettings().theme).toBe('light')
    expect(getSettings().viewMode).toBe('list')

    // 切到无库设置文件的另一个库：以默认值初始化并落盘
    const other = await fs.mkdtemp(
      path.join(os.tmpdir(), 'modelvault-libswitch-'),
    )
    roots.push(other)
    await reloadLibrarySettings(other)
    expect(getSettings().theme).toBe('system')
    const otherOnDisk = JSON.parse(
      await fs.readFile(
        path.join(other, '.modelvault', 'settings.json'),
        'utf-8',
      ),
    )
    expect(otherOnDisk.theme).toBe('system')
  })

  it('库设置文件损坏时备份为带时间戳的 .bak 后以默认值重置', async () => {
    const libFile = path.join(root, '.modelvault', 'settings.json')
    await fs.mkdir(path.dirname(libFile), { recursive: true })
    await fs.writeFile(libFile, '{broken!!')
    await reloadLibrarySettings(root)
    expect(getSettings().theme).toBe('system')
    const dir = path.dirname(libFile)
    const baks = (await fs.readdir(dir))
      .filter((n) => n.startsWith('settings.json.bak-'))
      .sort()
    expect(baks.length).toBe(1)
    expect(await fs.readFile(path.join(dir, baks[0]), 'utf-8')).toBe(
      '{broken!!',
    )
    await expect(fs.access(libFile)).rejects.toThrow()
  })

  it('无激活库时库字段仅内存生效，引导字段仍正常落盘', async () => {
    setDataRoot(null)
    try {
      await updateSettings({ theme: 'light' })
      expect(getSettings().theme).toBe('light')
      // 引导字段不受影响，照常写入全局文件
      await updateSettings({ modelsFolder: root })
      // OPT-4：落盘经防抖——冲刷待写后再断言磁盘
      await flushSettingsSave()
      const onDisk = JSON.parse(await fs.readFile(settingsFile, 'utf-8'))
      expect(onDisk.modelsFolder).toBe(root)
    } finally {
      setDataRoot(root)
    }
  })
})

describe('旧版存储迁移', () => {
  it('不同模型的同名封面迁移互不覆盖（B6）', async () => {
    const legacyFile = path.join(fakeUserData, 'store.json')
    try {
      // 伪造两个同名但内容不同的旧版封面（分属不同目录）
      const oldDir = await fs.mkdtemp(
        path.join(os.tmpdir(), 'modelvault-oldcovers-'),
      )
      const coverA = path.join(oldDir, 'a', 'preview.png')
      const coverB = path.join(oldDir, 'b', 'preview.png')
      await fs.mkdir(path.dirname(coverA), { recursive: true })
      await fs.mkdir(path.dirname(coverB), { recursive: true })
      await fs.writeFile(coverA, 'CONTENT-A')
      await fs.writeFile(coverB, 'CONTENT-B')

      // 模型文件占位 + 旧版全局存储（绝对路径键 + 绝对路径封面）
      const m1 = await touchModel('m1.safetensors')
      const m2 = await touchModel('m2.safetensors')
      await fs.mkdir(fakeUserData, { recursive: true })
      await fs.writeFile(
        legacyFile,
        JSON.stringify({
          models: {
            [m1]: { cover: coverA, alias: 'A' },
            [m2]: { cover: coverB, alias: 'B' },
          },
        }),
      )

      // 重新加载：新 store.json 不存在时触发旧版迁移
      await loadData()

      const metaA = getModelMeta(m1)
      const metaB = getModelMeta(m2)
      expect(metaA.cover).toBeTruthy()
      expect(metaB.cover).toBeTruthy()
      // 同名源文件必须迁移为不同目标名
      expect(metaA.cover).not.toBe(metaB.cover)
      // 内容未互换
      expect(await fs.readFile(resolveCover(metaA.cover), 'utf-8')).toBe(
        'CONTENT-A',
      )
      expect(await fs.readFile(resolveCover(metaB.cover), 'utf-8')).toBe(
        'CONTENT-B',
      )
    } finally {
      // 清理 legacy 文件，避免污染其他用例的 loadData
      await fs.rm(legacyFile, { force: true })
    }
  })
})

describe('库离线写入防护（O5）', () => {
  it('根目录离线时跳过元数据落盘且不重建目录，恢复后补写内存修改', async () => {
    const abs = path.join(root, 'offline.safetensors')
    setModelMeta(abs, { note: '离线修改' })
    // 模拟库被移动/盘符卸载：整个根目录消失
    await fs.rm(root, { recursive: true, force: true })

    await saveStoreNow()
    // 已安排重试时再次保存直接复用定时器（不重复调度）
    await saveStoreNow()
    // 关键：写链不得通过 mkdir 把根目录/.modelvault 重新建出来
    await expect(fs.access(root)).rejects.toThrow()

    // 库恢复可用：内存中的修改在下一次保存时补写
    await fs.mkdir(root)
    await saveStoreNow()
    const parsed = JSON.parse(
      await fs.readFile(path.join(root, '.modelvault', 'store.json'), 'utf-8'),
    )
    expect(parsed.models['offline.safetensors'].note).toBe('离线修改')
  })

  it('库根路径变成普通文件时同样跳过落盘（目录判定）', async () => {
    await fs.rm(root, { recursive: true, force: true })
    await fs.writeFile(root, 'not-a-directory')

    await saveStoreNow()

    // 路径仍是文件，未被写链替换为目录树
    expect((await fs.stat(root)).isFile()).toBe(true)
  })

  it('根目录可用时连续保存复用探测缓存', async () => {
    const abs = path.join(root, 'cached.safetensors')
    setModelMeta(abs, { note: 'v1' })
    await saveStoreNow()

    setModelMeta(abs, { note: 'v2' })
    await saveStoreNow()

    const parsed = JSON.parse(
      await fs.readFile(path.join(root, '.modelvault', 'store.json'), 'utf-8'),
    )
    expect(parsed.models['cached.safetensors'].note).toBe('v2')
  })

  it('atomicWriteFile createDirs:false 不创建缺失目录', async () => {
    const target = path.join(root, 'missing', 'x.json')
    await expect(
      atomicWriteFile(target, 'x', { createDirs: false }),
    ).rejects.toThrow()
    await expect(fs.access(path.join(root, 'missing'))).rejects.toThrow()
  })

  it('库目录离线时设置更新不重建目录（内存仍生效）', async () => {
    await fs.rm(root, { recursive: true, force: true })

    await updateSettings({ theme: 'light' })

    expect(getSettings().theme).toBe('light')
    await expect(fs.access(root)).rejects.toThrow()
  })
})

describe('OPT-03 元数据快照序列化降载', () => {
  it('强制 worker 快照路径仍写出完整且可解析的 store.json', async () => {
    const abs = await touchModel('worker-snapshot.safetensors')
    setModelMeta(abs, { alias: '线程序列化', tags: ['a', 'b'] })
    setSnapshotWorkerThresholdForTests(0)
    try {
      await saveStoreNow()
    } finally {
      setSnapshotWorkerThresholdForTests(2000)
    }
    const text = await fs.readFile(
      path.join(root, '.modelvault', 'store.json'),
      'utf-8',
    )
    expect(text).toContain('线程序列化')
    const parsed = JSON.parse(text)
    expect(parsed.version).toBe(1)
    expect(parsed.models['worker-snapshot.safetensors'].tags).toEqual([
      'a',
      'b',
    ])
  })
})

describe('isRegisteredLibrary（B1 库白名单单一来源）', () => {
  it('已登记库大小写不敏感命中；未登记路径不命中', async () => {
    await updateSettings({ modelsFolder: root, modelsFolders: [root] })
    expect(isRegisteredLibrary(root)).toBe(true)
    expect(isRegisteredLibrary(root.toUpperCase())).toBe(true)
    expect(isRegisteredLibrary(path.join(root, 'sub'))).toBe(false)
    expect(isRegisteredLibrary(undefined)).toBe(false)
  })
})

describe('引导设置路径规范化口径（#165，与 schema 同源）', () => {
  it('modelsFolder trim：尾随空白不进入持久化值（避免激活库被白名单比对排除）', () => {
    const res = normalizeBootstrapSettings({ modelsFolder: 'D:\\models ' })
    expect(res.modelsFolder).toBe('D:\\models')
  })

  it('库列表长度上限与 schema 同源：1000 字符内保留，超限丢弃', () => {
    // 'D:\' 为 3 字符：997 个 x 凑满 1000（schema 上限内，旧 500 过滤会误删）
    const atLimit = `D:\\${'x'.repeat(997)}`
    const overLimit = `D:\\${'x'.repeat(998)}`
    const res = normalizeBootstrapSettings({
      modelsFolder: '',
      modelsFolders: [atLimit, overLimit, '  ', 42],
    })
    expect(res.modelsFolders).toEqual([atLimit])
  })

  it('超长 modelsFolder 与列表过滤同口径丢弃（untrusted 直改磁盘输入）', () => {
    const overLimit = `D:\\${'x'.repeat(1000)}`
    const res = normalizeBootstrapSettings({ modelsFolder: overLimit })
    expect(res.modelsFolder).toBe('')
  })

  // O6 网络代理（机器级，引导层）：模式枚举收口 + 地址协议白名单
  it('代理模式非法回退跟随系统，地址仅接受带协议绝对地址', () => {
    expect(normalizeBootstrapSettings({ proxyMode: 'hack' }).proxyMode).toBe(
      'system',
    )
    expect(normalizeBootstrapSettings({ proxyMode: 'manual' }).proxyMode).toBe(
      'manual',
    )
    const ok = normalizeBootstrapSettings({
      proxyMode: 'manual',
      proxyUrl: '  http://127.0.0.1:7890  ',
    })
    expect(ok.proxyUrl).toBe('http://127.0.0.1:7890')
    expect(
      normalizeBootstrapSettings({ proxyUrl: 'socks5://127.0.0.1:1080' })
        .proxyUrl,
    ).toBe('socks5://127.0.0.1:1080')
    // 无协议 / 非白名单协议 / 超长：一律回退空串（不把非法规则交给 setProxy）
    for (const bad of [
      '127.0.0.1:7890',
      'ftp://127.0.0.1:21',
      'http://',
      `http://${'x'.repeat(200)}`,
    ]) {
      expect(normalizeBootstrapSettings({ proxyUrl: bad }).proxyUrl).toBe('')
    }
  })

  it('仅提交代理字段的补丁也写入引导层（分层判定按键归属）', async () => {
    await loadSettings()
    try {
      await updateSettings({
        proxyMode: 'manual',
        proxyUrl: 'http://10.0.0.1:8080',
      })
      const settings = getSettings()
      expect(settings.proxyMode).toBe('manual')
      expect(settings.proxyUrl).toBe('http://10.0.0.1:8080')
    } finally {
      // 复位全局设置，避免机器级代理影响后续用例
      await updateSettings({ proxyMode: 'system', proxyUrl: '' })
    }
  })
})

describe('存储加载错误分级（O1 fail-closed）', () => {
  it('store.json I/O 暂不可读：不重置不备份、保留增量日志，写入被暂停', async () => {
    const mvDir = path.join(root, '.modelvault')
    const storeFile = path.join(mvDir, 'store.json')
    const journalDir = path.join(mvDir, 'journal')
    await fs.mkdir(journalDir, { recursive: true })
    await fs.writeFile(
      storeFile,
      JSON.stringify({
        version: 1,
        models: { 'keep.safetensors': { note: '真数据' } },
      }),
    )
    await fs.writeFile(
      path.join(journalDir, 'delta-000000000001.json'),
      JSON.stringify({
        seq: 1,
        entries: [
          { op: 'set', key: 'keep.safetensors', meta: { note: '真数据' } },
        ],
      }),
    )
    // 模拟杀软/索引器占用：readFile 以文件级错误失败（非损坏口径）
    const eaccs = new Error('EACCES: permission denied')
    eaccs.code = 'EACCES'
    const spy = vi.spyOn(fs, 'readFile').mockRejectedValue(eaccs)
    const errors = []
    setStoreSaveErrorListener((err) => errors.push(err))
    try {
      await loadData()
      spy.mockRestore()
      expect(metaState.loadUnavailable).toBe(true)
      expect(metaState.dataReset).toBe(true)
      // fail-closed：任何写入口在不可读期间短路，磁盘真实数据不被覆盖
      setModelMeta(path.join(root, 'edit.safetensors'), { note: '会话内编辑' })
      await saveStoreNow()
      const disk = JSON.parse(await fs.readFile(storeFile, 'utf-8'))
      expect(disk.models['keep.safetensors'].note).toBe('真数据')
      expect(await fs.readdir(journalDir)).toEqual(['delta-000000000001.json'])
      // 无损坏备份产生（I/O 失败无法备份，也绝不按损坏清理现场）
      const names = await fs.readdir(mvDir)
      expect(names.some((n) => n.startsWith('store.json.bak-'))).toBe(false)
      // 暂不可读对用户可见
      expect(errors.length).toBeGreaterThan(0)
    } finally {
      spy.mockRestore()
      setStoreSaveErrorListener(null)
    }
  })

  it('store.json 内容损坏（非法 JSON）：仍走备份后重置并清空增量日志（口径不变）', async () => {
    const mvDir = path.join(root, '.modelvault')
    await fs.mkdir(mvDir, { recursive: true })
    await fs.writeFile(path.join(mvDir, 'store.json'), '{corrupted')
    await fs.mkdir(path.join(mvDir, 'journal'))
    await fs.writeFile(
      path.join(mvDir, 'journal', 'delta-000000000001.json'),
      '{"seq":1,"entries":[]}',
    )
    await loadData()
    expect(metaState.loadUnavailable).toBe(false)
    expect(metaState.dataReset).toBe(true)
    const names = await fs.readdir(mvDir)
    expect(names.some((n) => n.startsWith('store.json.bak-'))).toBe(true)
    await expect(fs.access(path.join(mvDir, 'journal'))).rejects.toThrow()
  })

  it('增量日志批次读取失败：文件保留、中止回放并暂停写入（区别于损坏隔离）', async () => {
    const abs = await touchModel('r.safetensors')
    setModelMeta(abs, { note: 'v0' })
    await saveStoreNow()
    // 伪造一个「读取会失败」的合法批次（seq=1）
    const journalDir = path.join(root, '.modelvault', 'journal')
    await fs.mkdir(journalDir, { recursive: true })
    const batch = path.join(journalDir, 'delta-000000000001.json')
    const relKey = path.relative(root, abs).split(path.sep).join('/')
    await fs.writeFile(
      batch,
      JSON.stringify({
        seq: 1,
        entries: [{ op: 'set', key: relKey, meta: { note: 'delta' } }],
      }),
    )
    const eio = new Error('EIO')
    eio.code = 'EIO'
    const realReadFile = fs.readFile.bind(fs)
    const spy = vi
      .spyOn(fs, 'readFile')
      .mockImplementation(async (p, ...rest) => {
        if (String(p) === batch) throw eio
        return realReadFile(p, ...rest)
      })
    const errors = []
    setStoreSaveErrorListener((err) => errors.push(err))
    try {
      await loadData()
    } finally {
      // 先恢复真实 fs 再做磁盘断言：断言自身的 readFile 不得命中失败 mock
      spy.mockRestore()
      setStoreSaveErrorListener(null)
    }
    // 批次文件保留（绝不因读取失败被隔离删除）
    expect(await fs.readFile(batch, 'utf-8')).toContain('delta')
    expect(metaState.loadUnavailable).toBe(true)
    // 回放中止：代际未被失败批次之后的任何内容抬升
    expect(metaState.journalSeq).toBe(0)
    expect(errors.length).toBeGreaterThan(0)
  })
})

describe('设置写盘重试与不可读扣押（O1/O4）', () => {
  it('库设置 I/O 暂不可读：不备份不重置，该根写盘被扣押，恢复加载后归还补写', async () => {
    setSettingsSaveDelayForTests(0)
    const libSettingsFile = path.join(root, '.modelvault', 'settings.json')
    await fs.mkdir(path.dirname(libSettingsFile), { recursive: true })
    await fs.writeFile(libSettingsFile, JSON.stringify({ theme: 'dark' }))
    const eaccs = new Error('EACCES')
    eaccs.code = 'EACCES'
    const realReadFile = fs.readFile.bind(fs)
    const spy = vi
      .spyOn(fs, 'readFile')
      .mockImplementation(async (p, ...rest) => {
        if (String(p) === libSettingsFile) throw eaccs
        return realReadFile(p, ...rest)
      })
    const errors = []
    setStoreSaveErrorListener((err) => errors.push(err))
    try {
      await reloadLibrarySettings(root)
      spy.mockRestore()
      // 内存回退默认值且该根进入扣押（O1）
      expect(getSettings().theme).toBe('system')
      expect(isLibrarySettingsUnavailable(root)).toBe(true)
      expect(errors.length).toBeGreaterThan(0)
      // 扣押：设置更新不落盘，磁盘真实文件保持原样
      await updateSettings({ theme: 'light' })
      await flushSettingsSave()
      expect(
        JSON.parse(await fs.readFile(libSettingsFile, 'utf-8')).theme,
      ).toBe('dark')
      // 修复后重新加载：解除扣押，扣押快照归还队列并补写
      await reloadLibrarySettings(root)
      expect(isLibrarySettingsUnavailable(root)).toBe(false)
      await flushSettingsSave()
      expect(
        JSON.parse(await fs.readFile(libSettingsFile, 'utf-8')).theme,
      ).toBe('light')
    } finally {
      spy.mockRestore()
      setStoreSaveErrorListener(null)
    }
  })

  it('设置写盘失败后按退避自动重试，恢复后补写成功（O4）', async () => {
    setSettingsSaveRetryDelayForTests(50)
    const libSettingsFile = path.join(root, '.modelvault', 'settings.json')
    await fs.mkdir(path.dirname(libSettingsFile), { recursive: true })
    // 目标位置被目录占用：首次写盘必然失败（杀软/索引器占用的确定性模拟）
    await fs.mkdir(libSettingsFile, { recursive: true })
    const errors = []
    setStoreSaveErrorListener((err) => errors.push(err))
    try {
      await updateSettings({ theme: 'light' })
      await flushSettingsSave()
      expect(errors).toHaveLength(1)
      // 占位目录移除（占用释放），等退避重试自动补写
      await fs.rm(libSettingsFile, { recursive: true, force: true })
      let written = false
      for (let i = 0; i < 200 && !written; i++) {
        written = await fs.access(libSettingsFile).then(
          () => true,
          () => false,
        )
        if (!written) await new Promise((r) => setTimeout(r, 10))
      }
      expect(written).toBe(true)
      expect(
        JSON.parse(await fs.readFile(libSettingsFile, 'utf-8')).theme,
      ).toBe('light')
      // 重试成功后不再追加失败通知
      expect(errors).toHaveLength(1)
    } finally {
      setStoreSaveErrorListener(null)
      setSettingsSaveRetryDelayForTests(10000)
    }
  })
})
