<script setup>
import {
  chooseFolder,
  importModels,
  NSFW_BLUR_OPTIONS,
  revealModel,
  saveSettings,
  state,
} from '../../store/appStore'

/**
 * 设置页「通用」板块（OPT-01 自 SettingsPage.vue 按域拆出）：
 * 模型文件夹打开/更改、外部模型导入（复制/移动入台）、绘画工具目录（F2）、
 * 自动扫描/自动重扫/Civitai 识别三个开关与 NSFW 模糊样式选择。
 * 表单本地副本由 SettingsPage 持有并经 form prop 下发（v-model 直接
 * 写入 reactive 对象，保存编排仍在 SettingsPage.onSave）。
 */

defineProps({
  /** 设置表单本地副本（SettingsPage 的 useSettingsForm 产物，reactive 对象） */
  form: { type: Object, required: true },
})

const emit = defineEmits(['refill'])

/**
 * 选择绘画工具目录（F2）：主进程弹目录对话框并写入引导层设置，
 * 完成后请父组件重填表单（脏检测基线同步，不显示假「未保存」）
 */
async function onChooseToolDir() {
  const dir = await window.api.models.chooseToolDir()
  if (typeof dir !== 'string' || !dir) return
  emit('refill')
}

/** 清除绘画工具目录配置（详情页「发送到工具目录」入口随之隐藏） */
async function onClearToolDir() {
  const ok = await saveSettings({ toolDir: '' })
  if (ok) emit('refill')
}

/** 网络代理模式展示项（O6）：key 与 shared/app-enums.PROXY_MODE_KEYS 同源 */
const PROXY_MODE_OPTIONS = [
  { key: 'system', label: '跟随系统' },
  { key: 'direct', label: '直连' },
  { key: 'manual', label: '手动' },
]

/** 更改模型文件夹（复用全局逻辑：选择后自动重新扫描） */
async function onChangeFolder() {
  await chooseFolder()
}

/** F2：导入外部模型文件（复制/移动入台） */
async function onImportModels(mode) {
  await importModels(mode)
}
</script>

<template>
  <h3>通用</h3>
  <div class="settings-group">
    <div class="setting-row">
      <div class="setting-info">
        <span class="setting-title">模型文件夹</span>
        <span class="setting-desc">{{
          state.folder || '尚未选择模型文件夹'
        }}</span>
      </div>
      <div class="setting-actions">
        <button
          class="btn"
          @click="revealModel(state.folder)"
          :disabled="!state.folder"
        >
          打开
        </button>
        <button
          class="btn btn-primary"
          :disabled="state.scanning"
          @click="onChangeFolder"
        >
          更改文件夹
        </button>
      </div>
    </div>

    <!-- F2 绘画工具目录：详情页「发送到工具目录」的复制目标（机器级设置） -->
    <div class="setting-row">
      <div class="setting-info">
        <span class="setting-title">绘画工具目录</span>
        <span class="setting-desc"
          >WebUI / ComfyUI 的模型目录。详情页「发送到工具目录」把模型与同名
          sidecar（说明/预览图）复制到这里，只复制不移动、同名不覆盖；该配置随系统
          留存，不随模型库迁移</span
        >
        <span class="setting-desc">{{ form.toolDir || '尚未选择' }}</span>
      </div>
      <div class="setting-actions">
        <button class="btn" :disabled="!form.toolDir" @click="onClearToolDir">
          清除
        </button>
        <button class="btn btn-primary" @click="onChooseToolDir">
          选择目录…
        </button>
      </div>
    </div>

    <!-- F2：外部模型导入（原生文件选择 + 目标目录选择） -->
    <div class="setting-row">
      <div class="setting-info">
        <span class="setting-title">导入模型文件</span>
        <span class="setting-desc">
          从本机任意位置选择模型文件，复制或移动入台；同名 sidecar（说明/预览图/
          civitai.info）一并搬运，重名自动追加编号，不覆盖库内文件。导入前
          预检目标磁盘空间，导入中显示全局进度并支持取消，未完成文件自动清理
        </span>
      </div>
      <div class="setting-actions">
        <button
          class="btn"
          :disabled="state.importing || !state.folder"
          @click="onImportModels('copy')"
        >
          {{ state.importing ? '导入中…' : '复制导入' }}
        </button>
        <button
          class="btn"
          :disabled="state.importing || !state.folder"
          @click="onImportModels('move')"
        >
          移动导入
        </button>
      </div>
    </div>

    <label class="setting-row switch-row">
      <div class="setting-info">
        <span class="setting-title">启动时自动扫描</span>
        <span class="setting-desc">打开应用后自动扫描模型文件夹并刷新列表</span>
      </div>
      <input v-model="form.autoScan" type="checkbox" class="switch" />
    </label>

    <label class="setting-row switch-row">
      <div class="setting-info">
        <span class="setting-title">目录变更时自动重扫</span>
        <span class="setting-desc"
          >模型文件夹内容变化（新增/删除/修改文件）后自动重新扫描，关联存储写入不会触发</span
        >
      </div>
      <input v-model="form.autoRescan" type="checkbox" class="switch" />
    </label>

    <label class="setting-row switch-row">
      <div class="setting-info">
        <span class="setting-title">Civitai 在线识别</span>
        <span class="setting-desc"
          >在模型详情页提供 Civitai
          识别（按文件哈希查询）与一键补全空缺信息；仅点击时访问网络，关闭后隐藏相关入口</span
        >
      </div>
      <input v-model="form.civitaiEnabled" type="checkbox" class="switch" />
    </label>

    <!-- O6 网络代理：机器级设置（随系统留存，不随模型库迁移） -->
    <div class="setting-row">
      <div class="setting-info">
        <span class="setting-title">网络代理</span>
        <span class="setting-desc"
          >影响 Civitai 识别、示例图代理与应用内更新下载。跟随系统使用 Windows
          代理设置；直连忽略系统代理；手动可指定本机代理端口（保存后立即生效，
          地址需带协议 http:// / https:// /
          socks5://，格式不合法时保存会被忽略）</span
        >
      </div>
      <div class="proxy-controls">
        <div class="seg-group">
          <button
            v-for="m in PROXY_MODE_OPTIONS"
            :key="m.key"
            type="button"
            class="seg-btn"
            :class="{ active: form.proxyMode === m.key }"
            @click="form.proxyMode = m.key"
          >
            {{ m.label }}
          </button>
        </div>
        <input
          v-if="form.proxyMode === 'manual'"
          v-model="form.proxyUrl"
          class="proxy-input"
          type="text"
          spellcheck="false"
          placeholder="http://127.0.0.1:7890"
          title="支持 http://、https://、socks5:// 地址（含端口）"
        />
      </div>
    </div>

    <!-- NSFW 示例图模糊样式（off/blur/heavy 三档分段选择，替代旧开关） -->
    <div class="setting-row">
      <div class="setting-info">
        <span class="setting-title">NSFW 示例图模糊</span>
        <span class="setting-desc"
          >清单页中被标记 NSFW
          的模型封面与示例图按所选样式模糊展示；关闭后仅显示红色 NSFW
          标记，高码为重度模糊（无法隐约辨认内容），详情页不受影响</span
        >
      </div>
      <div class="seg-group">
        <button
          v-for="m in NSFW_BLUR_OPTIONS"
          :key="m.key"
          type="button"
          class="seg-btn"
          :class="{ active: form.nsfwBlur === m.key }"
          @click="form.nsfwBlur = m.key"
        >
          {{ m.label }}
        </button>
      </div>
    </div>
    <!-- 隐藏 NSFW 模型开关：开启后清单页完全不显示被标记 NSFW 的模型 -->
    <label class="setting-row switch-row">
      <div class="setting-info">
        <span class="setting-title">隐藏 NSFW 模型</span>
        <span class="setting-desc"
          >开启后清单页不显示被标记 NSFW
          的模型（含手动标注），搜索与侧栏筛选均不会命中；关闭后恢复显示</span
        >
      </div>
      <input v-model="form.hideNsfwModels" type="checkbox" class="switch" />
    </label>
  </div>
</template>

<style scoped>
/* 代理控件行：分段选择与地址输入同行（手动档才出现输入框） */
.proxy-controls {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}

.proxy-input {
  width: 200px;
  padding: 6px 10px;
  border: 1px solid var(--glass-border);
  border-radius: var(--radius-md);
  background: color-mix(in srgb, var(--bg) 55%, transparent);
  color: var(--text);
  font-size: var(--font-xs);
  outline: none;
  transition: border-color var(--dur-fast) var(--ease-out);
}

.proxy-input:focus {
  border-color: var(--accent);
}
</style>
