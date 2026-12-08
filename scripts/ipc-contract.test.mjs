/**
 * @file scripts/ipc-contract.test.mjs
 * @description IPC 命令契约：Rust `generate_handler!` 注册的命令必须与前端
 *              `IpcCommands` 声明的命令完全一致。
 *
 * 背景：Tauri 的命令名是字符串，任何一侧改名或漏写都能编译通过，只在运行时
 * 以 "command not found" 失败。这里把 CLAUDE.md 的「IPC 双写」规则变成
 * 可执行的门禁。
 */

import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import process from 'node:process'
import { describe, it, expect } from 'vitest'

const ROOT = process.cwd()

function read(relative) {
  return readFileSync(join(ROOT, relative), 'utf8')
}

/** `commands::photo::photos_list` → `photos_list` */
function rustCommands() {
  const lib = read('src-tauri/src/lib.rs')
  const start = lib.indexOf('generate_handler![')
  expect(start).toBeGreaterThan(-1)
  const block = lib.slice(start)
  const body = block.slice(0, block.indexOf('])'))
  return [...body.matchAll(/commands::\w+::(\w+)/g)].map((m) => m[1]).sort()
}

/** `photos_list: (args…) => …` → `photos_list` */
function tsCommands() {
  const src = read('src/types/commands.ts')
  const start = src.indexOf('export interface IpcCommands')
  expect(start).toBeGreaterThan(-1)
  const body = src.slice(start, src.indexOf('\n}', start))
  return [...body.matchAll(/^\s{2}(\w+):/gm)].map((m) => m[1]).sort()
}

describe('IPC command contract', () => {
  it('registers exactly the commands declared by the frontend', () => {
    const rust = rustCommands()
    expect(rust.length).toBeGreaterThan(30)
    expect(tsCommands()).toEqual(rust)
  })

  it('has no duplicate registrations', () => {
    const rust = rustCommands()
    expect(new Set(rust).size).toBe(rust.length)
  })
})
