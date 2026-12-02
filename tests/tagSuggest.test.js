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
