'use strict';
// sidecar/test/smoke.js
//
// Smoke Test — 验证 sidecar 所有命令的基本功能
//
// 运行方式：
//   node test/smoke.js [--verbose]
//
// 需要准备测试图片：
//   test/fixtures/sample.jpg   — 任意 JPEG（必需，由脚本自动生成）
//   test/fixtures/sample.heic  — 可选，测试 HEIC 路径（无则跳过）
//     来源：https://github.com/strukturag/libheif/blob/master/examples/example.heic
//     许可 LGPL-3.0，不随仓库分发；本地验证时手动复制到 fixtures/。
//
// 测试项目：
//   1. ping              — 进程存活
//   2. memory            — 内存查询
//   3. thumbnail (jpeg)  — 生成 200+600px 缩略图
//   4. metadata          — 读取宽高方向
//   5. decode            — base64 模式解码
//   6. decode (file)     — 文件模式解码
//   7. batch_thumbnail   — 批量生成（3 张相同图片）
//   8. export (jpeg)     — maxDim 等比缩放导出
//   9. export (png)      — 原尺寸无损导出
//  10. export (jpeg 原尺寸)
//  11. export 异常入参     — 应返回 ok:false
//  12. export (HEIC)     — 可选，有 test/fixtures/sample.heic 才跑
//  13. unknown cmd       — 应返回 ok:false
//  14. 不存在的文件       — 应返回 ok:false
//  15. shutdown          — 优雅退出

const { spawn } = require('child_process');
const readline  = require('readline');
const path      = require('path');
const fs        = require('fs');
const os        = require('os');

const VERBOSE    = process.argv.includes('--verbose');
const FIXTURE_DIR = path.join(__dirname, 'fixtures');
const TMP_DIR    = fs.mkdtempSync(path.join(os.tmpdir(), 'sidecar-smoke-'));

// ─────────────────────────────────────────────────────────
//  测试工具
// ─────────────────────────────────────────────────────────

let passed = 0;
let failed = 0;

function pass(name) {
  passed++;
  console.log(`  ✅  ${name}`);
}

function fail(name, reason) {
  failed++;
  console.log(`  ❌  ${name}: ${reason}`);
}

function log(...args) {
  if (VERBOSE) console.log('  →', ...args);
}

// ─────────────────────────────────────────────────────────
//  生成测试 JPEG（不依赖外部文件）
//  使用 Sharp 生成一张 800×600 的渐变图
// ─────────────────────────────────────────────────────────

async function createFixtures() {
  const sharp = require('sharp');
  if (!fs.existsSync(FIXTURE_DIR)) fs.mkdirSync(FIXTURE_DIR, { recursive: true });

  const sample = path.join(FIXTURE_DIR, 'sample.jpg');
  if (!fs.existsSync(sample)) {
    // 生成 800×600 纯色 JPEG
    await sharp({
      create: {
        width:      800,
        height:     600,
        channels:   3,
        background: { r: 100, g: 149, b: 237 },
      },
    })
      .jpeg({ quality: 85 })
      .toFile(sample);
    console.log('  📸  Created fixture: sample.jpg (800×600)');
  }
  return { sample };
}

// ─────────────────────────────────────────────────────────
//  Sidecar 进程包装（简单的 stdin/stdout IPC）
// ─────────────────────────────────────────────────────────

class SidecarClient {
  constructor(proc) {
    this._proc     = proc;
    this._pending  = [];   // [resolve, reject] 队列
    this._rl       = readline.createInterface({ input: proc.stdout, terminal: false });

    this._rl.on('line', (line) => {
      const [resolve] = this._pending.shift() || [];
      if (resolve) {
        try {
          resolve(JSON.parse(line.trim()));
        } catch (e) {
          resolve({ ok: false, error: `Invalid JSON: ${line}` });
        }
      }
    });

    this._proc.stderr.on('data', (d) => {
      if (VERBOSE) process.stdout.write(`  [stderr] ${d}`);
    });
  }

  send(req) {
    return this.sendRaw(JSON.stringify(req));
  }

  sendRaw(rawLine) {
    return new Promise((resolve, reject) => {
      this._pending.push([resolve, reject]);
      this._proc.stdin.write(rawLine + '\n');
    });
  }

  close() {
    this._proc.stdin.end();
    return new Promise((resolve) => this._proc.on('close', resolve));
  }

  // 默认用 node 直接跑源码。设了 SIDECAR_BIN 就跑那个打包好的可执行文件：同一套
  // 用例既验证源码，也验证打包产物。打包后的进程要从磁盘上的 NODE_PATH 加载原生库
  // （Rust 侧启动它时就是这么做的），所以 SIDECAR_NODE_MODULES 也一起传给子进程。
  // 这个变量只给子进程：测试进程自己还要从 sidecar/node_modules 里 require('sharp')。
  static spawn() {
    const packaged = process.env.SIDECAR_BIN;
    const command = packaged ? [packaged] : [process.execPath, path.join(__dirname, '../index.js')];
    const env = { ...process.env, SIDECAR_LOG: VERBOSE ? 'debug' : 'error' };
    if (packaged && process.env.SIDECAR_NODE_MODULES) {
      env.NODE_PATH = process.env.SIDECAR_NODE_MODULES;
    }
    const proc = spawn(command[0], command.slice(1), {
      stdio: ['pipe', 'pipe', 'pipe'],
      env,
    });
    return new SidecarClient(proc);
  }
}

// ─────────────────────────────────────────────────────────
//  测试用例
// ─────────────────────────────────────────────────────────

async function runTests() {
  console.log('\n🧪  Sharp Sidecar Smoke Test\n');

  // 依赖检查
  let sharp;
  try {
    sharp = require('sharp');
  } catch (e) {
    console.error('❌  sharp not installed. Run: npm install');
    process.exit(1);
  }

  // 生成测试文件
  const { sample } = await createFixtures();

  const client = SidecarClient.spawn();

  // ── 1. ping ──────────────────────────────────────────
  {
    const r = await client.send({ cmd: 'ping', reqId: 'test-ping' });
    log('ping', r);
    if (r.ok && r.pid > 0 && r.reqId === 'test-ping') {
      pass('ping');
    } else {
      fail('ping', JSON.stringify(r));
    }
  }

  // ── 2. memory ────────────────────────────────────────
  {
    const r = await client.send({ cmd: 'memory' });
    log('memory', r);
    if (r.ok && typeof r.rssMB === 'number') {
      pass(`memory (${r.rssMB}MB RSS)`);
    } else {
      fail('memory', JSON.stringify(r));
    }
  }

  // ── 3. thumbnail ─────────────────────────────────────
  {
    const outS = path.join(TMP_DIR, 'smoke.s.webp');
    const outM = path.join(TMP_DIR, 'smoke.m.webp');
    const r = await client.send({
      cmd:     'thumbnail',
      input:   sample,
      sizes:   [200, 600],
      outputs: [outS, outM],
      quality: 80,
    });
    log('thumbnail', r);
    const leftovers = fs.readdirSync(TMP_DIR).filter((f) => f.endsWith('.tmp'));
    if (r.ok && fs.existsSync(outS) && fs.existsSync(outM) && leftovers.length === 0) {
      const sSize = fs.statSync(outS).size;
      const mSize = fs.statSync(outM).size;
      pass(`thumbnail (s=${sSize}B, m=${mSize}B)`);
    } else {
      fail('thumbnail', JSON.stringify({ r, leftovers }));
    }
  }

  // ── 4. metadata ──────────────────────────────────────
  {
    const r = await client.send({ cmd: 'metadata', input: sample });
    log('metadata', r);
    if (r.ok && r.width === 800 && r.height === 600) {
      pass(`metadata (${r.width}×${r.height} ${r.format})`);
    } else {
      fail('metadata', JSON.stringify(r));
    }
  }

  // ── 5. metadata (full) ───────────────────────────────
  {
    const r = await client.send({ cmd: 'metadata', input: sample, full: true });
    log('metadata-full', r);
    if (r.ok && 'channels' in r) {
      pass('metadata full mode');
    } else {
      fail('metadata full', JSON.stringify(r));
    }
  }

  // ── 6. decode (base64) ───────────────────────────────
  {
    const r = await client.send({ cmd: 'decode', input: sample, format: 'jpeg', quality: 80 });
    log('decode base64', { ok: r.ok, width: r.width, dataLen: r.data?.length });
    if (r.ok && typeof r.data === 'string' && r.data.length > 100) {
      pass(`decode base64 (${Math.round(r.data.length * 3 / 4 / 1024)}KB)`);
    } else {
      fail('decode base64', JSON.stringify(r));
    }
  }

  // ── 7. decode (file mode) ────────────────────────────
  {
    const outFile = path.join(TMP_DIR, 'decoded.jpg');
    const r = await client.send({
      cmd:        'decode',
      input:      sample,
      outputPath: outFile,
      format:     'jpeg',
      quality:    85,
      maxDimension: 1600,
    });
    log('decode file', r);
    if (r.ok && fs.existsSync(outFile)) {
      pass(`decode file (${fs.statSync(outFile).size}B)`);
    } else {
      fail('decode file', JSON.stringify(r));
    }
  }

  // ── 8. export (jpeg, maxDim) ─────────────────────────
  {
    const outDir = path.join(TMP_DIR, 'export');
    fs.mkdirSync(outDir, { recursive: true });
    const outFile = path.join(outDir, 'smoke-max.jpg');
    const r = await client.send({
      cmd: 'export', src: sample, dest: outFile, format: 'jpeg', quality: 82, maxDim: 320,
    });
    log('export jpeg maxDim', r);
    if (r.ok && r.path === outFile && fs.existsSync(outFile)) {
      const meta = await sharp(outFile).metadata();
      const raw  = await sharp(outFile).raw().toBuffer({ resolveWithObject: true });
      // 800×600 等比缩放到最长边 320 → 320×240（不放大、不变形）
      const dimsOk = meta.width === 320 && meta.height === 240;
      const rawOk  = raw.info.width === meta.width && raw.info.height === meta.height
                     && raw.data.length === meta.width * meta.height * raw.info.channels;
      if (meta.format === 'jpeg' && dimsOk && rawOk && r.width === 320 && r.height === 240) {
        pass(`export jpeg maxDim (${meta.width}×${meta.height}, ${fs.statSync(outFile).size}B)`);
      } else {
        fail('export jpeg maxDim', `meta=${JSON.stringify(meta)} raw=${raw.data.length} resp=${JSON.stringify(r)}`);
      }
    } else {
      fail('export jpeg maxDim', JSON.stringify(r));
    }
  }

  // ── 9. export (png, 保持原尺寸) ──────────────────────
  {
    const outFile = path.join(TMP_DIR, 'export', 'smoke-full.png');
    const r = await client.send({
      cmd: 'export', src: sample, dest: outFile, format: 'png',
    });
    log('export png', r);
    if (r.ok && fs.existsSync(outFile)) {
      const meta = await sharp(outFile).metadata();
      if (meta.format === 'png' && meta.width === 800 && meta.height === 600
          && r.width === 800 && r.height === 600) {
        pass(`export png (${meta.width}×${meta.height}, ${fs.statSync(outFile).size}B)`);
      } else {
        fail('export png', `meta=${JSON.stringify(meta)} resp=${JSON.stringify(r)}`);
      }
    } else {
      fail('export png', JSON.stringify(r));
    }
  }

  // ── 10. export (jpeg, 默认质量 / 保持原尺寸) ─────────
  {
    const outFile = path.join(TMP_DIR, 'export', 'smoke-full.jpg');
    const r = await client.send({
      cmd: 'export', src: sample, dest: outFile, format: 'jpeg',
    });
    log('export jpeg full', r);
    if (r.ok && fs.existsSync(outFile)) {
      const meta = await sharp(outFile).metadata();
      if (meta.format === 'jpeg' && meta.width === 800 && meta.height === 600) {
        pass('export jpeg keeps original size when maxDim omitted');
      } else {
        fail('export jpeg full', `meta=${JSON.stringify(meta)} resp=${JSON.stringify(r)}`);
      }
    } else {
      fail('export jpeg full', JSON.stringify(r));
    }
  }

  // ── 11. export 异常入参 ──────────────────────────────
  {
    const badFormat = await client.send({
      cmd: 'export', src: sample, dest: path.join(TMP_DIR, 'export', 'bad.gif'), format: 'gif',
    });
    const badSrc = await client.send({
      cmd: 'export', src: path.join(TMP_DIR, 'nope.heic'),
      dest: path.join(TMP_DIR, 'export', 'nope.jpg'), format: 'jpeg',
    });
    const badDest = await client.send({ cmd: 'export', src: sample, dest: '', format: 'jpeg' });
    const badQuality = await client.send({
      cmd: 'export', src: sample, dest: path.join(TMP_DIR, 'export', 'q.jpg'),
      format: 'jpeg', quality: 0,
    });
    log('export invalid', badFormat, badSrc, badDest, badQuality);
    const allRejected = !badFormat.ok && !badSrc.ok && !badDest.ok && !badQuality.ok;
    const noSideEffects = !fs.existsSync(path.join(TMP_DIR, 'export', 'bad.gif'))
                          && !fs.existsSync(path.join(TMP_DIR, 'export', 'q.jpg'));
    if (allRejected && noSideEffects
        && badFormat.error.includes('format')
        && badSrc.error.includes('not found')
        && badDest.error.includes('dest')
        && badQuality.error.includes('quality')) {
      pass('export rejects invalid args');
    } else {
      fail('export invalid args', JSON.stringify([badFormat, badSrc, badDest, badQuality]));
    }
  }

  // ── 12. export (HEIC 实文件，可选) ───────────────────
  {
    const heic = path.join(FIXTURE_DIR, 'sample.heic');
    if (!fs.existsSync(heic)) {
      console.log('  ⏭️   export HEIC skipped (no test/fixtures/sample.heic)');
    } else {
      const outFile = path.join(TMP_DIR, 'export', 'from-heic.jpg');
      const r = await client.send({
        cmd: 'export', src: heic, dest: outFile, format: 'jpeg', quality: 85, maxDim: 512,
      });
      log('export heic', r);
      if (r.ok && fs.existsSync(outFile)) {
        const meta = await sharp(outFile).metadata();
        const dimsOk = Math.max(meta.width, meta.height) <= 512;
        if (meta.format === 'jpeg' && dimsOk && r.width === meta.width && r.height === meta.height) {
          pass(`export HEIC→JPEG (${meta.width}×${meta.height})`);
        } else {
          fail('export heic', `meta=${JSON.stringify(meta)} resp=${JSON.stringify(r)}`);
        }
      } else {
        fail('export heic', JSON.stringify(r));
      }
    }
  }

  // ── 13. batch_thumbnail ──────────────────────────────
  {
    const tasks = [0, 1, 2].map((i) => ({
      input:   sample,
      sizes:   [200],
      outputs: [path.join(TMP_DIR, `batch${i}.s.webp`)],
      quality: 75,
    }));
    const r = await client.send({ cmd: 'batch_thumbnail', tasks });
    log('batch_thumbnail', r);
    if (r.ok && r.done === 3 && r.failed === 0) {
      pass('batch_thumbnail (3 tasks)');
    } else {
      fail('batch_thumbnail', JSON.stringify(r));
    }
  }

  // ── 14. unknown command ──────────────────────────────
  {
    const r = await client.send({ cmd: 'nonexistent' });
    log('unknown cmd', r);
    if (!r.ok && r.error?.includes('Unknown command')) {
      pass('unknown command returns error');
    } else {
      fail('unknown command', JSON.stringify(r));
    }
  }

  // ── 14b. non-object JSON must not poison the request chain ──
  {
    const bad = await client.sendRaw('null');
    log('non-object json', bad);
    const after = await client.send({ cmd: 'ping' });
    if (!bad.ok && bad.error?.includes('JSON object') && after.ok) {
      pass('non-object JSON rejected; chain survives');
    } else {
      fail('non-object JSON', JSON.stringify({ bad, after }));
    }
  }

  // ── 15. missing file ─────────────────────────────────
  {
    const r = await client.send({
      cmd:     'thumbnail',
      input:   '/nonexistent/path/img.heic',
      sizes:   [200],
      outputs: [path.join(TMP_DIR, 'never.webp')],
    });
    log('missing file', r);
    if (!r.ok && r.error) {
      pass('missing file returns error');
    } else {
      fail('missing file', JSON.stringify(r));
    }
  }

  // ── 16. reqId round-trip ─────────────────────────────
  {
    const r = await client.send({ cmd: 'ping', reqId: 'abc-123' });
    if (r.ok && r.reqId === 'abc-123') {
      pass('reqId round-trip');
    } else {
      fail('reqId round-trip', JSON.stringify(r));
    }
  }

  // ── 17. shutdown ─────────────────────────────────────
  {
    const r = await client.send({ cmd: 'shutdown' });
    log('shutdown', r);
    if (r.ok) {
      pass('shutdown');
    } else {
      fail('shutdown', JSON.stringify(r));
    }
  }

  await client.close();

  // ── 清理临时文件 ──────────────────────────────────────
  fs.rmSync(TMP_DIR, { recursive: true, force: true });

  // ── 结果汇总 ──────────────────────────────────────────
  console.log(`\n${'─'.repeat(40)}`);
  console.log(`  Passed: ${passed}  Failed: ${failed}`);
  if (failed === 0) {
    console.log('  ✅  All tests passed!\n');
    process.exit(0);
  } else {
    console.log('  ❌  Some tests failed.\n');
    process.exit(1);
  }
}

runTests().catch((e) => {
  console.error('Fatal error in smoke test:', e);
  process.exit(1);
});
