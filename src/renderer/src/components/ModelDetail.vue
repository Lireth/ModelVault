<script setup>
import { computed, defineAsyncComponent, nextTick, ref, watch } from 'vue'
// 详情页重组件按需加载（O13）：面板骨架与焦点管理保持同步挂载（关闭时
// 焦点归还时序不变，与 App.vue OP-01 同口径），五个重组件的模块代码延迟到
// 首次打开详情页才解析执行——启动期首包不再包含封面/识别/自动信息/
// 兼容性/表单面板
const AutoInfoPanel = defineAsyncComponent(
  () => import('./detail/AutoInfoPanel.vue'),
)
const CivitaiPanel = defineAsyncComponent(
  () => import('./detail/CivitaiPanel.vue'),
)
const CompatibilityPanel = defineAsyncComponent(
  () => import('./detail/CompatibilityPanel.vue'),
)
const CoverPanel = defineAsyncComponent(() => import('./detail/CoverPanel.vue'))
const MetaForm = defineAsyncComponent(() => import('./detail/MetaForm.vue'))
import { useDialogFocus } from '../composables/useDialogFocus'
import {
  closeDetail,
  detailPosition,
  openAdjacentDetail,
  revealModel,
  saveModelData,
  selectedModel,
  showContextMenu,
  state,
  toast,
} from '../store/appStore'

/**
 * 详情页面板骨架（O-4 拆分）：
 * - 中部标注表单列（表单状态/脏检测/保存/收藏评分）→ detail/MetaForm.vue
 * - 左侧封面管理 → detail/CoverPanel.vue（C1，既有拆分）
 * - 右侧信息列：Civitai 识别信息 + 文件元数据（自动解析） →
 *   detail/CivitaiPanel.vue + detail/AutoInfoPanel.vue（本文件编排）。
 *   AutoInfoPanel 的「一键填入」经 MetaForm 暴露的方法写入其本地表单。
 * 本文件保留：遮罩与面板骨架、打开/关闭焦点管理（O10）、Tab 焦点陷阱、
 * ESC 关闭与面板右键菜单。
 */

/** 中部表单列实例：承接 AutoInfoPanel 的「一键填入」（跨列写本地表单） */
const metaFormRef = ref(null)

/* ---------------- 焦点管理（O10：键盘/读屏可达性；OPT-03 统一 composable） ---------------- */

const { containerRef: panelEl, onContainerKeydown: onPanelTab } =
  useDialogFocus({
    isOpen: computed(() => Boolean(selectedModel.value)),
    // ESC 关闭详情页（U1，P0-1 归属模态栈）：表单有未保存修改时经
    // closeDetail 内的确认拦截（C8）。确认层/设置页/画廊打开时位于栈顶，
    // LIFO 天然让位，无需手工 confirm.visible / settingsOpen 守卫
    onClose: () => {
      if (selectedModel.value) closeDetail()
    },
  })

/** 详情面板右键菜单 */
function onPanelContextMenu() {
  if (selectedModel.value) showContextMenu(selectedModel.value.id)
}

/* ---------------- 序列导航（FEA-01：筛选结果内上一个/下一个） ---------------- */

/** 当前模型在筛选结果内且结果多于一个时才显示导航（位置无意义时隐藏） */
const navVisible = computed(
  () => detailPosition.value.index >= 0 && detailPosition.value.total > 1,
)
const canPrev = computed(() => detailPosition.value.index > 0)
const canNext = computed(
  () => detailPosition.value.index < detailPosition.value.total - 1,
)
const positionText = computed(
  () => `${detailPosition.value.index + 1} / ${detailPosition.value.total}`,
)

/* ---------------- 显示名（备注名）快速编辑 ----------------
 * 仅写元数据 alias（软件内显示名），不改动磁盘上的模型文件名；
 * 中部表单「备注名」为完整编辑入口，此处提供免「保存参数」的快捷通道 */

const renameOpen = ref(false)
const renameValue = ref('')
const renameBusy = ref(false)
const renameInput = ref(null)

/** 打开显示名编辑条：预填当前备注名（为空显示占位文件名）并聚焦全选 */
function openRename() {
  if (!selectedModel.value) return
  renameValue.value = selectedModel.value.alias || ''
  renameOpen.value = true
  nextTick(() => {
    renameInput.value?.focus()
    renameInput.value?.select?.()
  })
}

function cancelRename() {
  if (renameBusy.value) return
  renameOpen.value = false
}

/** 输入法组合中的 Enter/Esc 不提交/取消（中文名称输入不被截断） */
function onRenameEnter(e) {
  if (e?.isComposing) return
  submitRename()
}

function onRenameEscape(e) {
  if (e?.isComposing) return
  cancelRename()
}

/** 提交显示名：留空即清除备注名（卡片恢复显示文件名）；模型 id 不变，
 *  详情保持打开，标题即时跟随（alias || name） */
async function submitRename() {
  if (renameBusy.value || !selectedModel.value) return
  renameBusy.value = true
  try {
    const alias = renameValue.value.trim()
    const id = selectedModel.value.id
    const ok = await saveModelData(id, { alias }, { silent: true })
    if (!ok) return
    renameOpen.value = false
    // 同步中部表单副本（只动 alias 一个字段与其脏检测基线），
    // 避免表单里未保存的旧备注名在下次「保存参数」时覆写回来（C8）
    metaFormRef.value?.applyAliasUpdate(alias)
    toast(
      'success',
      alias ? `显示名已更新为「${alias}」` : '已清除显示名，恢复显示文件名',
    )
  } finally {
    renameBusy.value = false
  }
}

// 切换模型时收起显示名编辑条，避免把待改输入带到另一模型
watch(
  () => selectedModel.value?.id,
  () => {
    renameOpen.value = false
  },
)

/* ---------------- 发送到绘画工具目录（F2） ---------------- */

/** 发送在途（按钮禁用，防连点重复复制） */
const sendingToTool = ref(false)

/**
 * 把当前模型（含同名 sidecar）复制到设置页配置的绘画工具目录：
 * 只复制不移动——库内副本与标注始终保留；目标同名文件跳过不覆盖。
 */
async function onSendToTool() {
  const model = selectedModel.value
  if (!model || sendingToTool.value) return
  sendingToTool.value = true
  try {
    const res = await window.api.models.sendToToolDir([model.id])
    if (res?.error) {
      toast('error', res.error)
      return
    }
    if (res?.failed?.length) {
      toast('warn', `发送失败: ${res.failed[0].error}`)
      return
    }
    if (res?.skipped?.length) {
      toast('info', '目标目录已存在同名文件，已跳过（未覆盖）')
      return
    }
    toast('success', `已发送到 ${res.toolDir}`)
  } catch (err) {
    toast('error', `发送到工具目录失败: ${err.message}`)
  } finally {
    sendingToTool.value = false
  }
}
</script>

<template>
  <Teleport to="body">
    <div v-if="selectedModel" class="detail-mask" @click.self="closeDetail">
      <section
        ref="panelEl"
        class="detail-panel"
        tabindex="-1"
        role="dialog"
        aria-modal="true"
        :aria-label="`模型详情：${selectedModel.alias || selectedModel.name}`"
        @contextmenu.prevent="onPanelContextMenu"
        @keydown="onPanelTab"
      >
        <header class="detail-header">
          <h2 :title="selectedModel.name">
            {{ selectedModel.alias || selectedModel.name }}
          </h2>
          <div v-if="navVisible" class="detail-nav">
            <button
              class="wc-btn"
              title="上一个模型（←）"
              :disabled="!canPrev"
              @click="openAdjacentDetail(-1)"
            >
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
                <path d="M10 3L5 8l5 5" />
              </svg>
            </button>
            <span class="detail-nav-pos">{{ positionText }}</span>
            <button
              class="wc-btn"
              title="下一个模型（→）"
              :disabled="!canNext"
              @click="openAdjacentDetail(1)"
            >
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
                <path d="M6 3l5 5-5 5" />
              </svg>
            </button>
          </div>
          <div class="detail-header-actions">
            <button
              class="btn"
              title="修改软件内显示的名称（不改动磁盘文件名）"
              @click="openRename"
            >
              备注名
            </button>
            <button class="btn" @click="revealModel(selectedModel.id)">
              打开所在文件夹
            </button>
            <!-- F2 发送到绘画工具目录：仅在该机器已配置工具目录时出现 -->
            <button
              v-if="state.settings.toolDir"
              class="btn"
              :disabled="sendingToTool"
              title="复制模型与同名 sidecar 到绘画工具目录（只复制不移动，同名不覆盖）"
              @click="onSendToTool"
            >
              {{ sendingToTool ? '发送中…' : '发送到工具目录' }}
            </button>
            <button class="wc-btn" title="关闭" @click="closeDetail">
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

        <!-- 显示名（备注名）快速编辑：仅写元数据 alias，不改动磁盘文件名；
             留空提交即清除备注名，卡片恢复显示文件名 -->
        <div v-if="renameOpen" class="rename-bar">
          <span class="rename-label">显示名</span>
          <input
            ref="renameInput"
            v-model="renameValue"
            class="rename-input"
            type="text"
            maxlength="100"
            spellcheck="false"
            :placeholder="selectedModel.name"
            title="留空提交则清除备注名，恢复显示文件名"
            @keydown.enter.prevent="onRenameEnter"
            @keydown.esc.stop.prevent="onRenameEscape"
          />
          <span class="rename-hint">仅软件内显示，不改动磁盘文件名</span>
          <button
            class="btn btn-primary"
            :disabled="renameBusy"
            @click="submitRename"
          >
            {{ renameBusy ? '保存中…' : '保存' }}
          </button>
          <button class="btn" :disabled="renameBusy" @click="cancelRename">
            取消
          </button>
        </div>

        <div class="detail-body">
          <!-- 左侧：封面管理（CoverPanel，C1） -->
          <CoverPanel />

          <!-- 中部：推荐参数与标注（MetaForm，O-4 拆分） -->
          <MetaForm ref="metaFormRef" />

          <!-- 右侧：识别信息列（Civitai 在线识别 + 文件元数据自动解析） -->
          <div class="detail-info-col">
            <CivitaiPanel />
            <AutoInfoPanel
              @apply-resolution="
                (resMin, resMax) =>
                  metaFormRef?.onAutoApplyResolution(resMin, resMax)
              "
              @apply-triggers="
                (words) => metaFormRef?.onAutoApplyTriggers(words)
              "
            />
            <CompatibilityPanel />
          </div>
        </div>
      </section>
    </div>
  </Teleport>
</template>

<style scoped>
.detail-mask {
  position: fixed;
  /* 从标题栏下方开始，不遮挡标题栏与原生窗口控件（最小化/最大化/关闭） */
  top: var(--titlebar-height);
  left: 0;
  right: 0;
  bottom: 0;
  background: var(--overlay-strong);
  backdrop-filter: blur(6px);
  -webkit-backdrop-filter: blur(6px);
  display: flex;
  align-items: center;
  justify-content: center;
  z-index: var(--z-detail);
  padding: 24px;
}

.detail-panel {
  /* 磨砂玻璃主面板：透出底层极光与网格 */
  background: var(--glass-bg-strong);
  backdrop-filter: blur(22px);
  -webkit-backdrop-filter: blur(22px);
  border: 1px solid var(--glass-border);
  border-radius: var(--radius-xl);
  /* 三列布局（封面/表单/信息列）后加宽面板 */
  width: min(1180px, 100%);
  max-height: calc(100vh - var(--titlebar-height) - 48px);
  display: flex;
  flex-direction: column;
  overflow: hidden;
  box-shadow:
    var(--shadow-lg),
    0 0 60px color-mix(in srgb, var(--accent) 6%, transparent);
}

.detail-header {
  position: relative; /* 序列导航的绝对定位基准（FEA-01 固定居中） */
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 16px 20px;
  border-bottom: 1px solid var(--glass-border);
}

.detail-header h2 {
  font-size: var(--font-lg);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  /* 标题宽度上限：右侧截止于居中导航组之前，超长省略——长文件名
     不得滑入固定导航区（导航位置恒定，不随标题长短漂移） */
  flex: 1;
  min-width: 0;
  max-width: calc(50% - 76px);
}

/* 序列导航（FEA-01）：‹ 位置 › 组绝对定位于头部水平中点——脱离文档流，
 * 位置恒定不随标题长度/操作按钮变化；标题上限见 h2 规则 */
.detail-nav {
  position: absolute;
  left: 50%;
  top: 50%;
  transform: translate(-50%, -50%);
  display: flex;
  align-items: center;
  gap: 6px;
}

.detail-nav-pos {
  font-size: var(--font-sm);
  color: var(--text-muted);
  min-width: 56px;
  text-align: center;
  font-variant-numeric: tabular-nums;
}

.detail-header-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}

/* 显示名编辑条：位于标题与正文之间，编辑态不遮挡三列内容 */
.rename-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 10px 20px;
  border-bottom: 1px solid var(--glass-border);
  background: color-mix(in srgb, var(--bg-card) 55%, transparent);
}

.rename-label {
  flex-shrink: 0;
  font-size: var(--font-xs);
  color: var(--text-muted);
}

.rename-input {
  flex: 1;
  min-width: 0;
  padding: 7px 10px;
  border: 1px solid var(--glass-border);
  border-radius: var(--radius-md);
  background: color-mix(in srgb, var(--bg-card) 60%, transparent);
  color: var(--text);
  font-size: var(--font-xs);
  outline: none;
}

.rename-input:focus {
  border-color: var(--accent);
}

.rename-hint {
  flex-shrink: 0;
  font-size: var(--font-xs);
  color: var(--text-muted);
  opacity: 0.8;
}

.detail-body {
  display: grid;
  /* 三列：封面 | 标注表单 | 识别信息（Civitai + AutoInfo） */
  grid-template-columns: 300px minmax(0, 1fr) 280px;
  gap: 16px;
  padding: 16px 20px;
  overflow-y: auto;
}

/* 右侧识别信息列：Civitai 识别 + 文件元数据（自动解析），纵向排布 */
.detail-info-col {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
}

/* 窄窗口降级：信息列移到封面/表单下方整行铺开，避免三列挤压 */
@media (max-width: 1100px) {
  .detail-body {
    grid-template-columns: 300px minmax(0, 1fr);
  }
  .detail-info-col {
    grid-column: 1 / -1;
  }
}
</style>
