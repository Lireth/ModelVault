import { defineConfig } from 'vitest/config'
import vue from '@vitejs/plugin-vue'

// 单元测试配置（Tauri 迁移后仅覆盖渲染层 store/组件与共享契约层）：
// - 默认运行于 node 环境；组件测试（tests/*.test.js 顶部
//   // @vitest-environment jsdom）依赖 vue 插件编译 SFC 与 jsdom DOM；
// - Tauri API 由各测试按需 vi.mock('@tauri-apps/api/core' / 'event')；
// - 核心业务逻辑（扫描/元数据/备份/文件操作/更新校验等）的测试位于
//   Rust 工作区（cargo test --workspace，含 crates/modelvault-core/tests/acceptance.rs）。
export default defineConfig({
  // 显式锁定项目根目录：根目录 vite.config.mjs（Tauri 渲染层构建）的 root 指向
  // src/renderer，未显式声明测试 root 时会被 Vite 8 / Vitest 5 误合并导致套件初始化失败。
  // 注意：Windows 盘符大小写一致性由 scripts/run-vitest.mjs 统一 cwd 处理。
  root: '.',
  plugins: [vue()],
  test: {
    environment: 'node',
    include: ['tests/**/*.test.js'],
    // O4：不配置 retry（原 retry:1 会把偶发时序缺陷掩盖成「通过」）。
    // 时序类用例（appShortcuts 等）已通过 beforeEach 状态复位与 booting
    // 轮询消除抖动；再出现偶发失败应作为缺陷定位修复，而非靠重试放行。
    retry: 0,
    coverage: {
      // 覆盖率门禁（防退化下限，非质量目标），口径：实测基线下浮 ~10pt，
      // 仅拦截「整块测试被误删或大面积失效」的灾难性退化，不为凑数字补测。
      // 棘轮记录（基线上移时按同一口径随之上调，本注释为单一来源）：
      // - 2026-11-04 测试精简（移除基础设施与外围功能测试 26 个，保留扫描
      //   入库/元数据/筛选搜索/封面/Civitai/备份/多选/虚拟滚动等核心域）后
      //   基线 Stmts 82.01 / Branch 75.64 / Funcs 79.15 / Lines 84.42，
      //   门禁 72/65/69/74；per-file 地板（原 15 组）随精简一并移除。
      // - 2026-11-05 O-1 数据完整性关键路径补测（跨库迁移/标签管理/Civitai
      //   缓存/模型对比/跨库传输浮层/设置页标签面板，+84 用例）后基线上移至
      //   Stmts 85.29 / Branch 78.77 / Funcs 82.89 / Lines 87.81，
      //   门禁随棘轮上调至 75/68/72/77。
      // - 2026-11-27 O3 覆盖率盲区补测（禁用改名链路/右键菜单与清单导出/
      //   跨库总览集成/封面操作链路/JSON 线程回退，+42 用例）后基线上移至
      //   Stmts 89.05 / Branch 81.92 / Funcs 87.15 / Lines 91.67，
      //   门禁随棘轮上调至 79/71/77/81。
      // - 2026-12-18 Tauri 迁移完成清理 Electron 主进程测试后，覆盖率范围
      //   收敛为渲染层 + 共享契约层（65 文件 / 876 用例），基线
      //   Stmts 84.06 / Branch 76.58 / Funcs 81.44 / Lines 86.66；
      //   门禁维持 79/71/77/81（高于基线 -10pt 口径）不放宽。
      // 按全局总量判定（perFile=false）；纯 re-export 门面仍排除（见
      // exclude），避免以 0% 逻辑稀释全局均值（拆分产生的无逻辑聚合门面同理）。
      provider: 'v8',
      reporter: ['text', 'json', 'html'],
      exclude: [
        // 纯 re-export 门面（拆分保持导入路径的聚合入口，无逻辑）：
        // 计入门面只会以 0% 稀释基线，逻辑在子模块中计量
        'src/renderer/src/store/appStore.js',
        'src/renderer/src/store/multiselect.js',
        'src/renderer/src/store/filter.js',
        // 测试脚手架（挂载/IPC 装配助手）：非产品代码，计入分母无意义
        'tests/helpers/**',
      ],
      thresholds: {
        statements: 79,
        branches: 71,
        functions: 77,
        lines: 81,
        perFile: false,
      },
    },
  },
})
