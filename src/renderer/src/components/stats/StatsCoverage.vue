<script setup>
import { jumpFromStats } from '../../store/appStore'

/**
 * 库统计「标注覆盖率」块（OPT-01 自 StatsSection.vue 按域拆出）：
 * 备注/备注名/推荐参数/封面的覆盖进度条（引导补全标注，
 * 为备份/导出的数据价值做铺垫）。
 * 区块/占比条视觉为 main.css 共享原语（.stats-section 前缀）。
 * F16：可跳转的行点击后套用「缺失」筛选语法并切回模型视图，让「待补全」
 * 直接变成可处理的清单；备注名无对应筛选语法，保持只读。
 */

const props = defineProps({
  /** 覆盖率行（StatsSection 的 coverageRows computed） */
  rows: { type: Array, required: true },
  /** 全库模型总数（空库时渲染占位） */
  total: { type: Number, default: 0 },
})

/** 覆盖率行 key → 「缺失」筛选语法（无对应语法的行不跳转） */
const MISSING_SEARCH = {
  note: 'note:no',
  params: 'params:no',
  cover: 'cover:no',
}

/**
 * 覆盖率行跳转：仅对有「缺失」语法的行生效。disabled 按钮在真实浏览器不会
 * 触发 click，但程序化派发仍会命中监听器，故在此再守一道——只读行被误触发
 * 时不得连带关闭统计页。
 * @param {{key: string}} row 覆盖率行
 */
function onRowJump(row) {
  const search = MISSING_SEARCH[row.key]
  if (search) jumpFromStats({ search })
}

/** 占比（0-100 整数；空库返回 0） */
function pctOf(n) {
  return props.total === 0 ? 0 : Math.round((n / props.total) * 100)
}
</script>

<template>
  <div class="stats-block">
    <h4>标注覆盖率</h4>
    <div v-if="total" class="coverage">
      <button
        v-for="row in rows"
        :key="row.key"
        class="cov-row stats-row-btn"
        :disabled="!MISSING_SEARCH[row.key]"
        :title="
          MISSING_SEARCH[row.key]
            ? `筛选${row.label.replace('有', '无')}的模型`
            : '备注名暂无对应筛选语法'
        "
        @click="onRowJump(row)"
      >
        <span class="cov-label">{{ row.label }}</span>
        <div class="cov-bar">
          <div
            class="cov-fill"
            :style="{ width: `${pctOf(row.value)}%` }"
          ></div>
        </div>
        <span class="cov-value cov-wide"
          >{{ row.value }} 项 · {{ pctOf(row.value) }}%</span
        >
      </button>
    </div>
    <p v-else class="stats-empty">尚未扫描模型</p>
  </div>
</template>
