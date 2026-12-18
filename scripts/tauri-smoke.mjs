import { spawn } from 'node:child_process'
import fs from 'node:fs/promises'
import fsSync from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

/**
 * Tauri 2 发布产物启动冒烟运行器（替代 Electron 版 scripts/smoke.mjs）：
 * - 以隔离的 APPDATA/LOCALAPPDATA 启动真实可执行文件，验证应用数据目录仍为
 *   %APPDATA%\modelvault（与旧版一致，不使用 Tauri identifier 目录）；
 * - 渲染层检查由 Rust 侧注入（window.api / 首屏挂载 / 核心 IPC / 图片协议 / fs 服务）；
 * - `--legacy`：预置旧版 Electron 布局数据（全局 settings.json 内嵌库设置 +
 *   `.modelvault/store.json` + `.modelvault/index.json` + 封面图），验证旧数据识别与迁移；
 * - `--relocated`：把 EXE 复制到包含空格与中文的临时目录运行，验证便携版可在任意目录运行，
 *   且不在 EXE 所在目录产生任何文件。
 *
 * 用法：
 *   node scripts/tauri-smoke.mjs [--exe <path>] [--legacy] [--relocated] [--timeout <ms>]
 */

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const pkg = JSON.parse(
  await fs.readFile(path.join(root, 'package.json'), 'utf-8'),
)

function parseArgs(argv) {
  const options = {
    exe: process.env.SMOKE_EXE || '',
    legacy: false,
    relocated: false,
    timeoutMs: 120000,
  }
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]
    if (arg === '--legacy') options.legacy = true
    else if (arg === '--relocated') options.relocated = true
    else if (arg === '--exe') {
      options.exe = argv[i + 1] || ''
      i += 1
    } else if (arg.startsWith('--exe=')) {
      options.exe = arg.slice('--exe='.length)
    } else if (arg === '--timeout') {
      options.timeoutMs = Number(argv[i + 1]) || options.timeoutMs
      i += 1
    } else if (arg.startsWith('--timeout=')) {
      options.timeoutMs =
        Number(arg.slice('--timeout='.length)) || options.timeoutMs
    }
  }
  return options
}

async function exists(target) {
  try {
    await fs.access(target)
    return true
  } catch {
    return false
  }
}

async function resolveExe(options) {
  const candidates = []
  if (options.exe) candidates.push(path.resolve(options.exe))
  candidates.push(
    path.join(root, 'dist', pkg.version, `ModelVault-${pkg.version}.exe`),
    path.join(root, 'target', 'release', 'ModelVault.exe'),
    path.join(root, 'target', 'release', 'modelvault-desktop.exe'),
  )
  for (const candidate of candidates) {
    if (await exists(candidate)) return candidate
  }
  throw new Error(
    `未找到可执行文件（候选：${candidates.join(' 或 ')}），请先执行 npm run tauri:build 或指定 --exe`,
  )
}

const PNG_1X1 = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=',
  'base64',
)

function writeJson(file, value) {
  fsSync.mkdirSync(path.dirname(file), { recursive: true })
  fsSync.writeFileSync(file, JSON.stringify(value, null, 2), 'utf-8')
}

/** 构造旧版 Electron 用户数据布局（验证已有用户数据识别与迁移）。 */
async function prepareLegacyFixture(tempRoot) {
  const appdata = path.join(tempRoot, 'appdata')
  const userData = path.join(appdata, 'modelvault')
  const library = path.join(tempRoot, '模型库 旧版')
  const dataDir = path.join(library, '.modelvault')
  await fs.mkdir(path.join(library, 'LoRA'), { recursive: true })
  await fs.mkdir(dataDir, { recursive: true })
  await fs.mkdir(userData, { recursive: true })

  const modelFile = path.join(library, 'LoRA', 'hero.safetensors')
  const coverFile = path.join(library, 'LoRA', 'hero.png')
  await fs.writeFile(modelFile, Buffer.alloc(64, 0))
  await fs.writeFile(coverFile, PNG_1X1)

  // 旧版全局设置：引导字段与库字段混存于 settings.json
  writeJson(path.join(userData, 'settings.json'), {
    modelsFolder: library,
    modelsFolders: [library],
    theme: 'light',
    cardSize: 'large',
    viewMode: 'list',
    autoBackup: false,
    autoCheckUpdate: false,
    proxyMode: 'direct',
    proxyUrl: '',
    toolDir: '',
  })
  writeJson(path.join(userData, 'window-state.json'), {
    x: 120,
    y: 80,
    width: 1280,
    height: 760,
    maximized: false,
  })
  writeJson(path.join(dataDir, 'store.json'), {
    version: 1,
    journalSeq: 0,
    models: {
      'LoRA/hero.safetensors': {
        alias: 'Legacy Hero',
        favorite: true,
        rating: 5,
        tags: ['legacy'],
        cover: 'LoRA/hero.png',
        note: 'legacy note',
      },
    },
  })
  const encodedCover = encodeURIComponent(coverFile)
  writeJson(path.join(dataDir, 'index.json'), {
    version: 1,
    root: library,
    savedAt: Date.now(),
    durationMs: 12,
    journalThrough: '',
    models: [
      {
        id: modelFile,
        name: 'hero',
        type: 'lora',
        ext: '.safetensors',
        size: 64,
        mtime: Date.now(),
        relPath: 'LoRA\\hero.safetensors',
        relDir: 'LoRA',
        subCategory: '',
        baseModel: '',
        cover: 'LoRA/hero.png',
        coverUrl: `http://mvimg.localhost/local/${encodedCover}`,
        covers: [
          {
            rel: 'LoRA/hero.png',
            path: coverFile,
            url: `http://mvimg.localhost/local/${encodedCover}`,
            thumbUrl: '',
          },
        ],
        suspect: false,
        favorite: false,
        rating: 0,
        tags: [],
      },
    ],
  })
  return { appdata, userData, library }
}

async function listDir(dir) {
  try {
    const entries = await fs.readdir(dir)
    return entries.sort()
  } catch {
    return []
  }
}

async function runSmoke(options) {
  const exeSource = await resolveExe(options)
  const tempRoot = await fs.mkdtemp(path.join(os.tmpdir(), 'modelvault-smoke-'))
  const checks = []
  const add = (name, ok, detail = '') => {
    checks.push({ name, ok: Boolean(ok), detail: String(detail).slice(0, 400) })
  }
  let exitCode
  try {
    let exePath = exeSource
    let exeDir = path.dirname(exeSource)
    if (options.relocated) {
      const relocatedDir = path.join(tempRoot, '便携 测试 目录')
      await fs.mkdir(relocatedDir, { recursive: true })
      exePath = path.join(relocatedDir, path.basename(exeSource))
      await fs.copyFile(exeSource, exePath)
      exeDir = relocatedDir
    }
    const beforeExeDir = await listDir(exeDir)

    const appdata = path.join(tempRoot, 'appdata')
    const localappdata = path.join(tempRoot, 'localappdata')
    await fs.mkdir(appdata, { recursive: true })
    await fs.mkdir(localappdata, { recursive: true })

    let fixture = null
    if (options.legacy) {
      fixture = await prepareLegacyFixture(tempRoot)
    }
    const resultPath = path.join(tempRoot, 'result.json')
    const env = {
      ...process.env,
      APPDATA: fixture ? fixture.appdata : appdata,
      LOCALAPPDATA: localappdata,
      MODELVAULT_SMOKE: '1',
      MODELVAULT_SMOKE_RESULT: resultPath,
      MODELVAULT_SMOKE_LEGACY: options.legacy ? '1' : '0',
      MODELVAULT_SMOKE_EXPECT_ROOT: fixture ? fixture.library : '',
      MODELVAULT_SMOKE_EXPECT_THEME: fixture ? 'light' : '',
    }
    // 隔离默认用户数据目录，避免与真实 %APPDATA%\modelvault 互相影响
    delete env.MODELVAULT_SMOKE_USER_DATA
    delete env.MODELVAULT_USER_DATA

    const label = `${options.legacy ? '[旧版数据] ' : '[首次启动] '}${exePath}`
    console.log(`[smoke] 启动目标: ${label}`)
    const child = spawn(exePath, [], {
      cwd: exeDir,
      env,
      stdio: ['ignore', 'pipe', 'pipe'],
      windowsHide: true,
    })
    let stdout = ''
    let stderr = ''
    child.stdout?.on('data', (chunk) => {
      stdout += chunk.toString()
    })
    child.stderr?.on('data', (chunk) => {
      stderr += chunk.toString()
    })
    const startedAt = Date.now()
    let timedOut = false
    const timer = setTimeout(() => {
      timedOut = true
      child.kill('SIGKILL')
    }, options.timeoutMs)
    exitCode = await new Promise((resolve) => {
      child.once('error', (err) => {
        stderr += `\n启动失败: ${err.message}`
        resolve(-1)
      })
      child.once('close', (code) => resolve(code ?? -1))
    })
    clearTimeout(timer)
    const elapsedMs = Date.now() - startedAt
    add('smoke_elapsed_ms', elapsedMs > 0, `${elapsedMs}ms`)
    if (timedOut) {
      add('process_timeout', false, `${options.timeoutMs}ms 未退出`)
    }

    // 便携版不得在 EXE 所在目录产生任何文件
    const afterExeDir = await listDir(exeDir)
    add(
      'portable_no_side_files',
      JSON.stringify(beforeExeDir) === JSON.stringify(afterExeDir),
      `before=${beforeExeDir.join(',')} after=${afterExeDir.join(',')}`,
    )

    let result = null
    if (await exists(resultPath)) {
      result = JSON.parse(await fs.readFile(resultPath, 'utf-8'))
    }
    if (!result) {
      add('result_written', false, `未生成检查结果（exit=${exitCode}）`)
      if (stdout.trim()) console.log(stdout.trim().slice(-4000))
      if (stderr.trim()) console.error(stderr.trim().slice(-4000))
    } else {
      for (const check of result.checks || []) {
        add(check.name, check.ok, check.detail)
      }
      add('process_exit_zero', exitCode === 0, `exit=${exitCode}`)
      add('result_ok', result.ok === true, result.error || '')
    }

    const effectiveAppdata = fixture ? fixture.appdata : appdata
    const userData = path.join(effectiveAppdata, 'modelvault')
    add(
      'data_dir_is_appdata_modelvault',
      await exists(path.join(userData, 'logs')),
      userData,
    )
    add(
      'no_tauri_identifier_data_dir',
      !(await exists(path.join(effectiveAppdata, 'com.modelvault.app'))),
      path.join(effectiveAppdata, 'com.modelvault.app'),
    )

    if (options.legacy && fixture) {
      const libSettingsPath = path.join(
        fixture.library,
        '.modelvault',
        'settings.json',
      )
      const libSettings = JSON.parse(
        await fs.readFile(libSettingsPath, 'utf-8').catch(() => '{}'),
      )
      add(
        'legacy_library_settings_migrated',
        libSettings.theme === 'light' &&
          libSettings.cardSize === 'large' &&
          libSettings.viewMode === 'list',
        JSON.stringify({
          theme: libSettings.theme,
          cardSize: libSettings.cardSize,
        }),
      )
      const bootstrap = JSON.parse(
        await fs
          .readFile(path.join(userData, 'settings.json'), 'utf-8')
          .catch(() => '{}'),
      )
      add(
        'legacy_bootstrap_settings_slimmed',
        bootstrap.modelsFolder === fixture.library &&
          bootstrap.theme === undefined,
        JSON.stringify(bootstrap),
      )
      const storeText = await fs
        .readFile(
          path.join(fixture.library, '.modelvault', 'store.json'),
          'utf-8',
        )
        .catch(() => '')
      add(
        'legacy_store_preserved',
        storeText.includes('Legacy Hero') &&
          !(await exists(
            path.join(fixture.library, '.modelvault', `store.json.bak-1`),
          )),
        'store.json 保持完整',
      )
    } else {
      const settingsPath = path.join(userData, 'settings.json')
      add(
        'fresh_settings_file_created',
        await exists(settingsPath),
        settingsPath,
      )
      const written = await fs
        .readFile(path.join(userData, 'smoke-write.txt'), 'utf-8')
        .catch(() => '')
      add('fresh_fs_write_persisted', written === 'ok', written)
    }
  } finally {
    await fs.rm(tempRoot, { recursive: true, force: true }).catch(() => {})
  }

  console.log('[smoke] 检查结果:')
  for (const check of checks) {
    console.log(
      `  ${check.ok ? 'PASS' : 'FAIL'}  ${check.name}${check.detail ? `  (${check.detail})` : ''}`,
    )
  }
  const failed = checks.filter((check) => !check.ok)
  if (failed.length > 0) {
    console.error(`[smoke] 失败：${failed.length} 项未通过`)
    process.exit(1)
  }
  console.log(`[smoke] 通过（${checks.length} 项检查，退出码 ${exitCode}）`)
}

runSmoke(parseArgs(process.argv.slice(2))).catch((err) => {
  console.error(`[smoke] ${err.message}`)
  process.exit(1)
})
