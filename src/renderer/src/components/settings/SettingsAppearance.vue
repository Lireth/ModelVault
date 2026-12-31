<script setup>
import { ACCENT_PRESETS, CUSTOM_ACCENT_RE } from '../../constants/accents'
import { CARD_SIZE_OPTIONS, SORT_OPTIONS } from '../../store/appStore'
import { useI18n } from '../../i18n'
import { enumLabel } from '../../i18n/labels'

const { t } = useI18n()

/** 语言选项（F5）：语言名称以本族语展示，不随界面语言翻译 */
const LANGUAGE_OPTIONS = [
  { key: 'zh-CN', label: '简体中文' },
  { key: 'en-US', label: 'English' },
]

/** 主题分段选项（F5）：label 走词典，随界面语言切换 */
const THEME_OPTIONS = [
  { key: 'dark', labelKey: 'appearance.themeDark' },
  { key: 'light', labelKey: 'appearance.themeLight' },
  { key: 'system', labelKey: 'appearance.themeSystem' },
]

/**
 * 设置页「外观」板块（OPT-01 自 SettingsPage.vue 按域拆出）：
 * 主题分段、强调色色板（预设 + 自定义取色，实时预览由 useSettingsForm
 * 的 watch 驱动）、卡片尺寸、默认排序方式与三个卡片展示开关。
 * 表单本地副本由 SettingsPage 持有并经 form prop 下发。
 */

defineProps({
  /** 设置表单本地副本（SettingsPage 的 useSettingsForm 产物，reactive 对象） */
  form: { type: Object, required: true },
})
</script>

<template>
  <h3>{{ t('appearance.heading') }}</h3>
  <div class="settings-group">
    <!-- 界面语言（F5 中英双语）：选项名以本族语展示，保存后由 App 监听应用 -->
    <div class="setting-row">
      <div class="setting-info">
        <span class="setting-title">{{ t('appearance.languageTitle') }}</span>
        <span class="setting-desc">{{ t('appearance.languageDesc') }}</span>
      </div>
      <div class="seg-group">
        <button
          v-for="opt in LANGUAGE_OPTIONS"
          :key="opt.key"
          type="button"
          class="seg-btn"
          :class="{ active: form.language === opt.key }"
          @click="form.language = opt.key"
        >
          {{ opt.label }}
        </button>
      </div>
    </div>

    <div class="setting-row">
      <div class="setting-info">
        <span class="setting-title">{{ t('appearance.themeTitle') }}</span>
        <span class="setting-desc">{{ t('appearance.themeDesc') }}</span>
      </div>
      <div class="seg-group">
        <button
          v-for="opt in THEME_OPTIONS"
          :key="opt.key"
          type="button"
          class="seg-btn"
          :class="{ active: form.theme === opt.key }"
          @click="form.theme = opt.key"
        >
          {{ t(opt.labelKey) }}
        </button>
      </div>
    </div>

    <!-- 强调色：预设色板 + 自定义取色（实时预览，保存后持久化） -->
    <div class="setting-row">
      <div class="setting-info">
        <span class="setting-title">{{ t('appearance.accentTitle') }}</span>
        <span class="setting-desc">{{ t('appearance.accentDesc') }}</span>
      </div>
      <div class="accent-group">
        <button
          v-for="a in ACCENT_PRESETS"
          :key="a.key"
          type="button"
          class="accent-swatch"
          :class="{ active: form.accentColor === a.key }"
          :title="enumLabel('accent', a.key, a.label)"
          :aria-label="
            t('appearance.accentAria', {
              label: enumLabel('accent', a.key, a.label),
            })
          "
          :style="{
            background: `linear-gradient(135deg, ${a.dark.accent}, ${a.dark.accent2})`,
          }"
          @click="form.accentColor = a.key"
        ></button>
        <label
          class="accent-swatch accent-custom"
          :class="{ active: CUSTOM_ACCENT_RE.test(form.accentColor) }"
          :title="
            CUSTOM_ACCENT_RE.test(form.accentColor)
              ? t('appearance.accentCustomTitle', { color: form.accentColor })
              : t('appearance.accentCustom')
          "
        >
          <input
            v-model="form.accentColor"
            type="color"
            :aria-label="t('appearance.accentCustomAria')"
          />
        </label>
      </div>
    </div>

    <div class="setting-row">
      <div class="setting-info">
        <span class="setting-title">{{ t('appearance.cardSizeTitle') }}</span>
        <span class="setting-desc">{{ t('appearance.cardSizeDesc') }}</span>
      </div>
      <div class="seg-group">
        <button
          v-for="c in CARD_SIZE_OPTIONS"
          :key="c.key"
          type="button"
          class="seg-btn"
          :class="{ active: form.cardSize === c.key }"
          @click="form.cardSize = c.key"
        >
          {{ enumLabel('cardSize', c.key, c.label) }}
        </button>
      </div>
    </div>

    <div class="setting-row">
      <div class="setting-info">
        <span class="setting-title">{{
          t('appearance.defaultSortTitle')
        }}</span>
        <span class="setting-desc">{{ t('appearance.defaultSortDesc') }}</span>
      </div>
      <div class="seg-group">
        <button
          v-for="s in SORT_OPTIONS"
          :key="s.key"
          type="button"
          class="seg-btn"
          :class="{ active: form.sortBy === s.key }"
          @click="form.sortBy = s.key"
        >
          {{ enumLabel('sort', s.key, s.label) }}
        </button>
      </div>
    </div>

    <label class="setting-row switch-row">
      <div class="setting-info">
        <span class="setting-title">{{ t('appearance.showSizeTitle') }}</span>
        <span class="setting-desc">{{ t('appearance.showSizeDesc') }}</span>
      </div>
      <input v-model="form.showSize" type="checkbox" class="switch" />
    </label>

    <label class="setting-row switch-row">
      <div class="setting-info">
        <span class="setting-title">{{ t('appearance.showMtimeTitle') }}</span>
        <span class="setting-desc">{{ t('appearance.showMtimeDesc') }}</span>
      </div>
      <input v-model="form.showMtime" type="checkbox" class="switch" />
    </label>

    <label class="setting-row switch-row">
      <div class="setting-info">
        <span class="setting-title">{{ t('appearance.showParamsTitle') }}</span>
        <span class="setting-desc">{{ t('appearance.showParamsDesc') }}</span>
      </div>
      <input v-model="form.showParams" type="checkbox" class="switch" />
    </label>
  </div>
</template>

<style scoped>
/* 强调色色板：圆形渐变预览，选中态外发光圈 */
.accent-group {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}

.accent-swatch {
  width: 24px;
  height: 24px;
  border-radius: 50%;
  border: 2px solid transparent;
  cursor: pointer;
  padding: 0;
  transition:
    transform var(--dur-fast) var(--ease-out),
    border-color var(--dur-fast) var(--ease-out),
    box-shadow var(--dur-fast) var(--ease-out);
}

.accent-swatch:hover {
  transform: scale(1.12);
}

.accent-swatch.active {
  border-color: #fff;
  box-shadow:
    0 0 0 2px var(--accent),
    0 0 10px color-mix(in srgb, var(--accent) 50%, transparent);
}

.accent-swatch:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
}

/* 自定义取色：彩虹圆锥渐变示意「任意色」，原生 color input 隐形覆盖触发取色器 */
.accent-custom {
  position: relative;
  display: inline-block;
  background: conic-gradient(#f66, #fc3, #6f6, #3cf, #66f, #f66);
  overflow: hidden;
}

.accent-custom input[type='color'] {
  position: absolute;
  inset: 0;
  opacity: 0;
  cursor: pointer;
}
</style>
