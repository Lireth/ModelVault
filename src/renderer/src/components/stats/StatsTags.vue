<script setup>
import { toggleTagFilter } from '../../store/appStore'

/**
 * 库统计「标签价值」云（F6）：
 * 标签体系已支持多标签 AND 筛选、全池检索与全库重命名/合并，但「哪些标签
 * 真正有效（命中多、评分高、收藏多）」在界面上不可见——标签治理（合并
 * 近义标签、清理无效标签）缺少数据依据。本块按使用量分档放大字号形成云图，
 * 悬停给出使用量/平均评分/收藏数，点击直接套用或取消该标签筛选
 * （与结果栏同一实现 toggleTagFilter：AND 语义、上限同源）。
 * 数据由 StatsSection 单趟聚合下发，零二次全库扫描。
 */

defineProps({
  /** 标签行（StatsSection 的 tagCloud：{ tag, count, avgRating, favorites, weight, active }） */
  rows: { type: Array, required: true },
  /** 全库标签总数（仅展示前 N 个，超出时提示去筛选下拉检索） */
  total: { type: Number, default: 0 },
})
</script>

<template>
  <div class="stats-block">
    <h4>标签价值</h4>
    <div class="tag-cloud">
      <button
        v-for="t in rows"
        :key="t.tag"
        class="tag-chip"
        :class="{ active: t.active }"
        :style="{ fontSize: `${12 + Math.round(t.weight * 8)}px` }"
        :title="`${t.count} 个模型 · 平均 ${t.avgRating || '未评分'}${t.avgRating ? '★' : ''} · ${t.favorites} 个收藏（点击${t.active ? '取消' : '套用'}该标签筛选）`"
        @click="toggleTagFilter(t.tag)"
      >
        {{ t.tag }}<span class="tag-count">{{ t.count }}</span>
      </button>
    </div>
    <p v-if="total > rows.length" class="tag-hint">
      共 {{ total }} 个标签，仅展示使用最多的
      {{ rows.length }} 个；其余可在筛选下拉中检索。
    </p>
  </div>
</template>

<style scoped>
/* 云图：换行流式布局，字号由使用量档位决定（12~20px） */
.tag-cloud {
  display: flex;
  flex-wrap: wrap;
  gap: 6px 10px;
  align-items: baseline;
}

.tag-chip {
  border: 1px solid var(--glass-border);
  border-radius: var(--radius-full);
  background: transparent;
  color: var(--text);
  cursor: pointer;
  padding: 2px 10px;
  line-height: 1.5;
  transition:
    border-color var(--dur-fast) var(--ease-out),
    background var(--dur-fast) var(--ease-out),
    color var(--dur-fast) var(--ease-out);
}

.tag-chip:hover {
  border-color: var(--accent);
  color: var(--accent);
}

/* 生效中的标签筛选：与结果栏 chip 选中态同一视觉语言 */
.tag-chip.active {
  border-color: var(--accent);
  background: color-mix(in srgb, var(--accent) 16%, transparent);
  color: var(--accent);
}

.tag-count {
  margin-left: 6px;
  font-size: 10px;
  color: var(--text-muted);
  font-variant-numeric: tabular-nums;
}

.tag-chip.active .tag-count {
  color: var(--accent);
}

.tag-hint {
  margin-top: 8px;
  font-size: var(--font-xs);
  color: var(--text-muted);
}
</style>
