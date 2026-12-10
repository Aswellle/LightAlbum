/**
 * @file scripts/updater-manifest.test.mjs
 * @description latest.json 下载地址改写：API 资产地址 → 稳定发行下载地址
 */

import { describe, it, expect } from 'vitest'
import {
  rewriteManifestUrls,
  checkManifestUrls,
} from './updater-manifest.mjs'

const REPO = 'Aswellle/LightAlbum'
const TAG = 'v0.7.3'

const assets = [
  {
    id: 101,
    name: 'LightAlbum_0.7.3_x64-setup.exe',
    browser_download_url:
      'https://github.com/Aswellle/LightAlbum/releases/download/v0.7.3/LightAlbum_0.7.3_x64-setup.exe',
  },
  {
    id: 102,
    name: 'LightAlbum_0.7.3_aarch64.app.tar.gz',
    browser_download_url:
      'https://github.com/Aswellle/LightAlbum/releases/download/v0.7.3/LightAlbum_0.7.3_aarch64.app.tar.gz',
  },
]

const apiManifest = {
  version: '0.7.3',
  notes: 'notes',
  platforms: {
    'windows-x86_64': {
      signature: 'sig',
      url: 'https://api.github.com/repos/Aswellle/LightAlbum/releases/assets/101',
    },
    'darwin-aarch64': {
      signature: 'sig',
      url: 'https://api.github.com/repos/Aswellle/LightAlbum/releases/assets/102',
    },
  },
}

describe('rewriteManifestUrls', () => {
  it('把 API 资产地址改写为 browser_download_url', () => {
    const rewritten = rewriteManifestUrls(apiManifest, {
      assets,
      repo: REPO,
      tag: TAG,
    })

    expect(rewritten.platforms['windows-x86_64'].url).toBe(
      assets[0].browser_download_url,
    )
    expect(rewritten.platforms['darwin-aarch64'].url).toBe(
      assets[1].browser_download_url,
    )
    // 签名与其他字段原样保留
    expect(rewritten.platforms['windows-x86_64'].signature).toBe('sig')
    expect(rewritten.version).toBe('0.7.3')
  })

  it('不修改入参', () => {
    rewriteManifestUrls(apiManifest, { assets, repo: REPO, tag: TAG })

    expect(apiManifest.platforms['windows-x86_64'].url).toContain(
      'api.github.com',
    )
  })

  it('未知资产 ID 时失败', () => {
    const manifest = {
      platforms: {
        'windows-x86_64': {
          signature: 'sig',
          url: 'https://api.github.com/repos/Aswellle/LightAlbum/releases/assets/999',
        },
      },
    }

    expect(() =>
      rewriteManifestUrls(manifest, { assets, repo: REPO, tag: TAG }),
    ).toThrow(/unknown release asset 999/)
  })

  it('已经是稳定地址时原样保留', () => {
    const stable = {
      platforms: {
        'windows-x86_64': {
          signature: 'sig',
          url: assets[0].browser_download_url,
        },
      },
    }

    const rewritten = rewriteManifestUrls(stable, {
      assets,
      repo: REPO,
      tag: TAG,
    })

    expect(rewritten.platforms['windows-x86_64'].url).toBe(
      assets[0].browser_download_url,
    )
  })
})

describe('checkManifestUrls', () => {
  it('改写后的清单通过校验', () => {
    const rewritten = rewriteManifestUrls(apiManifest, {
      assets,
      repo: REPO,
      tag: TAG,
    })

    expect(checkManifestUrls(rewritten, { assets, repo: REPO, tag: TAG })).toEqual(
      [],
    )
  })

  it('残留 API 资产地址时失败', () => {
    const problems = checkManifestUrls(apiManifest, {
      assets,
      repo: REPO,
      tag: TAG,
    })

    expect(problems).toHaveLength(2)
    expect(problems[0]).toMatch(/not a stable release download URL/)
  })

  it('指向不存在的资产时失败', () => {
    const manifest = {
      platforms: {
        'windows-x86_64': {
          signature: 'sig',
          url: 'https://github.com/Aswellle/LightAlbum/releases/download/v0.7.3/missing.exe',
        },
      },
    }

    expect(
      checkManifestUrls(manifest, { assets, repo: REPO, tag: TAG }),
    ).toEqual([expect.stringMatching(/missing release asset/)])
  })

  it('指向其他 tag 的地址时失败', () => {
    const manifest = {
      platforms: {
        'windows-x86_64': {
          signature: 'sig',
          url: 'https://github.com/Aswellle/LightAlbum/releases/download/v0.7.2/LightAlbum_0.7.3_x64-setup.exe',
        },
      },
    }

    expect(
      checkManifestUrls(manifest, { assets, repo: REPO, tag: TAG }),
    ).toHaveLength(1)
  })

  it('非 https 地址时失败', () => {
    const manifest = {
      platforms: {
        'windows-x86_64': { signature: 'sig', url: 'http://example.com/x.exe' },
      },
    }

    expect(
      checkManifestUrls(manifest, { assets, repo: REPO, tag: TAG }),
    ).toHaveLength(1)
  })
})
