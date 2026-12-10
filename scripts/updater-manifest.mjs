/**
 * @file scripts/updater-manifest.mjs
 * @description 把 latest.json 的平台下载地址改写为稳定的发行下载地址
 *
 * 背景：tauri-action 生成的 latest.json 使用
 *   https://api.github.com/repos/<owner>/<repo>/releases/assets/<id>
 * 作为平台下载地址。该端点对未认证请求按 IP 限流（60 次/小时），
 * 而更新客户端不带任何令牌：重试几次就会收到 403「API rate limit exceeded」，
 * 界面上只能显示「更新包下载失败，请重试」。
 *
 * 发布前改写为资产自身的 browser_download_url：
 *   https://github.com/<owner>/<repo>/releases/download/<tag>/<file>
 * 该地址不经过 REST API，没有同样的限流。
 *
 * 改写与校验都放在这里而不是 YAML 里，便于单元测试；任何无法识别的
 * URL 形式、缺失的资产或残留的 API 地址都会失败（fail closed）。
 */

import fs from 'node:fs'
import process from 'node:process'

/** GitHub REST API 的资产地址（tauri-action 的默认输出） */
const API_ASSET_URL_RE =
  /^https:\/\/api\.github\.com\/repos\/[^/]+\/[^/]+\/releases\/assets\/(\d+)$/

/**
 * 改写清单中的平台下载地址。
 *
 * @param {object} manifest latest.json 内容
 * @param {{ assets: Array<{id:number,name:string,browser_download_url?:string}>, repo: string, tag: string }} options
 * @returns {object} 改写后的清单（不修改入参）
 */
export function rewriteManifestUrls(manifest, { assets, repo, tag }) {
  const assetsById = new Map(assets.map((asset) => [asset.id, asset]))
  const platforms = {}

  for (const [key, entry] of Object.entries(manifest.platforms ?? {})) {
    const match = API_ASSET_URL_RE.exec(entry?.url ?? '')

    if (!match) {
      // 已经是稳定地址（或未知形式）：原样保留，交给 checkManifestUrls 判定。
      platforms[key] = entry
      continue
    }

    const asset = assetsById.get(Number(match[1]))
    if (!asset?.name) {
      throw new Error(
        `latest.json ${key} points at unknown release asset ${match[1]}`,
      )
    }

    // 自己构造稳定下载地址，不依赖 API 返回的 browser_download_url：
    // Draft 阶段的该字段可能不是最终 tag 形式，构造结果则由 repo/tag 决定。
    platforms[key] = {
      ...entry,
      url: `https://github.com/${repo}/releases/download/${tag}/${encodeURIComponent(asset.name)}`,
    }
  }

  return { ...manifest, platforms }
}

/**
 * 校验清单中的平台下载地址都指向本次发行的稳定下载地址。
 *
 * @param {object} manifest latest.json 内容
 * @param {{ assets: Array<{name:string}>, repo: string, tag: string }} options
 * @returns {string[]} 问题列表；空数组表示通过
 */
export function checkManifestUrls(manifest, { assets, repo, tag }) {
  const names = new Set(assets.map((asset) => asset.name))
  const prefix = `https://github.com/${repo}/releases/download/${tag}/`
  const problems = []

  for (const [key, entry] of Object.entries(manifest.platforms ?? {})) {
    const url = entry?.url

    if (typeof url !== 'string' || !url.startsWith(prefix)) {
      problems.push(
        `${key}: url is not a stable release download URL (${String(url)})`,
      )
      continue
    }

    const name = decodeURIComponent(url.slice(prefix.length))
    if (!names.has(name)) {
      problems.push(`${key}: url points at a missing release asset (${name})`)
    }
  }

  return problems
}

// ─────────────────────────────────────────────────────────
//  CLI：node scripts/updater-manifest.mjs <rewrite|check> <latest.json> <assets.json> <owner/repo> <tag>
// ─────────────────────────────────────────────────────────

function fail(message) {
  console.error(`\nERROR: ${message}\n`)
  process.exit(1)
}

function readJson(file) {
  try {
    return JSON.parse(fs.readFileSync(file, 'utf8'))
  } catch (error) {
    fail(`Could not read JSON from ${file}: ${error.message}`)
  }
}

const isCli = process.argv[1]?.endsWith('updater-manifest.mjs')

if (isCli) {
  const [command, manifestPath, assetsPath, repo, tag] = process.argv.slice(2)

  if (
    !['rewrite', 'check'].includes(command) ||
    !manifestPath ||
    !assetsPath ||
    !repo ||
    !tag
  ) {
    console.log(`
Usage:
  node scripts/updater-manifest.mjs rewrite <latest.json> <assets.json> <owner/repo> <tag>
  node scripts/updater-manifest.mjs check   <latest.json> <assets.json> <owner/repo> <tag>
`)
    process.exit(1)
  }

  const assets = readJson(assetsPath)
  let manifest = readJson(manifestPath)

  if (command === 'rewrite') {
    try {
      manifest = rewriteManifestUrls(manifest, { assets, repo, tag })
    } catch (error) {
      fail(error.message)
    }
    fs.writeFileSync(
      manifestPath,
      `${JSON.stringify(manifest, null, 2)}\n`,
      'utf8',
    )
  }

  const problems = checkManifestUrls(manifest, { assets, repo, tag })
  if (problems.length > 0) {
    fail(problems.join('\n'))
  }

  console.log(
    `latest.json download URLs are stable release URLs for ${repo}@${tag}`,
  )
}
