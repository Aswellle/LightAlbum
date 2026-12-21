/**
 * @file scripts/version-cli.test.mjs
 * @description 版本命令行为测试：默认 patch、Tag 基准、set 不能绕过政策、失败不写文件
 *
 * 用临时 Git 仓库与临时工作目录隔离，不触碰真实仓库、远端或 GitHub。
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { execFileSync, spawnSync } from 'node:child_process'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import process from 'node:process'

// 每个用例都要新建一个 git 仓库（init / config / add / commit / tag 共 6–7 个子进程），
// 再起一个 node 跑 version.mjs，安静的机器上单次就要 1–3 秒。vitest 默认的 5 秒上限
// 在机器有负载时不够用，会把“慢”误报成失败。这里的断言只看命令结果，与耗时无关，
// 所以给一个宽松的上限。
vi.setConfig({ testTimeout: 30_000 })

const REPO_ROOT = process.cwd()
const VERSION_SCRIPT = path.join(REPO_ROOT, 'scripts', 'version.mjs')

/** 临时目录：一个带 Tag 历史的 git 仓库 + 一套四个版本文件 */
function createSandbox({ version = '0.7.1', tags = ['v0.7.1'], policy = null } = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'lightalbum-version-'))

  const git = (...args) =>
    execFileSync('git', args, { cwd: dir, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] })

  git('init', '--quiet', '--initial-branch=main')
  git('config', 'user.email', 'test@example.com')
  git('config', 'user.name', 'Test')

  fs.writeFileSync(
    path.join(dir, 'package.json'),
    `${JSON.stringify({ name: 'lightalbum', version }, null, 2)}\n`,
  )
  fs.mkdirSync(path.join(dir, 'src-tauri'), { recursive: true })
  fs.writeFileSync(
    path.join(dir, 'src-tauri', 'tauri.conf.json'),
    `${JSON.stringify({ version }, null, 2)}\n`,
  )
  fs.writeFileSync(
    path.join(dir, 'src-tauri', 'Cargo.toml'),
    `[package]\nname = "light-album"\nversion = "${version}"\n`,
  )
  fs.writeFileSync(
    path.join(dir, 'src-tauri', 'Cargo.lock'),
    `[[package]]\nname = "light-album"\nversion = "${version}"\n`,
  )
  fs.writeFileSync(
    path.join(dir, 'version-policy.json'),
    `${JSON.stringify(policy ?? { schemaVersion: 1, approvedTransitions: [] }, null, 2)}\n`,
  )

  git('add', '.')
  git('commit', '--quiet', '-m', 'init')

  for (const tag of tags) {
    git('tag', tag)
  }

  return dir
}

function runVersion(dir, ...args) {
  return spawnSync(process.execPath, [VERSION_SCRIPT, ...args], {
    cwd: dir,
    encoding: 'utf8',
  })
}

function readVersionFiles(dir) {
  return {
    packageJson: JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8')).version,
    tauriConfig: JSON.parse(
      fs.readFileSync(path.join(dir, 'src-tauri', 'tauri.conf.json'), 'utf8'),
    ).version,
    cargoToml: fs
      .readFileSync(path.join(dir, 'src-tauri', 'Cargo.toml'), 'utf8')
      .match(/^version = "([^"]+)"/m)[1],
    cargoLock: fs
      .readFileSync(path.join(dir, 'src-tauri', 'Cargo.lock'), 'utf8')
      .match(/^version = "([^"]+)"/m)[1],
  }
}

const sandboxes = []

function sandbox(options) {
  const dir = createSandbox(options)
  sandboxes.push(dir)
  return dir
}

afterEach(() => {
  while (sandboxes.length) {
    const dir = sandboxes.pop()
    fs.rmSync(dir, { recursive: true, force: true })
  }
})

describe('version:bump 默认 patch', () => {
  it('无参数等同于 patch，从最近的 Tag 推导', () => {
    const dir = sandbox({ tags: ['v0.7.1'] })
    const result = runVersion(dir, 'bump')

    expect(result.status).toBe(0)
    expect(readVersionFiles(dir).packageJson).toBe('0.7.2')
  })

  it('0.7.9 -> 0.7.10 按数值递增', () => {
    const dir = sandbox({ version: '0.7.9', tags: ['v0.7.1', 'v0.7.9'] })
    expect(runVersion(dir, 'bump').status).toBe(0)
    expect(readVersionFiles(dir).packageJson).toBe('0.7.10')
  })

  it('已经是候选版本时保持幂等，不重复消耗版本号', () => {
    const dir = sandbox({ version: '0.7.2', tags: ['v0.7.1'] })
    const result = runVersion(dir, 'bump')

    expect(result.status).toBe(0)
    expect(result.stdout).toMatch(/already the current candidate/)
    expect(readVersionFiles(dir).packageJson).toBe('0.7.2')
  })

  it('没有 Tag 历史时 fail closed，不写文件', () => {
    const dir = sandbox({ tags: [] })
    const result = runVersion(dir, 'bump')

    expect(result.status).not.toBe(0)
    expect(result.stderr).toMatch(/No stable release tags/)
    expect(readVersionFiles(dir).packageJson).toBe('0.7.1')
  })
})

describe('version:bump 的跨档限制', () => {
  it('无授权 minor 失败且不写文件', () => {
    const dir = sandbox({ version: '0.7.9', tags: ['v0.7.1', 'v0.7.9'] })
    const result = runVersion(dir, 'bump', 'minor')

    expect(result.status).not.toBe(0)
    expect(result.stderr).toMatch(/authorization/)
    expect(readVersionFiles(dir).packageJson).toBe('0.7.9')
  })

  it('无 stable 授权时 major（0.x -> 1.0.0）失败', () => {
    const dir = sandbox({ version: '0.8.6', tags: ['v0.8.6'] })
    const result = runVersion(dir, 'bump', 'major')

    expect(result.status).not.toBe(0)
    expect(result.stderr).toMatch(/authorization/)
    expect(readVersionFiles(dir).packageJson).toBe('0.8.6')
  })

  it('有 minor 授权时 bump minor 成功', () => {
    const dir = sandbox({
      version: '0.7.9',
      tags: ['v0.7.1', 'v0.7.9'],
      policy: {
        schemaVersion: 1,
        approvedTransitions: [
          {
            fromVersion: '0.7.9',
            toVersion: '0.8.0',
            kind: 'minor',
            milestone: 'Library milestone',
            rationale: 'The library pipeline reaches its planned capability baseline.',
            approvalRef: 'https://github.com/example/LightAlbum/pull/123',
            approvedBy: 'maintainer',
            approvedAt: '2026-12-09',
          },
        ],
      },
    })

    const result = runVersion(dir, 'bump', 'minor')

    expect(result.status).toBe(0)
    expect(readVersionFiles(dir).packageJson).toBe('0.8.0')
  })

  it('有 stable 授权时 bump major 得到 1.0.0', () => {
    const dir = sandbox({
      version: '0.8.6',
      tags: ['v0.8.6'],
      policy: {
        schemaVersion: 1,
        approvedTransitions: [
          {
            fromVersion: '0.8.6',
            toVersion: '1.0.0',
            kind: 'stable',
            milestone: '1.0.0 stable release',
            rationale: 'Core flows, migrations and upgrade paths meet the stability bar.',
            approvalRef: 'https://github.com/example/LightAlbum/pull/456',
            approvedBy: 'maintainer',
            approvedAt: '2026-12-09',
          },
        ],
      },
    })

    const result = runVersion(dir, 'bump', 'major')

    expect(result.status).toBe(0)
    expect(readVersionFiles(dir).packageJson).toBe('1.0.0')
  })
})

describe('version:set 不能绕过政策', () => {
  it('合法 patch 允许', () => {
    const dir = sandbox({ tags: ['v0.7.1'] })
    expect(runVersion(dir, 'set', '0.7.2').status).toBe(0)
    expect(readVersionFiles(dir).packageJson).toBe('0.7.2')
  })

  it('跳号被拒绝，四个文件保持原样', () => {
    const dir = sandbox({ tags: ['v0.7.1'] })
    const result = runVersion(dir, 'set', '0.7.3')

    expect(result.status).not.toBe(0)
    expect(result.stderr).toMatch(/not a legal successor/)

    const files = readVersionFiles(dir)
    expect(files.packageJson).toBe('0.7.1')
    expect(files.tauriConfig).toBe('0.7.1')
    expect(files.cargoToml).toBe('0.7.1')
    expect(files.cargoLock).toBe('0.7.1')
  })

  it('无授权 minor 被拒绝，文件保持原样', () => {
    const dir = sandbox({ tags: ['v0.7.1'] })
    const result = runVersion(dir, 'set', '0.8.0')

    expect(result.status).not.toBe(0)
    expect(result.stderr).toMatch(/authorization/)
    expect(readVersionFiles(dir).packageJson).toBe('0.7.1')
  })

  it('手工改成非法候选版本后，set 成同一个版本也要校验政策', () => {
    const dir = sandbox({ version: '0.8.0', tags: ['v0.7.1'] })
    const result = runVersion(dir, 'set', '0.8.0')

    expect(result.status).not.toBe(0)
    expect(result.stderr).toMatch(/authorization/)
    expect(readVersionFiles(dir).packageJson).toBe('0.8.0')
  })

  it('有精确授权时允许 minor', () => {
    const dir = sandbox({
      tags: ['v0.7.1'],
      policy: {
        schemaVersion: 1,
        approvedTransitions: [
          {
            fromVersion: '0.7.1',
            toVersion: '0.8.0',
            kind: 'minor',
            milestone: 'Library milestone',
            rationale: 'The library pipeline reaches its planned capability baseline.',
            approvalRef: 'https://github.com/example/LightAlbum/pull/123',
            approvedBy: 'maintainer',
            approvedAt: '2026-12-09',
          },
        ],
      },
    })

    expect(runVersion(dir, 'set', '0.8.0').status).toBe(0)
    expect(readVersionFiles(dir).packageJson).toBe('0.8.0')
  })

  it('版本政策文件损坏时 fail closed', () => {
    const dir = sandbox({ tags: ['v0.7.1'] })
    fs.writeFileSync(path.join(dir, 'version-policy.json'), '{ not json')

    const result = runVersion(dir, 'set', '0.7.2')

    expect(result.status).not.toBe(0)
    expect(result.stderr).toMatch(/not valid JSON/)
    expect(readVersionFiles(dir).packageJson).toBe('0.7.1')
  })
})

describe('version:check 不依赖 Tag 历史', () => {
  it('四文件一致时通过，即使仓库没有 Tag', () => {
    const dir = sandbox({ tags: [] })
    const result = runVersion(dir, 'check')

    expect(result.status).toBe(0)
    expect(result.stdout).toMatch(/Version check passed: 0\.7\.1/)
  })

  it('四文件不一致时失败', () => {
    const dir = sandbox({ tags: [] })
    fs.writeFileSync(
      path.join(dir, 'src-tauri', 'tauri.conf.json'),
      `${JSON.stringify({ version: '0.7.2' }, null, 2)}\n`,
    )

    const result = runVersion(dir, 'check')

    expect(result.status).not.toBe(0)
    expect(result.stderr).toMatch(/Version mismatch/)
  })
})

describe('version:policy:check', () => {
  it('合法候选通过并打印基准', () => {
    const dir = sandbox({ version: '0.7.2', tags: ['v0.7.1'] })
    const result = runVersion(dir, 'policy-check')

    expect(result.status).toBe(0)
    expect(result.stdout).toMatch(/0\.7\.1 -> 0\.7\.2 \(patch\)/)
  })

  it('非法候选失败', () => {
    const dir = sandbox({ version: '0.8.0', tags: ['v0.7.1'] })
    const result = runVersion(dir, 'policy-check')

    expect(result.status).not.toBe(0)
    expect(result.stderr).toMatch(/authorization/)
  })
})
