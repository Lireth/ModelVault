<script setup>
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import {
  CUSTOMIZABLE_SHORTCUT_DEFS,
  checkShortcutAssignment,
  describeShortcutRows,
  normalizeShortcutOverrides,
} from '../../../../shared/shortcuts'
import { saveSettings, state, toast } from '../../store/appStore'

/**
 * 设置页「快捷键」板块（F4）：
 * 全局快捷键此前固定写死，与输入法/浏览器扩展/个人习惯冲突时只能适应。
 * 本板块提供按键捕获：点击「修改」后按下目标组合即保存（Esc 取消）。
 * - 校验与规范化共用 shared/shortcuts（裸字母、符号键、重复修饰键被拒绝；
 *   与其它动作冲突时行内提示并保留原绑定）；
 * - 保存即时生效（saveSettings → 主进程规范化 → 回填 state.settings），
 *   不参与设置页的「保存」按钮与脏数据保护（键位无中间态）；
 * - Esc 捕获期间被本板块消费（阻止冒泡），不会顺带关闭设置页。
 */

/** 正在捕获新组合的动作键（空串 = 未捕获） */
const capturing = ref('')
/** 行内错误提示（校验失败/保存失败） */
const error = ref('')

const rows = computed(() =>
  describeShortcutRows(state.settings.shortcutOverrides),
)

/**
 * 把按键事件转换为绑定文本（仅收集修饰键 + 主键；纯修饰键按下返回空串）
 * @param {KeyboardEvent} e 键盘事件
 * @returns {string}
 */
function textFromEvent(e) {
  if (!e.key || ['Control', 'Meta', 'Shift', 'Alt'].includes(e.key)) return ''
  const parts = []
  if (e.ctrlKey || e.metaKey) parts.push('Ctrl')
  if (e.shiftKey) parts.push('Shift')
  if (e.altKey) parts.push('Alt')
  parts.push(e.key.length === 1 ? e.key.toUpperCase() : e.key)
  return parts.join('+')
}

/**
 * 捕获态键盘监听（捕获阶段 + 阻断传播）：避免新组合顺带触发列表快捷键
 * 或设置页 Esc 关闭行为
 * @param {KeyboardEvent} e 键盘事件
 */
async function onCaptureKeydown(e) {
  if (!capturing.value) return
  e.preventDefault()
  e.stopPropagation()
  if (e.key === 'Escape') {
    capturing.value = ''
    error.value = ''
    return
  }
  const text = textFromEvent(e)
  if (!text) return
  const actionKey = capturing.value
  const check = checkShortcutAssignment(
    state.settings.shortcutOverrides,
    actionKey,
    text,
  )
  if ('error' in check) {
    error.value = check.error
    return
  }
  const next = normalizeShortcutOverrides({
    ...state.settings.shortcutOverrides,
    [actionKey]: check.binding.text,
  })
  const label =
    CUSTOMIZABLE_SHORTCUT_DEFS.find((def) => def.key === actionKey)?.label ||
    actionKey
  const ok = await saveSettings({ shortcutOverrides: next })
  if (!ok) {
    error.value = '保存失败，请稍后重试'
    return
  }
  capturing.value = ''
  error.value = ''
  toast('success', `「${label}」已设为 ${check.binding.text}`)
}

/**
 * 恢复单个动作为默认绑定
 * @param {string} actionKey 动作键
 */
async function resetAction(actionKey) {
  const next = { ...state.settings.shortcutOverrides }
  delete next[actionKey]
  const ok = await saveSettings({
    shortcutOverrides: normalizeShortcutOverrides(next),
  })
  if (!ok) {
    error.value = '保存失败，请稍后重试'
    return
  }
  error.value = ''
  capturing.value = ''
}

/** 恢复全部默认快捷键 */
async function resetAll() {
  const ok = await saveSettings({ shortcutOverrides: {} })
  if (!ok) {
    error.value = '保存失败，请稍后重试'
    return
  }
  error.value = ''
  capturing.value = ''
  toast('success', '已恢复默认快捷键')
}

/** 进入/退出捕获态（再次点击同一行取消） */
function startCapture(actionKey) {
  error.value = ''
  capturing.value = capturing.value === actionKey ? '' : actionKey
}

onMounted(() => window.addEventListener('keydown', onCaptureKeydown, true))
onBeforeUnmount(() =>
  window.removeEventListener('keydown', onCaptureKeydown, true),
)
</script>

<template>
  <h3>快捷键</h3>
  <div class="settings-group">
    <div v-for="row in rows" :key="row.key" class="setting-row shortcut-row">
      <div class="setting-info">
        <span class="setting-title">{{ row.label }}</span>
        <span class="setting-desc">{{ row.desc }}</span>
      </div>
      <div class="shortcut-actions">
        <span
          class="shortcut-key"
          :class="{ capturing: capturing === row.key }"
          :title="`默认：${row.defText}`"
        >
          {{ capturing === row.key ? '请按下新组合…' : row.binding.text }}
        </span>
        <button class="btn" @click="startCapture(row.key)">
          {{ capturing === row.key ? '取消' : '修改' }}
        </button>
        <button
          class="btn"
          :disabled="!row.isCustom"
          :title="row.isCustom ? `恢复为 ${row.defText}` : '已是默认绑定'"
          @click="resetAction(row.key)"
        >
          恢复默认
        </button>
      </div>
    </div>
    <div class="setting-row">
      <div class="setting-info">
        <span class="setting-title">恢复全部默认</span>
        <span class="setting-desc"
          >清除全部自定义绑定（Esc 为模态逐层退出协议，不参与自定义）</span
        >
      </div>
      <div class="setting-actions">
        <button class="btn" @click="resetAll">全部恢复默认</button>
      </div>
    </div>
    <p v-if="error" class="shortcut-error" role="alert">{{ error }}</p>
  </div>
</template>

<style scoped>
.shortcut-row {
  align-items: center;
}

.shortcut-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}

/* 当前绑定：等宽字体显示组合键，捕获态高亮为强调色 */
.shortcut-key {
  min-width: 108px;
  text-align: center;
  padding: 4px 10px;
  border: 1px solid var(--glass-border);
  border-radius: var(--radius-sm);
  background: color-mix(in srgb, var(--bg) 55%, transparent);
  color: var(--text);
  font-family: var(--font-mono, monospace);
  font-size: var(--font-xs);
  white-space: nowrap;
}

.shortcut-key.capturing {
  border-color: var(--accent);
  color: var(--accent);
}

.shortcut-error {
  margin-top: 6px;
  font-size: var(--font-xs);
  color: var(--danger);
}
</style>
