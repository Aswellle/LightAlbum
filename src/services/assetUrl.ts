/**
 * @file src/services/assetUrl.ts
 * @description 图片地址规范化（S-01 之后只做幂等透传）
 *
 * 历史背景：
 *   DB 里曾存着 thumbnail_m 等字段的磁盘绝对路径，前端需要
 *   convertFileSrc() 把它们变成 asset:// URL 才能放进 <img src>。
 *   为了让 asset 协议能读到这些文件，后端不得不把整个图库根目录递归
 *   授权给 asset 协议——于是私密相册的照片文件也能被渲染进程直接读取，
 *   绕过了命令层的 HMAC 令牌校验。
 *
 * 现在：
 *   照片与缩略图改由后端签发 `la-photo://` 资源能力 URL（见
 *   src-tauri/src/photo_asset.rs），URL 里不含任何文件路径，且每次请求
 *   都重新校验会话。因此这里**只做透传**，不再把磁盘路径转成 asset URL。
 *
 * 使用方式：
 *   import { toAssetUrl } from '@/services/assetUrl'
 *   <img src={toAssetUrl(album.coverThumbnail)} />
 *
 * 安全性：
 *   - null/undefined/空字符串 → undefined（不产生无效 URL）
 *   - 完整 URL（la-photo / http / blob / data）→ 原样返回
 *   - 遗留的磁盘路径 → undefined（asset 协议已不再授权图库目录）
 */

/**
 * 将后端返回的图片地址规范化为可直接用于 `<img src>` 的 URL。
 *
 * S-01 之后，照片与缩略图**不再**通过 `asset:` 协议按文件路径访问：
 * 后端返回的已经是绑定 photo_id 的 `la-photo://` 能力 URL。这里只做
 * 幂等透传，**不能**再对任意磁盘路径调用 `convertFileSrc`——那等于把
 * 「渲染进程可以读任意授权路径」的旧模型重新引回来。
 *
 * @param url  后端签发的资源 URL，或 null/undefined
 * @returns    可直接用于 `<img src>` 的 URL，或 undefined（无可用地址时）
 */
export function toAssetUrl(url: string | null | undefined): string | undefined {
  if (!url) return undefined

  // 已经是完整 URL（自定义协议 / http / blob / data）→ 直接透传
  if (
    url.startsWith('http://') ||
    url.startsWith('https://') ||
    url.startsWith('la-photo://') ||
    url.startsWith('blob:') ||
    url.startsWith('data:')
  ) {
    return url
  }

  // 旧数据（数据库里残留的磁盘路径）不再转换为 asset URL：asset 协议
  // 已不再授权图库目录，转换后必然 403。返回 undefined 让调用方显示占位图。
  return undefined
}
