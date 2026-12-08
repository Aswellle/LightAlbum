#!/usr/bin/env node
'use strict';
// sidecar/scripts/bundle.js  (v2.0.3)
//
// 修复历史：
//   v2.0.0  原版
//   v2.0.1  修复路径含空格导致 cmd.exe 截断（使用 execSync + JSON.stringify 引号）
//   v2.0.2  修复 pkg 报 "Property 'bin' does not exist"
//            根因：pkg@5.x（旧版/全局版）要求 package.json 有 "bin" 字段，
//                  用 "." 打包时从 package.json 查找入口，找不到则报错。
//            修复：将入口从 "." 改为显式路径 "index.js"，
//                  pkg/所有版本均接受明确的入口文件，无需 "bin" 字段。
//            同时：通过 --options 传入 sharp asset 目录，
//                  确保 libvips 原生库被正确嵌入。
//   v2.0.4  兼容 sharp 0.32 的版本化 vendor 目录；依赖固定为 0.32.6
//            （sharp 0.33 改为 @img/sharp-* 预编译布局，pkg 无法内嵌其 .node）
//   v2.0.3  修复 BIN_DIR 路径多跳一级（../../ → ../）
//            修复 sharp 原生库 Warning：pkg 无法内嵌 .node/.dll，
//            编译完成后把原生库复制到 BIN_DIR 同级。
//   v2.0.5  修复 vendor 目录被拍平导致 Linux/macOS 运行必崩：
//            sharp.node 的 RPATH 是 `$ORIGIN/../../vendor/<vips>/<plat>/lib`，
//            旧脚本拷到 `vendor/lib` 抹掉了层级，原生模块 dlopen 失败，
//            进程在 require 阶段退出、stdout 无任何输出（表现为「ping 超时」）。
//            现在整棵 vendor/<vips>/<plat>/ 原样保留，并在打包后校验
//            RPATH 目标存在。
//
// 用法：
//   node scripts/bundle.js                   # 打包当前平台（自动检测）
//   node scripts/bundle.js --all             # 打包全部 4 个平台
//   node scripts/bundle.js --platform win    # 仅打包 Windows x64
//   node scripts/bundle.js --platform mac_x64
//   node scripts/bundle.js --platform mac_arm64
//   node scripts/bundle.js --platform linux
//
// 输出：../src-tauri/binaries/sharp-worker-{triple}[.exe]
//       ../src-tauri/binaries/sharp/build/Release/
//       ../src-tauri/binaries/sharp/vendor/<vips>/<platform>-<arch>/

const { execSync } = require('child_process');
const path = require('path');
const fs   = require('fs');
const os   = require('os');

const ROOT_DIR = path.resolve(__dirname, '..');
// ✅ v2.0.3 修复：原来是 '../../src-tauri/binaries'，多跳了一层
const BIN_DIR  = path.resolve(ROOT_DIR, '../src-tauri/binaries');

// ── 平台目标配置 ──────────────────────────────────────────

const TARGETS = {
  win: {
    pkgTarget:   'node20-win-x64',
    tauriTriple: 'x86_64-pc-windows-msvc',
    ext:         '.exe',
    // sharp 的 vendor 目录名（见 sharp/lib/platform.js）
    sharpPlatform: 'win32-x64',
  },
  mac_x64: {
    pkgTarget:   'node20-macos-x64',
    tauriTriple: 'x86_64-apple-darwin',
    ext:         '',
    sharpPlatform: 'darwin-x64',
  },
  mac_arm64: {
    pkgTarget:   'node20-macos-arm64',
    tauriTriple: 'aarch64-apple-darwin',
    ext:         '',
    sharpPlatform: 'darwin-arm64v8',
  },
  linux: {
    pkgTarget:   'node20-linux-x64',
    tauriTriple: 'x86_64-unknown-linux-gnu',
    ext:         '',
    sharpPlatform: 'linux-x64',
  },
};

function detectCurrentPlatform() {
  const p   = process.platform;
  const cpu = os.arch();
  if (p === 'win32')  return 'win';
  if (p === 'darwin') return cpu === 'arm64' ? 'mac_arm64' : 'mac_x64';
  return 'linux';
}

// ── 路径引号工具 ──────────────────────────────────────────
// JSON.stringify 加双引号并转义内部特殊字符，
// 适用于 Windows cmd.exe 和 Unix shell。

function q(p) {
  return JSON.stringify(String(p));
}

// ── 递归复制目录工具 ──────────────────────────────────────
// v2.0.3 新增：用于编译后复制 sharp 原生库到 BIN_DIR

function copyDirSync(src, dest) {
  fs.mkdirSync(dest, { recursive: true });
  for (const entry of fs.readdirSync(src, { withFileTypes: true })) {
    const srcPath  = path.join(src,  entry.name);
    const destPath = path.join(dest, entry.name);
    if (entry.isDirectory()) {
      copyDirSync(srcPath, destPath);
    } else {
      fs.copyFileSync(srcPath, destPath);
    }
  }
}

// ── 环境检查 ──────────────────────────────────────────────

function checkPrereqs() {
  // 检查 sharp
  const sharpPath = path.join(ROOT_DIR, 'node_modules', 'sharp');
  if (!fs.existsSync(sharpPath)) {
    console.error('\n❌  sharp not found.');
    console.error(`    请先在此目录执行 npm install：`);
    console.error(`    ${ROOT_DIR}\n`);
    process.exit(1);
  }

  // 查找 pkg 可执行文件
  // 优先顺序：本地 @yao-pkg/pkg > 本地 pkg > 全局 pkg
  const candidates = [
    // 本地安装（npm install 后在 node_modules/.bin）
    path.join(ROOT_DIR, 'node_modules', '.bin', 'pkg.cmd'),   // Windows .cmd
    path.join(ROOT_DIR, 'node_modules', '.bin', 'pkg'),       // Unix / Windows .exe
  ];

  for (const c of candidates) {
    if (fs.existsSync(c)) {
      console.log(`    pkg:       ${c}`);
      return c;
    }
  }

  // 回退到全局 pkg（用户全局安装了 pkg@5.x）
  console.warn('    ⚠  Local pkg not found, trying global pkg...');
  console.warn('       Tip: run "npm install" in sidecar/ to use local @yao-pkg/pkg');
  return process.platform === 'win32' ? 'pkg.cmd' : 'pkg';
}

// ── 查找 sharp vendor 库目录 ───────────────────────────────
//
// sharp 0.32 把 libvips 放在 vendor/<libvips 版本>/<platform>-<arch>/lib。
//
// ⚠ 这个层级结构**不能拍平**：sharp 的原生模块在编译时写死了 RPATH
//   （见 sharp/binding.gyp）：
//     Linux:  $ORIGIN/../../vendor/<vips>/<platform>-<arch>/lib
//     macOS:  @loader_path/../../vendor/<vips>/<platform>-<arch>/lib
//   $ORIGIN 是 sharp-<platform>.node 所在目录（build/Release），因此运行时
//   它会按 `../../vendor/<vips>/<platform>-<arch>/lib` 去找 libvips。
//   早先的脚本把库拷到 `vendor/lib`，层级被抹掉，RPATH 解析失败 → 原生模块
//   dlopen 失败 → 进程在 require 阶段就退出，stdout 一行都不写。
//   Windows 不受影响，因为它的 .dll 直接躺在 build/Release 旁边（Windows 的
//   加载器先查模块同目录），所以这个 bug 只在 Linux/macOS 上暴露。
//
// 返回实际存在的 vendor 布局信息；同时按目标平台校验，避免在 Windows 上
// 为 linux 目标打包时误把 win32 的库拷进去。

function resolveVendor(platformId) {
  const vendorRoot = path.join(ROOT_DIR, 'node_modules', 'sharp', 'vendor');
  if (!fs.existsSync(vendorRoot)) return null;

  // 只有一层版本目录，取第一个可用的。
  for (const version of fs.readdirSync(vendorRoot, { withFileTypes: true })) {
    if (!version.isDirectory()) continue;
    const versionDir = path.join(vendorRoot, version.name);
    const platformDir = path.join(versionDir, platformId);
    const libDir      = path.join(platformDir, 'lib');
    if (fs.existsSync(libDir)) {
      return { version: version.name, platform: platformId, dir: platformDir, libDir };
    }
  }
  return null;
}

// ── 打包单个平台 ──────────────────────────────────────────

function buildTarget(platformKey, pkgBin) {
  const cfg     = TARGETS[platformKey];
  const binName = `sharp-worker-${cfg.tauriTriple}${cfg.ext}`;
  const outPath = path.join(BIN_DIR, binName);

  // index.js 的绝对路径
  const entryFile = path.join(ROOT_DIR, 'index.js');

  if (!fs.existsSync(entryFile)) {
    console.error(`\n❌  Entry file not found: ${entryFile}`);
    console.error(`    请确认在正确的 sidecar/ 目录下执行此脚本`);
    return false;
  }

  console.log(`\n📦  Building: ${binName}`);
  console.log(`    Target:  ${cfg.pkgTarget}`);
  console.log(`    Entry:   ${entryFile}`);
  console.log(`    Output:  ${outPath}`);

  // ── 构建 pkg 命令 ────────────────────────────────────────
  //
  // 关键修复（v2.0.2）：
  //   ❌ 原版：pkg "." ...
  //      pkg 用 "." 时读取 package.json 的 "bin" 字段确定入口。
  //      若无 "bin" 字段，pkg@5.x 报 "Property 'bin' does not exist"。
  //
  //   ✅ 修复：pkg "index.js" ...
  //      显式指定入口文件，pkg 直接使用该文件，
  //      完全不读取 package.json 的 "bin" 字段。
  //      兼容 pkg@5.x 旧版和 @yao-pkg/pkg@5.x 新版。
  //
  // sharp 原生模块处理（v2.0.3 补充说明）：
  //   sharp 的 .node 原生文件和 libvips .dll 无法被 pkg 内嵌，
  //   pkg 会输出 Warning 并跳过这些文件。
  //   解决方案：编译后由本脚本手动将这两个目录复制到 BIN_DIR，
  //   Tauri 打包时会将 binaries/ 整目录一并纳入应用包。
  // ─────────────────────────────────────────────────────────

  const cmd = [
    q(pkgBin),
    q(entryFile),               // ← 修复：显式入口文件，非 "."
    '--target', cfg.pkgTarget,
    '--output', q(outPath),
    '--public-packages', '"*"',  // 所有依赖包设为 public（sharp 需要）
    '--public',                  // 允许访问打包外的文件（libvips dll）
  ].join(' ');

  console.log(`    cmd:     ${cmd}`);
  console.log('');

  try {
    execSync(cmd, {
      cwd:   ROOT_DIR,
      stdio: 'inherit',
    });
  } catch (e) {
    console.error(`\n❌  Build failed for ${platformKey} (exit code: ${e.status ?? 'unknown'})`);
    return false;
  }

  if (!fs.existsSync(outPath)) {
    console.error(`\n❌  Output not found after build: ${outPath}`);
    return false;
  }

  const sizeMB = (fs.statSync(outPath).size / 1048576).toFixed(1);
  console.log(`\n✅  ${binName} (${sizeMB} MB)`);

  // ── 复制 sharp 原生库 ─────────────────────────────────────
  //
  // pkg 无法把 .node / 动态库内嵌进可执行文件，运行时必须从外部加载：
  //   node_modules/sharp/build/Release          — sharp-<platform>.node（原生绑定）
  //   node_modules/sharp/vendor/<vips>/<plat>/  — libvips 及其依赖
  //
  // ⚠ vendor 的目录层级必须原样保留（见 resolveVendor 的注释）：
  //   sharp.node 的 RPATH 是 `$ORIGIN/../../vendor/<vips>/<plat>/lib`，
  //   拍平成 vendor/lib 会让它在 Linux/macOS 上找不到 libvips。
  //
  // Tauri 的 resources 映射（tauri.conf.json: "binaries/sharp" → "sharp"）
  // 会把 BIN_DIR/sharp 整个目录放进安装包，层级因此得以保持。
  // ─────────────────────────────────────────────────────────

  const vendor = resolveVendor(cfg.sharpPlatform);
  if (!vendor) {
    console.error(
      `\n❌  sharp vendor runtime for ${cfg.sharpPlatform} not found.` +
        `\n    Looked in: ${path.join(ROOT_DIR, 'node_modules', 'sharp', 'vendor')}` +
        `\n    Cross-platform builds need the target's vendor directory installed.`,
    );
    return false;
  }

  // 先清掉上一次的暂存目录：旧版本曾把 vendor 拍平到 `vendor/lib`，
  // 残留会让「这次打包是否真的修好了」无法判断（测试可能读到陈旧文件）。
  // Tauri 会把整个 binaries/sharp 打进安装包，残留也会一起被打包。
  const stagedSharp = path.join(BIN_DIR, 'sharp');
  if (fs.existsSync(stagedSharp)) {
    fs.rmSync(stagedSharp, { recursive: true, force: true });
  }
  // .gitkeep 是被 git 跟踪的占位文件，删掉会在工作区留下一条删除记录。
  fs.mkdirSync(stagedSharp, { recursive: true });
  fs.writeFileSync(path.join(stagedSharp, '.gitkeep'), '');

  const sharpLibs = [
    {
      src:  path.join(ROOT_DIR, 'node_modules', 'sharp', 'build', 'Release'),
      dest: path.join(BIN_DIR, 'sharp', 'build', 'Release'),
      label: 'sharp/build/Release',
      required: true,
    },
    {
      // 整棵 vendor/<vips>/<plat>/ 都拷：lib/ 之外还有 versions.json，
      // sharp 的 utility.js 会读它。
      src:  vendor.dir,
      dest: path.join(BIN_DIR, 'sharp', 'vendor', vendor.version, vendor.platform),
      label: `sharp/vendor/${vendor.version}/${vendor.platform}`,
      required: true,
    },
  ];

  for (const lib of sharpLibs) {
    if (!fs.existsSync(lib.src)) {
      if (lib.required) {
        console.error(`\n❌  Required sharp runtime missing: ${lib.src}`);
        return false;
      }
      console.warn(`    ⚠  Source not found, skipped: ${lib.src}`);
      continue;
    }
    copyDirSync(lib.src, lib.dest);
    console.log(`    📁 Copied: ${lib.label} (${countFiles(lib.dest)} files)`);
  }

  // 校验 RPATH 指向的路径确实存在，否则打包「成功」但运行时必崩。
  const rpathLibDir = path.join(
    BIN_DIR, 'sharp', 'vendor', vendor.version, vendor.platform, 'lib',
  );
  if (!fs.existsSync(rpathLibDir)) {
    console.error(`\n❌  sharp.node RPATH target missing: ${rpathLibDir}`);
    return false;
  }

  return true;
}

// ── 文件计数工具（用于日志显示）─────────────────────────────

function countFiles(dir) {
  let count = 0;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.isDirectory()) {
      count += countFiles(path.join(dir, entry.name));
    } else {
      count++;
    }
  }
  return count;
}

// ── 主逻辑 ────────────────────────────────────────────────

function main() {
  const args     = process.argv.slice(2);
  const buildAll = args.includes('--all');
  const platIdx  = args.indexOf('--platform');
  const platVal  = platIdx !== -1 ? args[platIdx + 1] : null;

  let requestedPlatforms;
  if (buildAll) {
    requestedPlatforms = Object.keys(TARGETS);
  } else if (platVal) {
    if (!TARGETS[platVal]) {
      console.error(`\n❌  Unknown platform: "${platVal}"`);
      console.error(`    Valid: ${Object.keys(TARGETS).join(', ')}\n`);
      process.exit(1);
    }
    requestedPlatforms = [platVal];
  } else {
    requestedPlatforms = [detectCurrentPlatform()];
  }

  console.log('\n🔧  LightAlbum Sharp Sidecar Builder (v2.0.4)');
  console.log(`    Platforms: ${requestedPlatforms.join(', ')}`);
  console.log(`    Node:      ${process.version}`);
  console.log(`    Root dir:  ${ROOT_DIR}`);
  console.log(`    Out dir:   ${BIN_DIR}`);

  if (!fs.existsSync(BIN_DIR)) {
    fs.mkdirSync(BIN_DIR, { recursive: true });
    console.log(`    Created:   ${BIN_DIR}`);
  }

  const pkgBin = checkPrereqs();

  let ok = 0;
  let ng = 0;
  for (const p of requestedPlatforms) {
    if (buildTarget(p, pkgBin)) {
      ok++;
    } else {
      ng++;
    }
  }

  console.log(`\n${'─'.repeat(50)}`);
  console.log(`  Built: ${ok}   Failed: ${ng}`);
  if (ng > 0) {
    console.log('  ❌  Some builds failed.\n');
    process.exit(1);
  } else {
    console.log(`  ✅  Done. Binaries in:\n     ${BIN_DIR}\n`);
    console.log('  📂  Expected directory layout:');
    console.log(`       ${BIN_DIR}`);
    console.log('       ├── sharp-worker-{triple}[.exe]');
    console.log('       └── sharp/');
    console.log('           ├── build/Release/                ← sharp-<platform>.node');
    console.log('           └── vendor/<vips>/<platform>/     ← libvips（层级必须保留）\n');
  }
}

main();
