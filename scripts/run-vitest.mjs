/**
 * Vitest 启动包装器（跨 shell 环境兼容）：
 *
 * 问题：Windows 下若 shell 以盘符小写的工作目录（如 d:\...）启动进程，
 * Vite 8 / Vitest 5 的模块 URL 与 vi.mock 解析会按文件系统真实大小写
 * （D:\...）产生不一致，导致所有 vi.mock 注册键与运行时 id 不匹配。
 *
 * 处理：以文件系统真实大小写的工作目录启动本地 Vitest CLI，并透传全部参数
 * 与退出码，保证 npm test / test:coverage 在任意 shell（cmd、PowerShell、
 * Git Bash）下行为一致。
 */
import { spawn } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const projectRoot = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  '..',
)
let realRoot = projectRoot
try {
  realRoot = fs.realpathSync.native(projectRoot)
} catch {
  // 保留解析结果即可
}
// 入口同样使用真实大小写路径，避免 Node 以 config URL 的小写盘符再次引入分裂
const vitestEntry = path.join(realRoot, 'node_modules', 'vitest', 'vitest.mjs')
const args = [vitestEntry, ...process.argv.slice(2)]
const child = spawn(process.execPath, args, {
  cwd: realRoot,
  stdio: 'inherit',
  env: process.env,
})
child.on('error', (err) => {
  console.error(`[vitest] 启动失败: ${err.message}`)
  process.exit(1)
})
child.on('exit', (code, signal) => {
  if (signal) {
    process.kill(process.pid, signal)
    return
  }
  process.exit(code ?? 1)
})
