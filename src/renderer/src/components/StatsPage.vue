<script setup>
import { onMounted, ref } from 'vue'
import CrossLibraryOverview from './CrossLibraryOverview.vue'
import StatsSection from './StatsSection.vue'
import { closeStats, exportUsageStats } from '../store/appStore'
import { useDialogFocus } from '../composables/useDialogFocus'

/**
 * 库统计页（自设置页独立成页）：
 * 全屏展示 StatsSection 的库总览/分类占比/标注覆盖率/基底分布/
 * 重复占用/TOP 5；数据全部由渲染层 state.models 派生，打开即最新。
 * 页面骨架与设置页同族（玻璃容器 + 头部关闭 + 可滚动主体）。
 * ESC 关闭归属模态栈（P0-1）：确认层可见时位于栈顶 LIFO 让位。
 * 焦点管理（O10/OPT-03）：页面级视图（非遮罩模态，trap=false）——
 * 挂载（打开）时焦点移入页面容器，关闭（卸载）时归还触发元素，
 * 与详情页/对比面板共用 useDialogFocus 同一可达性标准。
 * O7：头部提供使用统计导出（全库口径），清理决策可在外部留存依据。
 */

// 组件随打开态挂载（App 侧 v-if），故在挂载时机做焦点进入
const { containerRef, focusIn } = useDialogFocus({
  trap: false,
  onClose: closeStats,
})
onMounted(focusIn)

/** 导出进行中（保存对话框期间禁用按钮，防重复触发） */
const exporting = ref(false)

/**
 * 导出全库使用统计（O7）：csv 便于表格核对，json 便于二次分析
 * @param {'csv'|'json'} format 导出格式
 */
async function onExport(format) {
  if (exporting.value) return
  exporting.value = true
  try {
    await exportUsageStats(format)
  } finally {
    exporting.value = false
  }
}
</script>

<template>
  <div
    ref="containerRef"
    class="stats-page"
    tabindex="-1"
    role="region"
    aria-label="库统计"
  >
    <header class="stats-header">
      <h2>库统计</h2>
      <div class="stats-actions">
        <button
          class="btn"
          :disabled="exporting"
          title="导出全库使用轨迹（CSV，Excel 可直接打开）"
          @click="onExport('csv')"
        >
          导出使用统计…
        </button>
        <button
          class="btn"
          :disabled="exporting"
          title="导出全库使用轨迹（JSON，保留结构化字段）"
          @click="onExport('json')"
        >
          JSON…
        </button>
        <button class="wc-btn" title="关闭统计页" @click="closeStats">
          <svg
            viewBox="0 0 16 16"
            width="12"
            height="12"
            fill="none"
            stroke="currentColor"
            stroke-width="1.8"
            stroke-linecap="round"
            aria-hidden="true"
          >
            <path d="M4 4l8 8M12 4l-8 8" />
          </svg>
        </button>
      </div>
    </header>

    <div class="stats-body">
      <!-- 跨库存储总览（FN-01）：只读汇总所有已登记模型库 -->
      <CrossLibraryOverview />
      <StatsSection />
    </div>
  </div>
</template>

<style scoped>
/* 统计页：占据主内容区位置（与设置页同款玻璃容器） */
.stats-page {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  background: var(--glass-bg-strong);
  backdrop-filter: blur(22px);
  -webkit-backdrop-filter: blur(22px);
  border: 1px solid var(--glass-border);
  border-radius: var(--radius-lg);
  overflow: hidden;
  /* 自适应水平缩进：与设置页同款。窄窗保底 16px；常规宽度按 3% 扩展；
     宽窗封顶 64px——此前 8%/140px 封顶在宽窗上留出大片空白列，内容区
     仅占约 84%，改为内容区约占 94%+，表格/指标卡获得更多可用宽度 */
  --page-inset: clamp(16px, 3%, 64px);
}

.stats-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 16px var(--page-inset);
  border-bottom: 1px solid var(--glass-border);
  flex-shrink: 0;
}

.stats-header h2 {
  font-size: var(--font-lg);
}

/* 头部操作区（导出使用统计 + 关闭）：与标题两端对齐 */
.stats-actions {
  display: flex;
  align-items: center;
  gap: 8px;
}

/* 主体自适应缩进：与设置页一致，内容区随窗口保持适当占用 */
.stats-body {
  padding: 16px var(--page-inset);
  overflow-y: auto;
  scrollbar-gutter: stable;
}
</style>
