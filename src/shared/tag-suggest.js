/**
 * 标签建议（F3 启发式，主/渲染共用纯函数）：
 *
 * 自由标签的覆盖率直接决定筛选体验，但逐个人工打标成本高。本模块只用
 * **本地已有信息**给出候选（零网络、零隐私外泄）：
 * - 语料：模型名 / 备注名 / 触发词 / 所在目录名；
 * - 词表：**当前库已存在的标签池**（不凭空造新词，避免产生「只出现一次、
 *   永不复用」的噪声标签）；按使用次数加权，高频标签更容易被建议；
 * - 只建议尚未打在模型上的标签，输出附命中理由，由用户在详情页逐个确认
 *   （建议即候选，绝不自动写入——与「空字段才写入」的既有安全范式一致）。
 *
 * 匹配策略：英文/数字按分隔符切词后**整词命中**权重高；CJK 标签按子串命中
 * （中文文件名通常没有分隔符），长度 ≥ 3 的子串才算命中，降低单字误报。
 */

/** 词元分隔符：空格、下划线、连字符、点、括号等常见文件名符号 */
const TOKEN_SPLIT_RE = /[\s_\-.,;:()[\]{}【】（）·]+/

/** 无信息量词元（不参与整词匹配，避免 "lora"/"v1" 之类的建议） */
const STOPWORDS = new Set([
  'lora',
  'locon',
  'lycoris',
  'model',
  'models',
  'checkpoint',
  'safetensors',
  'ckpt',
  'pt',
  'pth',
  'bin',
  'final',
  'last',
  'new',
  'old',
  'v1',
  'v2',
  'v3',
  'v4',
  'v5',
  'ver',
  'version',
  'epoch',
  'step',
  'steps',
  'train',
  'trained',
])

/** 单次建议上限（详情页候选行保持轻量） */
export const MAX_TAG_SUGGESTIONS = 6

/**
 * 文本切词（小写、去空、去停用词、长度 ≥ 2）
 * @param {unknown} text 原始文本
 * @returns {string[]}
 */
export function tokenizeForTags(text) {
  if (typeof text !== 'string' || !text) return []
  return text
    .toLowerCase()
    .split(TOKEN_SPLIT_RE)
    .map((token) => token.trim())
    .filter(
      (token) =>
        token.length >= 2 && !STOPWORDS.has(token) && !/^\d+$/.test(token),
    )
}

/**
 * 标签建议候选（纯函数）
 * @param {{name?: string, alias?: string, triggerWords?: string,
 *   dirName?: string, tags?: string[]}} model 模型字段（目录名由调用方从
 *   相对/绝对路径取父目录 basename）
 * @param {Array<{tag: string, count: number}>} pool 库内标签池（含使用次数）
 * @param {{limit?: number}} [options] limit 建议上限（默认 6）
 * @returns {Array<{tag: string, reason: string, score: number, count: number}>}
 */
export function suggestTags(model, pool, { limit = MAX_TAG_SUGGESTIONS } = {}) {
  if (!model || !Array.isArray(pool) || pool.length === 0) return []
  const applied = new Set(
    (Array.isArray(model.tags) ? model.tags : []).map((tag) => `${tag}`),
  )
  /** 语料分区：整词命中权重高于子串命中（名称/别名 2，触发词 2，目录 1） */
  const corpora = [
    {
      label: '名称包含',
      weight: 2,
      text: `${model.name || ''} ${model.alias || ''}`.trim(),
    },
    { label: '触发词包含', weight: 2, text: model.triggerWords || '' },
    { label: '目录名包含', weight: 1, text: model.dirName || '' },
  ].filter((entry) => entry.text)

  /**
   * 语料预处理（PERF-SUGGEST，循环不变量外提）：
   * 三段语料在整次建议计算中固定不变，而候选标签来自全库标签池。原实现把
   * 切词与小写化留在标签池循环内，每个候选标签都要对每段语料重复执行
   * toLowerCase/split/map/filter（池大小 × 语料数 次，且每次分配新数组）。
   * 这里一次性算好词元集合与小写文本，循环内只做 O(1) 集合判定与子串查找。
   */
  const corpusIndex = corpora.map((corpus) => ({
    label: corpus.label,
    weight: corpus.weight,
    tokens: new Set(tokenizeForTags(corpus.text)),
    lowerText: corpus.text.toLowerCase(),
  }))

  /** @type {Array<{tag: string, reason: string, score: number, count: number}>} */
  const suggestions = []
  for (const entry of pool) {
    const tag = typeof entry?.tag === 'string' ? entry.tag : ''
    if (!tag || applied.has(tag)) continue
    const needle = tag.toLowerCase()
    // 词表侧的停用词（如真有用户打了 lora/checkpoint）不参与建议：
    // 这类标签在任何文件名里都高频出现，建议它没有信息量
    if (STOPWORDS.has(needle)) continue
    let best = null
    for (const corpus of corpusIndex) {
      // 整词命中：标签本身作为独立词元出现（英文/数字场景）
      if (corpus.tokens.has(needle)) {
        best = { reason: corpus.label, score: corpus.weight + 2 }
        break
      }
      // 子串命中：CJK 标签与无分隔符文本（长度 ≥ 3 才考虑，降低单字误报）
      if (needle.length >= 3 && corpus.lowerText.includes(needle)) {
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
