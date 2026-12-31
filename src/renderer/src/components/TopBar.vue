<script setup>
import { onBeforeUnmount, onMounted, ref } from 'vue'
import { chooseFolder, scanModels, state } from '../store/appStore'
import { useEscStack } from '../composables/useEscStack'
import { isTauriRuntime } from '../api/platform'
import { useI18n } from '../i18n'
import {
  closeMainWindow,
  minimizeMainWindow,
  toggleMaximizeMainWindow,
} from '../api/window-controls'

/**
 * 窄屏操作菜单（OPT-1）：
 * 侧边栏操作区（重新扫描/选择文件夹）在窗口宽度 <960px 时
 * 被 Sidebar.vue 的媒体查询整体隐藏，核心操作在窄窗口下不可达。
 * 此处于标题栏提供替代入口（☰ 按钮 + 下拉菜单），仅在同样 <960px 时显示；
 * 宽屏下 display:none，桌面端布局与交互零变化。
 */

/** 下拉菜单根元素（判断指针事件是否来自菜单外部） */
const { t } = useI18n()
const menuRoot = ref(null)
/** 菜单开合状态 */
const menuOpen = ref(false)

/** 是否 Tauri 运行时（仅该环境渲染无边框窗口控制按钮） */
const isTauri = isTauriRuntime()

function toggleMenu() {
  menuOpen.value = !menuOpen.value
}

function closeMenu() {
  menuOpen.value = false
}

/** 重新扫描（与侧边栏按钮同规则：扫描中/未选择文件夹时禁用） */
function onRescan() {
  closeMenu()
  if (!state.scanning) scanModels()
}

function onChooseFolder() {
  closeMenu()
  chooseFolder()
}

function onMinimizeWindow() {
  void minimizeMainWindow()
}

function onToggleMaximizeWindow() {
  void toggleMaximizeMainWindow()
}

function onCloseWindow() {
  void closeMainWindow()
}

/** 点击菜单外部区域关闭（pointerdown 先于 click，避免误触菜单项后状态残留） */
function onWindowPointerDown(e) {
  if (menuOpen.value && !menuRoot.value?.contains(e.target)) closeMenu()
}

// ESC 关闭菜单（P0-1 归属模态栈）：菜单打开期间入栈，Esc 归栈顶所有——
// 菜单后开于详情页/确认层时天然压住其作用域，不再依赖捕获阶段注册顺序
useEscStack(closeMenu, { active: menuOpen })

/** 断点与 Sidebar.vue 的 960px 联动：跨回宽屏时关闭菜单，避免触发按钮已隐藏而菜单残留 */
const narrowQuery = window.matchMedia('(max-width: 960px)')
function onNarrowChange(e) {
  if (!e.matches) closeMenu()
}

onMounted(() => {
  window.addEventListener('pointerdown', onWindowPointerDown)
  narrowQuery.addEventListener('change', onNarrowChange)
})

onBeforeUnmount(() => {
  window.removeEventListener('pointerdown', onWindowPointerDown)
  narrowQuery.removeEventListener('change', onNarrowChange)
})
</script>

<template>
  <!-- 标题栏：整行可拖动移动窗口；Electron 右上角为原生窗口控件（WCO），
       Tauri 无边框窗口在右侧渲染同风格窗口控件 -->
  <header class="titlebar" data-tauri-drag-region>
    <div class="brand" data-tauri-drag-region>
      <span class="brand-name" data-tauri-drag-region>模匣</span>
      <span class="brand-en" data-tauri-drag-region>ModelVault</span>
    </div>

    <!-- 窄屏操作入口（OPT-1）：仅 <960px 显示，替代被隐藏的侧边栏操作区 -->
    <div ref="menuRoot" class="narrow-actions">
      <button
        class="wc-btn narrow-actions-btn"
        :title="t('topbar.moreActions')"
        :aria-label="t('topbar.moreActions')"
        aria-haspopup="true"
        :aria-expanded="menuOpen"
        @click="toggleMenu"
      >
        <svg
          viewBox="0 0 16 16"
          width="16"
          height="16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.6"
          stroke-linecap="round"
          aria-hidden="true"
        >
          <path d="M2.5 4.5h11M2.5 8h11M2.5 11.5h11" />
        </svg>
      </button>
      <div v-if="menuOpen" class="narrow-actions-menu" role="menu">
        <button
          class="menu-item"
          role="menuitem"
          :title="t('sidebar.rescanTitle')"
          :disabled="state.scanning || !state.folder"
          @click="onRescan"
        >
          {{ state.scanning ? t('sidebar.scanning') : t('sidebar.rescan') }}
        </button>
        <button
          class="menu-item"
          role="menuitem"
          :title="t('sidebar.chooseFolderTitle')"
          @click="onChooseFolder"
        >
          {{ t('sidebar.chooseFolder') }}
        </button>
      </div>
    </div>

    <!-- Tauri 无边框窗口控制区（Electron 下不渲染，仍由原生 WCO 提供） -->
    <div v-if="isTauri" class="tauri-window-controls">
      <button
        class="wc-btn tauri-win-btn"
        :title="t('topbar.minimize')"
        :aria-label="t('topbar.minimize')"
        @click="onMinimizeWindow"
      >
        <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
          <path d="M3 8.5h10" stroke="currentColor" stroke-width="1.4" />
        </svg>
      </button>
      <button
        class="wc-btn tauri-win-btn"
        :title="t('topbar.maximizeRestore')"
        :aria-label="t('topbar.maximizeOrRestore')"
        @click="onToggleMaximizeWindow"
      >
        <svg
          viewBox="0 0 16 16"
          width="14"
          height="14"
          fill="none"
          stroke="currentColor"
          stroke-width="1.3"
          aria-hidden="true"
        >
          <rect x="3.2" y="3.2" width="9.6" height="9.6" rx="1" />
        </svg>
      </button>
      <button
        class="wc-btn tauri-win-btn tauri-win-close"
        :title="t('topbar.close')"
        :aria-label="t('topbar.close')"
        @click="onCloseWindow"
      >
        <svg
          viewBox="0 0 16 16"
          width="14"
          height="14"
          fill="none"
          stroke="currentColor"
          stroke-width="1.4"
          aria-hidden="true"
        >
          <path d="M3.5 3.5l9 9M12.5 3.5l-9 9" />
        </svg>
      </button>
    </div>
  </header>
</template>

<style scoped>
/* 窄屏操作入口（OPT-1）：默认隐藏，<960px 时显示（断点与 Sidebar.vue 联动） */
.narrow-actions {
  display: none;
  position: relative;
  /* 紧随品牌区之后布局，避开右上角原生窗口控件（WCO）区域 */
  margin-right: auto;
}

.narrow-actions-btn {
  font-size: var(--font-lg);
  line-height: 1;
  /* 标题栏整行为拖拽区，交互按钮必须排除拖动，否则点击被拖动区域吞掉 */
  -webkit-app-region: no-drag;
}

.narrow-actions-menu {
  position: absolute;
  top: calc(100% + 6px);
  left: 0;
  /* 高于内容区，低于详情弹层(100)/Toast(200)/确认层(210) */
  z-index: 50;
  min-width: 168px;
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: 6px;
  /* 玻璃浮层：磨砂半透明 + 亮边 */
  background: var(--glass-bg-strong);
  backdrop-filter: blur(var(--glass-blur));
  -webkit-backdrop-filter: blur(var(--glass-blur));
  border: 1px solid var(--glass-border);
  border-radius: var(--radius-md);
  box-shadow: var(--shadow-md);
}

.menu-item {
  padding: 8px 12px;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text);
  font-size: var(--font-sm);
  text-align: left;
  cursor: pointer;
  white-space: nowrap;
  -webkit-app-region: no-drag;
}

.menu-item:hover:not(:disabled) {
  background: var(--bg-hover);
}

.menu-item:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

/* Tauri 无边框窗口控制区：保持 40px 标题栏高度与既有 WC 按钮视觉语言 */
.tauri-window-controls {
  display: flex;
  align-items: center;
  gap: 2px;
  margin-left: 4px;
  margin-right: -10px;
  flex-shrink: 0;
}

.tauri-win-btn {
  width: 34px;
  height: 28px;
}

.tauri-win-close:hover {
  background: var(--danger);
  color: #fff;
}

/* md 断点 960px：与 Sidebar.vue 窄屏图标栏联动（原 900px，与窗口 minWidth=960
   对齐后 100% DPI 下拖到最窄即可触达，消除死区） */
@media (max-width: 960px) {
  .narrow-actions {
    display: block;
  }
}
</style>
