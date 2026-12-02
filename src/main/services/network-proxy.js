import { session } from 'electron'
import logger from '../logger'
import { PROXY_MODE_KEYS } from '../../shared/app-enums'
import { errorMessage } from '../../shared/error-text'

/**
 * 网络代理应用（O6，机器级设置）：
 *
 * 把引导层设置（proxyMode / proxyUrl）落到默认 session，覆盖主进程全部
 * 网络栈——Civitai 识别与示例图导入（net.fetch）、civimg:// 远程图片/视频
 * 代理、应用内检查更新与安装包下载都走 defaultSession，因此单点注入即可
 * 全域生效，各联网服务无需各自处理代理。
 *
 * 语义与 Electron session.setProxy 对齐：
 * - system：跟随系统代理（默认，也是未配置时的既有行为）；
 * - direct：显式直连，绕过系统代理；
 * - manual：固定代理服务器（http/https/socks5 地址），本地地址直连
 *   （<local> 绕过规则，避免本机流量绕代理）。
 *
 * 幂等：设置保存会频繁触发，相同配置重复 setProxy 会打断在途连接，
 * 因此以配置签名去重；应用失败只告警并保留原有网络配置（不阻断设置保存）。
 */

/** 已应用的配置签名（'' 表示尚未应用） */
let appliedKey = ''

/**
 * 重置已应用签名（仅供单元测试使用；生产代码严禁调用）
 */
export function resetNetworkProxyForTests() {
  appliedKey = ''
}

/**
 * 解析生效的代理模式：manual 但地址为空时回退 system——避免把「无规则的
 * 固定代理」交给 Chromium（该形态下请求会全部失败且难以归因）。
 * @param {{proxyMode?: any, proxyUrl?: any}} settings 应用设置
 * @returns {{mode: 'system'|'direct'|'manual', proxyUrl: string}}
 */
function resolveProxy(settings) {
  const mode = PROXY_MODE_KEYS.has(settings?.proxyMode)
    ? settings.proxyMode
    : 'system'
  const proxyUrl =
    typeof settings?.proxyUrl === 'string' ? settings.proxyUrl.trim() : ''
  if (mode === 'manual' && !proxyUrl) return { mode: 'system', proxyUrl: '' }
  return { mode, proxyUrl }
}

/**
 * 应用网络代理到默认 session（应用启动与设置保存时调用）。
 * @param {{proxyMode?: any, proxyUrl?: any}} settings 应用设置
 * @returns {Promise<'system'|'direct'|'manual'>} 实际生效的模式
 */
export async function applyNetworkProxy(settings) {
  const { mode, proxyUrl } = resolveProxy(settings)
  const key = mode === 'manual' ? `manual|${proxyUrl}` : mode
  if (key === appliedKey) return mode

  /** @type {import('electron').ProxyConfig} */
  let config
  if (mode === 'manual') {
    config = {
      mode: 'fixed_servers',
      proxyRules: proxyUrl,
      proxyBypassRules: '<local>',
    }
  } else if (mode === 'direct') {
    config = { mode: 'direct' }
  } else {
    config = { mode: 'system' }
  }

  try {
    await session.defaultSession.setProxy(config)
    appliedKey = key
    logger.info(
      mode === 'manual'
        ? `网络代理已应用: manual（${proxyUrl}）`
        : `网络代理已应用: ${mode}`,
    )
  } catch (err) {
    // 保持原网络配置：用户可改回「跟随系统」或修正地址后再次保存
    logger.warn(`网络代理应用失败（已保留原有网络配置）: ${errorMessage(err)}`)
  }
  return mode
}
