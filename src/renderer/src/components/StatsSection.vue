<script setup>
import { computed } from 'vue'
import StatsBaseBreakdown from './stats/StatsBaseBreakdown.vue'
import StatsCoverage from './stats/StatsCoverage.vue'
import StatsDuplicates from './stats/StatsDuplicates.vue'
import StatsExtBreakdown from './stats/StatsExtBreakdown.vue'
import StatsOverview from './stats/StatsOverview.vue'
import StatsRatingBreakdown from './stats/StatsRatingBreakdown.vue'
import StatsTags from './stats/StatsTags.vue'
import StatsTopSize from './stats/StatsTopSize.vue'
import StatsTypeBreakdown from './stats/StatsTypeBreakdown.vue'
import {
  allDuplicateGroups,
  allDuplicateWastedBytes,
  BASE_MODEL_FAMILIES,
  effectiveFavorite,
  effectiveNsfw,
  effectiveRating,
  MODEL_TYPES,
  state,
  typeInfo,
} from '../store/appStore'
import { normalizeBaseModel } from '../../../shared/model-categories'

/**
 * 库统计区编排壳（F7，F-3 图表化增强；OPT-01 板块组件化）：
 * - 总览数字 → stats/StatsOverview.vue
 * - 分类占比 / 格式分布（堆叠条 + 明细行）→ stats/StatsTypeBreakdown.vue /
 *   stats/StatsExtBreakdown.vue
 * - 标注覆盖率 / 评分分布 / 基底模型分布（占比条）→ stats/StatsCoverage.vue /
 *   stats/StatsRatingBreakdown.vue / stats/StatsBaseBreakdown.vue
 * - 重复占用 → stats/StatsDuplicates.vue；最占空间 TOP 5 → stats/StatsTopSize.vue
 * - 区块/堆叠条/占比条共享视觉 → main.css（.stats-section 前缀原语）
 * 本文件保留：全部派生计算（单一来源，经 props 下发各板块）。
 * 全部由渲染层 state.models 派生，零 IPC、随扫描/标注即时刷新；
 * 图表为纯 CSS 条形（无图表库依赖）。
 * OPT-02：总览/分类/格式/基底/TOP5 五组统计合并为单趟 O(n) 聚合
 * （stats 计算一趟遍历同时产出全部 Map 与 TOP5 插入排序结果），
 * extRows/baseRows/topSize 仅做零遍历的展示变换，避免大库多次全量扫描。
 * F6：标签价值聚合（byTag）并入同一趟遍历，标签云只做排序与截取。
 */

/**
 * TOP5 有界插入（替代全量排序 O(n log n) → O(n·k)，k=5）：
 * 等值不交换保持原遍历序（与稳定排序语义一致），满 5 后更小值直接跳过。
 */
function insertTop5(top5, m, size) {
  if (top5.length >= 5 && size <= top5[top5.length - 1].size) return
  top5.push({ m, size })
  let i = top5.length - 1
  while (i > 0 && top5[i - 1].size < top5[i].size) {
    const tmp = top5[i - 1]
    top5[i - 1] = top5[i]
    top5[i] = tmp
    i -= 1
  }
  if (top5.length > 5) top5.pop()
}

const stats = computed(() => {
  const models = state.models
  const byType = new Map()
  const byExt = new Map()
  const byFamily = new Map()
  // F6 标签价值聚合：标签 -> { count, ratingSum, rated, favorites }
  const byTag = new Map()
  const top5 = []
  let totalBytes = 0
  let familyTotal = 0
  let withNote = 0
  let withAlias = 0
  let withParams = 0
  let withCover = 0
  let favorites = 0
  let rated = 0
  let suspect = 0
  let nsfwCount = 0
  let recent = 0
  let usedRecent = 0
  let neverOpened = 0
  const ratingBuckets = { 1: 0, 2: 0, 3: 0, 4: 0, 5: 0 }
  let unrated = 0
  const now = Date.now()
  for (const m of models) {
    const size = Number.isFinite(m.size) ? m.size : 0
    totalBytes += size
    const t = byType.get(m.type) || { count: 0, bytes: 0 }
    t.count += 1
    t.bytes += size
    byType.set(m.type, t)
    // 格式聚合：优先使用扫描结果携带的真实扩展名（OPT-06）：.disabled 只是
    // 禁用后缀，直接截取路径末段会把 a.safetensors.disabled 误统计为 disabled 格式。
    let ext =
      typeof m.ext === 'string' && m.ext
        ? m.ext.replace(/^\./, '').toLowerCase()
        : ''
    if (!ext) {
      // 兼容无 ext 的旧索引：剔除 .disabled 后再取最后一段扩展名
      let id = typeof m.id === 'string' ? m.id : ''
      if (id.toLowerCase().endsWith('.disabled'))
        id = id.slice(0, -'.disabled'.length)
      const dot = id.lastIndexOf('.')
      ext = dot >= 0 ? id.slice(dot + 1).toLowerCase() : '其他'
    }
    const e = byExt.get(ext) || { count: 0, bytes: 0 }
    e.count += 1
    e.bytes += size
    byExt.set(ext, e)
    // 基底家族聚合（未解析不计数，与筛选器命中语义一致）
    const family = normalizeBaseModel(
      m.baseModel || m.autoInfo?.baseModel || '',
    )
    if (family) {
      familyTotal += 1
      const f = byFamily.get(family) || { count: 0, bytes: 0 }
      f.count += 1
      f.bytes += size
      byFamily.set(family, f)
    }
    insertTop5(top5, m, size)
    if (m.note) withNote += 1
    if (m.alias) withAlias += 1
    if (hasAnyParams(m)) withParams += 1
    if (m.hasManualCover) withCover += 1
    // 评分/收藏各取一次（原实现分散调用两次，聚合标签时复用同一结果）
    const rating = effectiveRating(m)
    const favorite = effectiveFavorite(m)
    if (favorite) favorites += 1
    if (rating > 0) rated += 1
    if (m.suspect) suspect += 1
    if (effectiveNsfw(m)) nsfwCount += 1
    // 近 30 天有文件变动的模型（mtimeMs 为文件修改时间）
    if (Number.isFinite(m.mtimeMs) && now - m.mtimeMs < 30 * 24 * 3600 * 1000)
      recent += 1
    // F3 使用轨迹：近 30 天打开过的模型与从未打开的模型
    const openedAt = Number.isFinite(m.lastOpenedAt) ? m.lastOpenedAt : 0
    if (openedAt > 0) {
      if (now - openedAt < 30 * 24 * 3600 * 1000) usedRecent += 1
    } else {
      neverOpened += 1
    }
    if (rating >= 1 && rating <= 5) ratingBuckets[rating] += 1
    else unrated += 1
    // F6：标签使用量/评分均值/收藏数同趟聚合（标签云零二次全库扫描）
    for (const tag of m.tags || []) {
      const agg = byTag.get(tag) || {
        count: 0,
        ratingSum: 0,
        rated: 0,
        favorites: 0,
      }
      agg.count += 1
      if (rating > 0) {
        agg.ratingSum += rating
        agg.rated += 1
      }
      if (favorite) agg.favorites += 1
      byTag.set(tag, agg)
    }
  }
  return {
    total: models.length,
    totalBytes,
    byType,
    byExt,
    byFamily,
    byTag,
    familyTotal,
    top5,
    withNote,
    withAlias,
    withParams,
    withCover,
    favorites,
    rated,
    suspect,
    nsfw: nsfwCount,
    recent,
    usedRecent,
    neverOpened,
    ratingBuckets,
    unrated,
  }
})

/** 推荐参数「有内容」判定：与 search-query 的 params: 语法同口径 */
function hasAnyParams(m) {
  const p = m.params
  if (!p) return false
  return (
    Number.isFinite(p.steps) ||
    Number.isFinite(p.cfgMin) ||
    Number.isFinite(p.cfgMax) ||
    Number.isFinite(p.resMin) ||
    Number.isFinite(p.resMax) ||
    Boolean(p.sampler) ||
    Boolean(p.scheduler) ||
    Boolean(p.precision)
  )
}

/** 单模型平均容量（空库返回 0）：辅助判断库内模型的普遍体积 */
const avgBytes = computed(() =>
  stats.value.total
    ? Math.round(stats.value.totalBytes / stats.value.total)
    : 0,
)

/** 各分类行（含未覆盖到的类型归入其他展示） */
const typeRows = computed(() => {
  const total = stats.value.total
  const rows = []
  for (const t of MODEL_TYPES) {
    const s = stats.value.byType.get(t.key)
    if (!s) continue
    rows.push({
      key: t.key,
      label: typeInfo(t.key).label,
      color: t.color,
      count: s.count,
      bytes: s.bytes,
      pct: total === 0 ? 0 : Math.round((s.count / total) * 100),
    })
  }
  return rows
})

/** 标注覆盖率行（引导补全标注，为备份/导出的数据价值做铺垫） */
const coverageRows = computed(() => [
  { key: 'note', label: '有备注', value: stats.value.withNote },
  { key: 'alias', label: '有备注名', value: stats.value.withAlias },
  { key: 'params', label: '有推荐参数', value: stats.value.withParams },
  { key: 'cover', label: '有封面', value: stats.value.withCover },
])

/** 最占空间 TOP 5（轻量占用分析：清理场景定位大头；pct 为占总容量的百分比） */
const topSize = computed(() => {
  const total = stats.value.totalBytes
  return stats.value.top5.map(({ m, size }) => ({
    id: m.id,
    name: m.alias || m.name,
    size: m.size,
    pct: total > 0 ? Math.round((size / total) * 100) : 0,
  }))
})

/* ---------------- F-3 图表化增强 ---------------- */

/**
 * 格式分布（按扩展名聚合）：与分类占比同款堆叠条 + 明细行；
 * 按容量降序，配色循环取自语义色板（safetensors 通常居首取主色）。
 */
const EXT_PALETTE = [
  'var(--accent)',
  'var(--accent-2)',
  'var(--success)',
  'var(--warning)',
  'var(--warning-soft)',
  'var(--text-muted)',
]

const extRows = computed(() => {
  const total = stats.value.total
  return [...stats.value.byExt.entries()]
    .map(([ext, s]) => ({ ext, count: s.count, bytes: s.bytes }))
    .sort((a, b) => b.bytes - a.bytes || b.count - a.count)
    .map((row, i) => ({
      ...row,
      color: EXT_PALETTE[i % EXT_PALETTE.length],
      pct: total === 0 ? 0 : Math.round((row.count / total) * 100),
    }))
})

/** 评分分布行（5★ → 1★ + 未评分；空库不渲染该区块） */
const ratingRows = computed(() => {
  const total = stats.value.total
  if (!total) return []
  const rows = [5, 4, 3, 2, 1].map((star) => ({
    star,
    label: '★'.repeat(star),
    count: stats.value.ratingBuckets[star],
    pct: Math.round((stats.value.ratingBuckets[star] / total) * 100),
  }))
  rows.push({
    star: 0,
    label: '未评分',
    count: stats.value.unrated,
    pct: Math.round((stats.value.unrated / total) * 100),
  })
  return rows
})

/**
 * 基底模型家族分布（F-2 数据源）：仅统计已解析/已回填基底模型的条目，
 * 按家族聚合计数与容量；未知（未解析）数量单列——筛选器命中语义与之一致
 * （未解析不命中任何家族）。聚合在 stats 单趟遍历内完成（OPT-02），
 * 此处仅按 BASE_MODEL_FAMILIES 固定顺序取行。
 */
const baseRows = computed(() => {
  const byFamily = stats.value.byFamily
  const total = stats.value.familyTotal
  return {
    total,
    rows: BASE_MODEL_FAMILIES.filter((f) => byFamily.has(f.key)).map((f) => {
      const s = byFamily.get(f.key)
      return {
        key: f.key,
        label: f.label,
        count: s.count,
        bytes: s.bytes,
        pct: total === 0 ? 0 : Math.round((s.count / total) * 100),
      }
    }),
  }
})

/** 标签云展示上限：超出改为提示（完整标签池由筛选下拉检索覆盖） */
const TAG_CLOUD_LIMIT = 16

/**
 * 标签价值行（F6）：由 stats 单趟聚合结果排序截取——使用量降序、同量按中文序；
 * weight 为相对最高频标签的占比（组件据此分档字号）；active 反映当前标签筛选。
 */
const tagCloud = computed(() => {
  const agg = stats.value.byTag
  if (agg.size === 0) return null
  const list = [...agg.entries()]
  list.sort((a, b) => b[1].count - a[1].count || a[0].localeCompare(b[0]))
  const first = list[0]
  const max = first ? first[1].count : 0
  return {
    total: list.length,
    rows: list.slice(0, TAG_CLOUD_LIMIT).map(([tag, s]) => ({
      tag,
      count: s.count,
      avgRating: s.rated ? Math.round((s.ratingSum / s.rated) * 10) / 10 : 0,
      favorites: s.favorites,
      weight: max ? s.count / max : 0,
      active: state.tagFilters.includes(tag),
    })),
  }
})

/**
 * 重复占用统计（FEAT-1）：组数 / 冗余副本数 / 可释放空间占比。
 * OPT-03：统计页保持全库口径（含隐藏的 NSFW 模型），与总览/NSFW 统计一致
 */
const dupStats = computed(() => {
  const groups = allDuplicateGroups.value
  if (groups.length === 0) return null
  let redundant = 0
  for (const g of groups) redundant += g.models.length - 1
  const total = stats.value.totalBytes
  return {
    groups: groups.length,
    redundant,
    wastedPct:
      total > 0 ? Math.round((allDuplicateWastedBytes.value / total) * 100) : 0,
  }
})
</script>

<template>
  <div class="stats-section">
    <StatsOverview :stats="stats" :avg-bytes="avgBytes" />

    <div class="stats-grid">
      <!-- 分类占比 -->
      <StatsTypeBreakdown :rows="typeRows" :total-bytes="stats.totalBytes" />

      <!-- 标注覆盖率 -->
      <StatsCoverage :rows="coverageRows" :total="stats.total" />
    </div>

    <div class="stats-grid">
      <!-- 格式分布：按扩展名聚合（与扫描文件类型设置呼应） -->
      <StatsExtBreakdown :rows="extRows" :total-bytes="stats.totalBytes" />

      <!-- 评分分布：定位评分集中度与待评分存量 -->
      <StatsRatingBreakdown :rows="ratingRows" />
    </div>

    <!-- 基底模型分布（F-3，数据源 F-2）：清理「基底不匹配」模型时的全局视角 -->
    <StatsBaseBreakdown v-if="baseRows.total" :data="baseRows" />

    <!-- 标签价值云（F6）：使用量分档字号，点击直接套用/取消该标签筛选 -->
    <StatsTags v-if="tagCloud" :rows="tagCloud.rows" :total="tagCloud.total" />

    <!-- 重复占用（F-3，数据源 FEAT-1）：把「可释放空间」量化为清理动机 -->
    <StatsDuplicates
      v-if="dupStats"
      :dup="dupStats"
      :wasted-bytes="allDuplicateWastedBytes"
    />

    <!-- 最占空间 TOP 5：占比条直观看占用，点击行打开模型详情 -->
    <StatsTopSize v-if="topSize.length" :rows="topSize" />
  </div>
</template>

<style scoped>
.stats-section {
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.stats-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 16px;
}

@media (max-width: 720px) {
  .stats-grid {
    grid-template-columns: 1fr;
  }
}
</style>
