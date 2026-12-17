import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { applyProductionCsp } from './scripts/csp.mjs'

/**
 * Tauri 2 渲染层构建配置（与 electron-vite 并存）：
 * - 复用同一份 src/renderer 前端源码与 CSP 构建期改写；
 * - base 使用相对路径，保证 Tauri 生产资源从内嵌资源目录加载；
 * - 产物独立输出到 dist-tauri/renderer，不覆盖 Electron 的 out/ 产物。
 * Electron 的 dev/build 仍由 electron.vite.config.mjs 驱动。
 */
const rootDir = path.dirname(fileURLToPath(import.meta.url))
const rendererRoot = path.resolve(rootDir, 'src/renderer')

const rendererCspPlugin = {
  name: 'modelvault:renderer-csp',
  enforce: 'post',
  transformIndexHtml(html, ctx) {
    return ctx.server ? html : applyProductionCsp(html)
  },
}

export default defineConfig({
  root: rendererRoot,
  base: './',
  plugins: [vue(), rendererCspPlugin],
  server: {
    port: 5173,
    strictPort: true,
    // 渲染层经相对路径引用项目根下的 src/shared，dev 服务器需放行工作区读取
    fs: {
      allow: [rootDir],
    },
  },
  build: {
    outDir: path.resolve(rootDir, 'dist-tauri/renderer'),
    emptyOutDir: true,
    rollupOptions: {
      input: path.resolve(rendererRoot, 'index.html'),
    },
  },
})
