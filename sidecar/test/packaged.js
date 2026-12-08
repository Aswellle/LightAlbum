#!/usr/bin/env node
/**
 * @file sidecar/test/packaged.js
 * @description E-02：验证**打包后的** sharp-worker 二进制能真正运行。
 *
 * smoke.js 用 `node index.js` 跑源码入口——它证明 JS 逻辑对，但完全没有
 * 覆盖用户实际拿到的东西：`src-tauri/binaries/sharp-worker-<triple>[.exe]`
 * 这个由 pkg 打出来的独立可执行文件。pkg 内嵌 Node 运行时、把 sharp 的
 * .node 原生模块留在外面，任何一处路径或 ABI 不对，源码测试都不会发现。
 *
 * 本脚本：
 *   1. 按当前平台推导二进制的文件名（Windows .exe / macOS 无扩展名 / Linux ELF）；
 *   2. 通过真实 stdin/stdout JSON-Lines 协议发 ping；
 *   3. 生成缩略图并校验输出文件确实是有效图片、尺寸正确；
 *   4. 读取元数据；
 *   5. 关闭 stdin，确认进程干净退出。
 *
 * 找不到二进制时**失败**而不是跳过：CI 里打包产物是构建出来的，
 * 跳过等于把「打包坏了」伪装成通过。
 *
 * 用法：
 *   node test/packaged.js                 # 自动推导当前平台
 *   node test/packaged.js --triple x86_64-unknown-linux-gnu
 */

const fs = require('fs')
const os = require('os')
const path = require('path')
const { spawn } = require('child_process')
const readline = require('readline')

const ROOT = path.resolve(__dirname, '..', '..')
const BIN_DIR = path.join(ROOT, 'src-tauri', 'binaries')

const args = process.argv.slice(2)
const tripleArg = args.indexOf('--triple') >= 0 ? args[args.indexOf('--triple') + 1] : null

/** 当前平台对应的 Tauri target triple。 */
function currentTriple() {
  if (tripleArg) return tripleArg
  const platform = process.platform
  const arch = process.arch
  if (platform === 'win32') return 'x86_64-pc-windows-msvc'
  if (platform === 'darwin') {
    return arch === 'arm64' ? 'aarch64-apple-darwin' : 'x86_64-apple-darwin'
  }
  return arch === 'arm64' ? 'aarch64-unknown-linux-gnu' : 'x86_64-unknown-linux-gnu'
}

function binaryPath() {
  const triple = currentTriple()
  const ext = process.platform === 'win32' ? '.exe' : ''
  return path.join(BIN_DIR, `sharp-worker-${triple}${ext}`)
}

let passed = 0
let failed = 0

function pass(name, detail) {
  passed++
  console.log(`  ✅  ${name}${detail ? ` — ${detail}` : ''}`)
}

function fail(name, detail) {
  failed++
  console.error(`  ❌  ${name}${detail ? ` — ${detail}` : ''}`)
}

/** 极简的 JSON-Lines 客户端，与 index.js 的协议一致。 */
class Client {
  constructor(proc) {
    this.proc = proc
    this.pending = []
    this.rl = readline.createInterface({ input: proc.stdout, terminal: false })
    this.rl.on('line', (line) => {
      const [resolve] = this.pending.shift() || []
      if (!resolve) return
      try {
        resolve(JSON.parse(line.trim()))
      } catch {
        resolve({ ok: false, error: `Invalid JSON: ${line.slice(0, 120)}` })
      }
    })
  }

  send(req) {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        reject(new Error(`timeout waiting for reply to ${req.cmd}`))
      }, 30_000)
      this.pending.push([(v) => { clearTimeout(timer); resolve(v) }])
      this.proc.stdin.write(`${JSON.stringify(req)}\n`)
    })
  }

  close() {
    this.proc.stdin.end()
    return new Promise((resolve) => this.proc.on('close', resolve))
  }
}

function spawnBinary(bin) {
  const proc = spawn(bin, [], {
    stdio: ['pipe', 'pipe', 'pipe'],
    env: { ...process.env, SIDECAR_LOG: 'error' },
  })
  // stderr 是日志，不是协议；读掉它避免管道缓冲写满导致子进程阻塞。
  proc.stderr.resume()
  return new Client(proc)
}

async function main() {
  console.log('\n📦  Packaged sharp-worker verification\n')

  const bin = binaryPath()
  console.log(`  platform: ${process.platform}/${process.arch}`)
  console.log(`  binary:   ${bin}`)

  if (!fs.existsSync(bin)) {
    fail('packaged binary exists', `${bin} not found — run sidecar/scripts/bundle.js first`)
    summarize()
    return
  }

  const stat = fs.statSync(bin)
  if (stat.size < 1_000_000) {
    // 占位文件（CI 里为了 cargo build 创建的 touch 产物）不是真二进制。
    fail('packaged binary is a real build', `only ${stat.size} bytes — looks like a placeholder`)
    summarize()
    return
  }
  pass('packaged binary exists', `${(stat.size / 1024 / 1024).toFixed(1)} MB`)

  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'la-packaged-'))
  const client = spawnBinary(bin)

  try {
    // ── 1. ping：证明进程启动、协议可用 ──
    {
      const r = await client.send({ cmd: 'ping', reqId: 'pkg-ping' })
      if (r.ok && r.pid > 0 && r.reqId === 'pkg-ping') {
        pass('ping over stdin/stdout', `pid=${r.pid} node=${r.version ?? 'n/a'}`)
      } else {
        fail('ping over stdin/stdout', JSON.stringify(r))
      }
    }

    // ── 2. 缩略图：证明 sharp 原生模块在打包环境里可加载 ──
    // 这是 pkg 打包最容易坏的地方：.node 与 libvips 不在包内，路径靠
    // bundle.js 复制到 binaries/sharp/。源码入口测试覆盖不到。
    const fixture = path.join(__dirname, 'fixtures', 'sample.jpg')
    if (!fs.existsSync(fixture)) {
      fail('fixture available', `${fixture} missing`)
    } else {
      const out = path.join(tmp, 'pkg.s.webp')
      const r = await client.send({
        cmd: 'thumbnail',
        input: fixture,
        sizes: [200],
        outputs: [out],
        quality: 80,
      })
      // 只断言「文件存在且非空」不够：pkg 打包坏掉时 sharp 可能写出
      // 一张 0×0 的损坏图，字节数仍然大于 0。这里用 sharp 重新读一遍，
      // 校验格式、尺寸与通道数——和 smoke.js 的 export 用例同样的强度。
      if (!r.ok || !fs.existsSync(out)) {
        fail('thumbnail from packaged binary', JSON.stringify(r))
      } else {
        try {
          const meta = await require('sharp')(out).metadata()
          const ok =
            meta.format === 'webp' && meta.width === 200 && meta.height === 200
          if (ok) {
            pass(
              'thumbnail from packaged binary',
              `${meta.format} ${meta.width}×${meta.height} ${fs.statSync(out).size} B`,
            )
          } else {
            fail(
              'thumbnail from packaged binary',
              `unexpected output: ${meta.format} ${meta.width}×${meta.height}`,
            )
          }
        } catch (e) {
          fail('thumbnail from packaged binary', `not a valid image: ${e.message}`)
        }
      }
    }

    // ── 3. metadata：证明能解码并返回正确尺寸 ──
    {
      const r = await client.send({ cmd: 'metadata', input: fixture })
      if (r.ok && r.width === 800 && r.height === 600) {
        pass('metadata', `${r.width}×${r.height} ${r.format}`)
      } else {
        fail('metadata', JSON.stringify(r))
      }
    }

    // ── 4. 异常入参必须返回错误而不是崩溃 ──
    {
      const r = await client.send({
        cmd: 'thumbnail',
        input: path.join(tmp, 'does-not-exist.jpg'),
        sizes: [200],
        outputs: [path.join(tmp, 'never.webp')],
      })
      if (!r.ok && typeof r.error === 'string') {
        pass('missing input returns an error')
      } else {
        fail('missing input returns an error', JSON.stringify(r))
      }
    }

    // ── 5. 关闭：stdin EOF 后进程应自行退出 ──
    {
      const code = await client.close()
      if (code === 0) {
        pass('clean exit on stdin close')
      } else {
        fail('clean exit on stdin close', `exit code ${code}`)
      }
    }
  } finally {
    // Windows 上 sharp 的文件句柄可能还没释放，立即删除会 EBUSY。
    // 清理失败不影响测试结论，忽略即可（系统临时目录会被回收）。
    try {
      fs.rmSync(tmp, { recursive: true, force: true })
    } catch {
      /* ignore */
    }
  }

  summarize()
}

function summarize() {
  console.log(`\n  ${passed} passed, ${failed} failed\n`)
  if (failed > 0) process.exit(1)
}

main().catch((e) => {
  console.error(`\n❌  ${e.stack ?? e}\n`)
  process.exit(1)
})
