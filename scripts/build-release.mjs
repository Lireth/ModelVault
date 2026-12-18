import { spawnSync } from 'node:child_process'
import crypto from 'node:crypto'
import fs from 'node:fs'
import fsp from 'node:fs/promises'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

/**
 * Tauri 2 正式发布构建脚本：
 * 1. 校验版本号三处一致（package.json / src-tauri/tauri.conf.json /
 *    src-tauri/Cargo.toml），避免产物命名与更新检查漂移；
 * 2. 执行 `tauri build --bundles nsis`（前端构建 + Rust release + NSIS 安装包）；
 * 3. 将独立可执行文件复制为便携版 `dist/{version}/ModelVault-{version}.exe`
 *    （自包含、无需安装、可在任意目录运行；与旧 Electron 便携版命名保持一致，
 *    应用内更新按该资产名查找）；
 * 4. 复制 NSIS 安装包并生成 SHA256 校验和文件。
 *
 * 用法：
 *   node scripts/build-release.mjs [--skip-build] [--no-installer] [-- <额外 tauri build 参数>]
 */

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const argv = process.argv.slice(2)
const skipBuild = argv.includes('--skip-build')
const noInstaller = argv.includes('--no-installer')
const extraIndex = argv.indexOf('--')
const extraArgs = extraIndex >= 0 ? argv.slice(extraIndex + 1) : []

function fail(message) {
  console.error(`[release] ${message}`)
  process.exit(1)
}

async function readVersions() {
  const pkg = JSON.parse(
    await fsp.readFile(path.join(root, 'package.json'), 'utf-8'),
  )
  const conf = JSON.parse(
    await fsp.readFile(
      path.join(root, 'src-tauri', 'tauri.conf.json'),
      'utf-8',
    ),
  )
  const cargo = await fsp.readFile(
    path.join(root, 'src-tauri', 'Cargo.toml'),
    'utf-8',
  )
  const cargoVersion = /^\s*version\s*=\s*"([^"]+)"/m.exec(cargo)?.[1]
  const versions = {
    packageJson: pkg.version,
    tauriConf: conf.version,
    cargoToml: cargoVersion,
  }
  if (
    !versions.packageJson ||
    versions.packageJson !== versions.tauriConf ||
    versions.packageJson !== versions.cargoToml
  ) {
    fail(`版本号不一致: ${JSON.stringify(versions)}`)
  }
  return {
    version: versions.packageJson,
    productName: conf.productName || 'ModelVault',
  }
}

function sha256File(file) {
  return crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex')
}

async function writeChecksum(file) {
  const hash = sha256File(file)
  const checksumFile = `${file}.sha256`
  await fsp.writeFile(
    checksumFile,
    `${hash}  ${path.basename(file)}\n`,
    'ascii',
  )
  return { hash, checksumFile }
}

function findInstaller(version, productName) {
  const dir = path.join(root, 'target', 'release', 'bundle', 'nsis')
  if (!fs.existsSync(dir)) return null
  const candidates = fs
    .readdirSync(dir)
    .filter((name) => name.toLowerCase().endsWith('.exe'))
  const expected = `${productName}_${version}_x64-setup.exe`
  if (candidates.includes(expected)) return path.join(dir, expected)
  const match = candidates.find((name) => name.includes(version))
  return match ? path.join(dir, match) : null
}

async function main() {
  const { version, productName } = await readVersions()
  const outDir = path.join(root, 'dist', version)
  await fsp.rm(outDir, { recursive: true, force: true })
  await fsp.mkdir(outDir, { recursive: true })

  if (!skipBuild) {
    const cli = path.join(
      root,
      'node_modules',
      '@tauri-apps',
      'cli',
      'tauri.js',
    )
    if (!fs.existsSync(cli)) fail(`未找到 Tauri CLI: ${cli}`)
    const args = [cli, 'build']
    if (noInstaller) {
      args.push('--no-bundle')
    } else {
      args.push('--bundles', 'nsis')
    }
    args.push(...extraArgs)
    console.log(`[release] 执行: node ${args.join(' ')}`)
    const result = spawnSync(process.execPath, args, {
      cwd: root,
      stdio: 'inherit',
      env: process.env,
    })
    if (result.status !== 0) fail(`tauri build 失败（exit=${result.status}）`)
  }

  const builtCandidates = [
    path.join(root, 'target', 'release', `${productName}.exe`),
    path.join(root, 'target', 'release', 'modelvault-desktop.exe'),
  ]
  const builtExe = builtCandidates.find((candidate) => fs.existsSync(candidate))
  if (!builtExe) fail(`未找到构建产物（候选：${builtCandidates.join(' / ')}）`)

  const portableName = `${productName}-${version}.exe`
  const portablePath = path.join(outDir, portableName)
  await fsp.copyFile(builtExe, portablePath)
  const portableHash = await writeChecksum(portablePath)
  console.log(
    `[release] 便携版: ${portablePath}（${(fs.statSync(portablePath).size / 1024 / 1024).toFixed(2)} MB）`,
  )
  console.log(`[release] SHA256: ${portableHash.hash}`)

  if (!noInstaller) {
    const installer = findInstaller(version, productName)
    if (!installer) fail(`未找到 NSIS 安装包（target/release/bundle/nsis）`)
    const targetInstaller = path.join(outDir, path.basename(installer))
    await fsp.copyFile(installer, targetInstaller)
    const installerHash = await writeChecksum(targetInstaller)
    console.log(
      `[release] 安装包: ${targetInstaller}（${(fs.statSync(targetInstaller).size / 1024 / 1024).toFixed(2)} MB）`,
    )
    console.log(`[release] SHA256: ${installerHash.hash}`)
  }
}

main().catch((err) => fail(err.message))
