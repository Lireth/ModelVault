import { describe, expect, it } from 'vitest'
import {
  MAX_TAG_SUGGESTIONS,
  suggestTags,
  tokenizeForTags,
} from '../src/shared/tag-suggest'

/**
 * 标签建议测试（F3）：建议只从库内已有标签中选，且必须可解释——
 * 命中理由与分数决定候选顺序，误报（停用词、单字子串）必须被挡掉。
 */

/** 便捷构造标签池 */
function pool(...pairs) {
  return pairs.map(([tag, count = 1]) => ({ tag, count }))
}

describe('tokenizeForTags', () => {
  it('按文件名符号切词、小写化并剔除停用词/纯数字/单字符', () => {
    expect(tokenizeForTags('Anime_Style-V1.2(角色)')).toEqual([
      'anime',
      'style',
      '角色',
    ])
    expect(tokenizeForTags('lora_v1_12345_x')).toEqual(['x'].slice(1))
    expect(tokenizeForTags('')).toEqual([])
    expect(tokenizeForTags(null)).toEqual([])
  })
})

describe('suggestTags', () => {
  it('英文整词命中：名称命中权重最高并给出理由', () => {
    const result = suggestTags(
      { name: 'anime_style_v1.safetensors', tags: [] },
      pool(['anime', 3]),
    )
    expect(result).toHaveLength(1)
    expect(result[0]).toMatchObject({
      tag: 'anime',
      reason: '名称包含',
      count: 3,
    })
    expect(result[0].score).toBeGreaterThanOrEqual(4)
  })

  it('触发词命中单独标注理由', () => {
    const result = suggestTags(
      { name: 'foo.safetensors', triggerWords: '动漫, 赛博朋克', tags: [] },
      pool(['动漫', 5]),
    )
    expect(result.find((r) => r.tag === '动漫')?.reason).toBe('触发词包含')
  })

  it('CJK 子串命中（无分隔符文件名，长度 ≥ 3 才考虑）', () => {
    const hit = suggestTags(
      { name: '赛博朋克城市.safetensors' },
      pool(['赛博朋克']),
    )
    expect(hit.map((r) => r.tag)).toEqual(['赛博朋克'])
    // 两字标签不参与子串匹配（避免「动漫」命中一切含该字的噪声）
    const miss = suggestTags({ name: '动漫城市' }, pool(['动漫']))
    expect(miss).toEqual([])
  })

  it('目录名命中权重低于名称/触发词', () => {
    const result = suggestTags(
      { name: 'plain.safetensors', dirName: '角色' },
      pool(['角色', 2]),
    )
    expect(result[0]).toMatchObject({ tag: '角色', reason: '目录名包含' })
    // 目录名「整词命中」= 1 + 2，低于名称/触发词的 2 + 2
    expect(result[0].score).toBe(3)
    const nameHit = suggestTags({ name: '角色.safetensors' }, pool(['角色']))
    expect(nameHit[0].score).toBeGreaterThan(result[0].score)
  })

  it('已打在模型上的标签与停用词标签不出现', () => {
    const result = suggestTags(
      { name: 'anime lora v1', tags: ['anime'] },
      pool(['anime', 9], ['lora', 99], ['v1', 88]),
    )
    expect(result).toEqual([])
  })

  it('按分数 → 使用次数 → 名称排序并遵守上限', () => {
    const result = suggestTags(
      { name: 'alpha beta gamma delta', tags: [] },
      pool(['alpha', 1], ['beta', 9], ['gamma', 5], ['delta', 2]),
      { limit: 3 },
    )
    // 同为名称整词命中（同分），按库内使用次数降序
    expect(result.map((r) => r.tag)).toEqual(['beta', 'gamma', 'delta'])
    expect(result).toHaveLength(3)
  })

  it('默认上限与空输入', () => {
    const many = Array.from({ length: 20 }, (_, i) => [`tag${i}`, 1])
    const result = suggestTags(
      { name: many.map(([t]) => t).join(' ') },
      pool(...many),
    )
    expect(result).toHaveLength(MAX_TAG_SUGGESTIONS)
    expect(suggestTags({ name: 'x' }, [])).toEqual([])
    expect(suggestTags(null, pool(['a', 1]))).toEqual([])
  })
})

/**
 * 参考实现：与「语料预处理外提」优化前完全一致的朴素算法（每个候选标签
 * 都重新切词并对语料转小写）。用于锁定优化只降低重复计算、不改变结果。
 * 停用词过滤由上方用例独立断言，这里不重复内置停用词表，用例数据也避开
 * 停用词标签，避免两处词表漂移。
 * @param {{name?: string, alias?: string, triggerWords?: string,
 *   dirName?: string, tags?: string[]}} model 模型字段
 * @param {Array<{tag: string, count?: number}>} pool 标签池
 * @param {{limit?: number}} [options] 上限
 */
function suggestTagsNaive(model, pool, { limit = MAX_TAG_SUGGESTIONS } = {}) {
  if (!model || !Array.isArray(pool) || pool.length === 0) return []
  const applied = new Set(
    (Array.isArray(model.tags) ? model.tags : []).map((tag) => `${tag}`),
  )
  const corpora = [
    {
      label: '名称包含',
      weight: 2,
      text: `${model.name || ''} ${model.alias || ''}`.trim(),
    },
    { label: '触发词包含', weight: 2, text: model.triggerWords || '' },
    { label: '目录名包含', weight: 1, text: model.dirName || '' },
  ].filter((entry) => entry.text)
  const suggestions = []
  for (const entry of pool) {
    const tag = typeof entry?.tag === 'string' ? entry.tag : ''
    if (!tag || applied.has(tag)) continue
    const needle = tag.toLowerCase()
    let best = null
    for (const corpus of corpora) {
      const tokens = tokenizeForTags(corpus.text)
      if (tokens.includes(needle)) {
        best = { reason: corpus.label, score: corpus.weight + 2 }
        break
      }
      if (needle.length >= 3 && corpus.text.toLowerCase().includes(needle)) {
        best = { reason: corpus.label, score: corpus.weight }
      }
    }
    if (!best) continue
    suggestions.push({
      tag,
      reason: best.reason,
      score: best.score,
      count: Number.isFinite(entry.count) ? entry.count : 0,
    })
  }
  suggestions.sort(
    (a, b) =>
      b.score - a.score ||
      b.count - a.count ||
      a.tag.localeCompare(b.tag, 'zh-Hans-CN'),
  )
  return suggestions.slice(0, Math.max(1, limit))
}

describe('语料预处理外提（PERF-SUGGEST）：结果与朴素实现逐项一致', () => {
  const cases = [
    {
      model: {
        name: 'Anime_Style_v2.safetensors',
        alias: '动漫风格',
        triggerWords: 'cyberpunk, neon',
        dirName: '角色',
        tags: ['anime'],
      },
      pool: pool(
        ['anime', 9],
        ['style', 4],
        ['动漫风格', 6],
        ['cyberpunk', 2],
        ['neon', 1],
        ['角色', 3],
        ['赛博朋克', 5],
        ['cosplay', 8],
      ),
    },
    {
      model: { name: '赛博朋克城市_夜景.safetensors' },
      pool: pool(
        ['赛博朋克', 1],
        ['赛博朋克城市', 2],
        ['城市夜景', 3],
        ['夜景', 4],
        ['动漫', 9],
      ),
    },
    {
      // 无任何语料：两侧都应返回空结果
      model: { name: '', alias: '', triggerWords: '', dirName: '', tags: [] },
      pool: pool(['anime', 1]),
    },
    {
      // 上限截断：验证排序与 slice 行为一致
      model: { name: 'alpha beta gamma delta epsilon' },
      pool: pool(
        ['alpha', 1],
        ['beta', 9],
        ['gamma', 5],
        ['delta', 2],
        ['epsilon', 7],
      ),
      options: { limit: 2 },
    },
  ]

  for (const [index, item] of cases.entries()) {
    it(`用例 ${index + 1}：建议列表（标签/理由/分数/次数/顺序）一致`, () => {
      expect(suggestTags(item.model, item.pool, item.options)).toEqual(
        suggestTagsNaive(item.model, item.pool, item.options),
      )
    })
  }

  it('数千标签的标签池：只返回命中项，顺序按分数与使用次数', () => {
    const big = Array.from({ length: 2000 }, (_, i) => ({
      tag: `noise-${i}`,
      count: i,
    }))
    big.push(
      { tag: 'cyberpunk', count: 7 },
      { tag: '赛博朋克城市', count: 2 },
      { tag: 'cyber', count: 9 },
      { tag: '赛博朋克', count: 2 },
    )
    const result = suggestTags(
      { name: 'CyberPunk_赛博朋克城市.safetensors' },
      big,
    )
    // 整词命中（4 分）优先于子串命中（2 分），同分按使用次数降序
    expect(result.map((r) => r.tag)).toEqual([
      'cyberpunk',
      '赛博朋克城市',
      'cyber',
      '赛博朋克',
    ])
    expect(result.some((r) => r.tag.startsWith('noise-'))).toBe(false)
  })
})
