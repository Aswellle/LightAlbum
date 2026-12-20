#!/usr/bin/env node
'use strict';
// sidecar/scripts/bundle.js  (v3.0.0)
//
// 修复历史：
//   v2.0.0  原版
//   v2.0.1  修复路径含空格导致 cmd.exe 截断（使用 execSync + JSON.stringify 引号）
//   v2.0.2  修复 pkg 报 "Property 'bin' does not exist"
//            根因：pkg@5.x（旧版/全局版）要求 package.json 有 "bin" 字段，
//                  用 "." 打包时从 package.json 查找入口，找不到则报错。
//            修复：将入口从 "." 改为显式路径 "index.js"，
//                  pkg/所有版本均接受明确的入口文件，无需 "bin" 字段。
//   v2.0.3  修复 BIN_DIR 路径多跳一级（../../ → ../）
//            修复 sharp 原生库 Warning：pkg 无法内嵌 .node/.dll，
//            编译完成后把原生库复制到 BIN_DIR 同级。
//   v2.0.4  兼容 sharp 0.32 的版本化 vendor 目录；依赖固定为 0.32.6
//            （sharp 0.33 改为 @img/sharp-* 预编译布局，pkg 无法内嵌其 .node）
//   v2.0.5  修复 vendor 目录被拍平导致 Linux/macOS 运行必崩：
//            sharp.node 的 RPATH 是 `$ORIGIN/../../vendor/<vips>/<plat>/lib`，
//            旧脚本拷到 `vendor/lib` 抹掉了层级，原生模块 dlopen 失败，
//            进程在 require 阶段退出、stdout 无任何输出（表现为「ping 超时」）。
//            现在整棵 vendor/<vips>/<plat>/ 原样保留，并在打包后校验
//            RPATH 目标存在。
//   v3.0.0  sharp 0.32.6 → 0.35.6（修复 libvips / libheif / librsvg 的高危公告）。
//            sharp 从 0.33 起原生库不再放在 sharp/build 与 sharp/vendor，而是按
//            平台拆成 @img/sharp-<platform> 包：一个 .node 和它依赖的动态库
//            （libvips-42.dll / libvips-cpp-*.dll / .so / .dylib）都在同一个 lib/
//            目录里。加载方式是 require("@img/sharp-<platform>/sharp.node")，
//            包名在运行时按平台拼出来，pkg 的静态分析跟不到；pkg 打包后的进程
//            也只从内嵌文件系统加载模块，不会去可执行文件旁边的 node_modules 找。
//            所以：
//              1. pkg 只打包 JS。原生包复制到可执行文件旁边的 sharp/node_modules/@img/
//                 下，随应用一起分发；
//              2. Rust 侧启动 sidecar 时把 NODE_PATH 指向那个 node_modules，
//                 pkg 的 bootstrap 会把 NODE_PATH 当作磁盘路径（已实测）。
//
//            原生包在各个平台上不是同一种结构：
//              - Windows：@img/sharp-win32-x64 一个包就够，lib/ 里是 .node 和
//                libvips-42.dll、libvips-cpp-*.dll；
//              - Linux / macOS：@img/sharp-<platform> 的 lib/ 里**只有 .node**。
//                libvips 在另一个包 @img/sharp-libvips-<platform> 的 lib/ 里
//                （libvips-cpp.so.8.18.8 / libvips-cpp.8.18.8.dylib）。.node 自带几条
//                相对于它自己所在目录的动态库搜索路径，只要两个包按 npm 的目录结构
//                并排放着（同一个 node_modules/@img 下），其中一条就能命中，不需要
//                LD_LIBRARY_PATH。打包脚本会按这些路径核对复制结果。
//            两个包都要复制，缺一个运行时就加载不了。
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
//       ../src-tauri/binaries/sharp/node_modules/@img/sharp-{platform}/
//       ../src-tauri/binaries/sharp/node_modules/@img/sharp-libvips-{platform}/   （非 Windows）
//
// 跨平台打包：每个目标平台都要有对应的 @img/sharp-<platform>（以及非 Windows 上的
// @img/sharp-libvips-<platform>）。npm 默认只安装当前平台的（可选依赖按 os / cpu
// 过滤），为别的平台打包前先装上它们：
//   npm install --no-save @img/sharp-linux-x64@0.35.6 @img/sharp-libvips-linux-x64@1.3.5
// 版本必须与 sharp 的可选依赖一致，脚本会核对。

const { execFileSync } = require('child_process');
const path = require('path');
const fs   = require('fs');
const os   = require('os');

const ROOT_DIR = path.resolve(__dirname, '..');
// ✅ v2.0.3 修复：原来是 '../../src-tauri/binaries'，多跳了一层
const BIN_DIR  = path.resolve(ROOT_DIR, '../src-tauri/binaries');

// 打包后的运行时目录：可执行文件旁边的 sharp/，里面是一个 node_modules。
const RUNTIME_DIR = path.join(BIN_DIR, 'sharp');

// ── 平台目标配置 ──────────────────────────────────────────
//
// sharpPackage 是 sharp 在这个平台上 require 的包名（见 sharp/dist/sharp.cjs）。
// libvipsPackage 是提供 libvips 动态库的包：Windows 上它已经包含在 sharpPackage 里，
// 所以是 null；Linux / macOS 上是单独的一个包。
// Linux 上 glibc 与 musl 是两个不同的包：Alpine 这类 musl 系统要用
// @img/sharp-linuxmusl-x64 与 @img/sharp-libvips-linuxmusl-x64。

const TARGETS = {
  win: {
    pkgTarget:      'node20-win-x64',
    tauriTriple:    'x86_64-pc-windows-msvc',
    ext:            '.exe',
    sharpPackage:   '@img/sharp-win32-x64',
    libvipsPackage: null,
  },
  mac_x64: {
    pkgTarget:      'node20-macos-x64',
    tauriTriple:    'x86_64-apple-darwin',
    ext:            '',
    sharpPackage:   '@img/sharp-darwin-x64',
    libvipsPackage: '@img/sharp-libvips-darwin-x64',
  },
  mac_arm64: {
    pkgTarget:      'node20-macos-arm64',
    tauriTriple:    'aarch64-apple-darwin',
    ext:            '',
    sharpPackage:   '@img/sharp-darwin-arm64',
    libvipsPackage: '@img/sharp-libvips-darwin-arm64',
  },
  linux: {
    pkgTarget:      'node20-linux-x64',
    tauriTriple:    'x86_64-unknown-linux-gnu',
    ext:            '',
    sharpPackage:   '@img/sharp-linux-x64',
    libvipsPackage: '@img/sharp-libvips-linux-x64',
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
  // 查找 pkg 可执行文件
  // 优先顺序：本地 @yao-pkg/pkg > 本地 pkg > 全局 pkg
  const candidates = [
    path.join(ROOT_DIR, 'node_modules', '@yao-pkg', 'pkg', 'lib-es5', 'bin.js'),
    path.join(ROOT_DIR, 'node_modules', 'pkg', 'lib-es5', 'bin.js'),
  ];
  for (const c of candidates) {
    if (fs.existsSync(c)) {
      console.log(`    pkg:       ${c}`);
      // 直接用 node 跑 pkg 的入口：.bin 下的 shell 包装在非交互 shell 里
      // 只打印一行就退出，不生成产物也不报错。
      return [process.execPath, c];
    }
  }

  console.warn('    ⚠  Local pkg not found, trying global pkg...');
  console.warn('       Tip: run "npm install" in sidecar/ to use local @yao-pkg/pkg');
  return process.platform === 'win32' ? ['pkg.cmd'] : ['pkg'];
}

// ── 查找并核对 sharp 的平台包 ──────────────────────────────
//
// 返回这个平台的 @img/sharp-<platform> 包的目录。版本必须与 sharp 一致：
// sharp 的 dist/sharp.cjs 里写死了要加载的文件名（sharp-<platform>-<version>.node），
// 版本对不上会在启动时找不到文件。

// sharp 的可选依赖里登记的版本：每个平台包都应该与它一致。
function expectedVersion(packageName) {
  const sharp = require(path.join(ROOT_DIR, 'node_modules', 'sharp', 'package.json'));
  const pinned = (sharp.optionalDependencies || {})[packageName];
  if (pinned) return pinned.replace(/^[\^=~]/, '');
  // 不在可选依赖里的包（不该发生）：要求与 sharp 本身同版本。
  return sharp.version;
}

// 找到一个已安装的包，并核对它的版本与 sharp 的可选依赖一致。
function installedPackage(packageName) {
  const packageDir = path.join(ROOT_DIR, 'node_modules', ...packageName.split('/'));
  if (!fs.existsSync(packageDir)) {
    const wanted = expectedVersion(packageName);
    return { error:
      `${packageName} is not installed. npm only installs the optional dependency ` +
      `for this machine's platform; before packaging another platform run\n` +
      `    npm install --no-save ${packageName}@${wanted}` };
  }
  const manifest = require(path.join(packageDir, 'package.json'));
  const wanted = expectedVersion(packageName);
  if (manifest.version !== wanted) {
    return { error:
      `${packageName} is ${manifest.version} but sharp expects ${wanted}; ` +
      `they must match. Run: npm install --no-save ${packageName}@${wanted}` };
  }
  return { dir: packageDir, version: manifest.version };
}

// 平台包：lib/ 里必须恰好有一个 .node。
function resolveSharpPlatform(packageName) {
  const found = installedPackage(packageName);
  if (found.error) return found;
  const libDir = path.join(found.dir, 'lib');
  const natives = fs.existsSync(libDir)
    ? fs.readdirSync(libDir).filter((name) => name.endsWith('.node'))
    : [];
  if (natives.length !== 1) {
    return { error: `expected exactly one .node file under ${libDir}, found ${natives.length}` };
  }
  return { ...found, libDir, native: natives[0] };
}

// libvips 包（非 Windows）：lib/ 里必须至少有一个动态库。这个包是 .node 在运行时
// 按自带的相对路径找到的，所以它必须与平台包并排放在同一个 node_modules/@img 下。
function resolveLibvipsPackage(packageName) {
  const found = installedPackage(packageName);
  if (found.error) return found;
  const libDir = path.join(found.dir, 'lib');
  const libraries = fs.existsSync(libDir)
    ? fs.readdirSync(libDir).filter((name) => /\.(so|dylib)(\.\d+)*$/.test(name))
    : [];
  if (libraries.length === 0) {
    return { error: `expected a libvips shared library under ${libDir}, found none` };
  }
  return { ...found, libDir, libraries };
}

// 复制一个包到运行时目录的 node_modules 下，保持 npm 的目录结构。
function copyIntoRuntime(packageDir) {
  const relative = path.relative(path.join(ROOT_DIR, 'node_modules'), packageDir);
  const dest = path.join(RUNTIME_DIR, 'node_modules', relative);
  copyDirSync(packageDir, dest);
  console.log(`    📁 Copied: sharp/node_modules/${relative.split(path.sep).join('/')} (${countFiles(dest)} files)`);
  return dest;
}

// ── 打包单个平台 ──────────────────────────────────────────

function buildTarget(platformKey, pkgCommand) {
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

  // 原生包先核对再动手：缺了就不白跑一遍 pkg。
  const platformPackage = resolveSharpPlatform(cfg.sharpPackage);
  if (platformPackage.error) {
    console.error(`\n❌  ${platformPackage.error}`);
    return false;
  }
  const libvipsPackage = cfg.libvipsPackage ? resolveLibvipsPackage(cfg.libvipsPackage) : null;
  if (libvipsPackage && libvipsPackage.error) {
    console.error(`\n❌  ${libvipsPackage.error}`);
    return false;
  }

  console.log(`\n📦  Building: ${binName}`);
  console.log(`    Target:   ${cfg.pkgTarget}`);
  console.log(`    Entry:    ${entryFile}`);
  console.log(`    Output:   ${outPath}`);
  console.log(`    Native:   ${cfg.sharpPackage}@${platformPackage.version} (${platformPackage.native})`);
  if (libvipsPackage) {
    console.log(`    libvips:  ${cfg.libvipsPackage}@${libvipsPackage.version} (${libvipsPackage.libraries.join(', ')})`);
  }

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
  // 用 execFileSync 直接传参数数组，不经过 shell：路径里的空格和引号
  // 不再需要转义，也不会被 cmd.exe 截断。
  // ─────────────────────────────────────────────────────────

  const args = [
    entryFile,               // ← 修复：显式入口文件，非 "."
    '--target', cfg.pkgTarget,
    '--output', outPath,
    '--public-packages', '*',  // 所有依赖包设为 public（sharp 需要）
    '--public',                 // 允许访问打包外的文件（NODE_PATH 指向的原生包）
  ];

  console.log('');
  try {
    execFileSync(pkgCommand[0], [...pkgCommand.slice(1), ...args], {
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

  // ── 复制 sharp 的平台包 ──────────────────────────────────
  //
  // pkg 无法把 .node 与动态库内嵌进可执行文件，sharp 又是按包名在运行时
  // require 它，所以这个包要原样放到磁盘上，由 Rust 侧通过 NODE_PATH 指过去
  // （见文件头 v3.0.0）。包里的 lib/ 目录必须整个保留：
  //   - Windows 的加载器在 .node 所在的目录找 dll，它们就在平台包自己的 lib/ 里；
  //   - Linux / macOS 的 .node 按自带的几条相对路径找 libvips（见下面 searchPaths），
  //     所以 libvips 包必须与平台包并排放着，目录层级不能变。
  //
  // Tauri 的 resources 映射（tauri.conf.json: "binaries/sharp" → "sharp"）
  // 会把 BIN_DIR/sharp 整个目录放进安装包。
  // ─────────────────────────────────────────────────────────

  // 先清掉上一次的运行时目录：旧版本留下的 build/ 与 vendor/ 已经用不上了，
  // 混在里面只会让「这次打包到底用了哪一份」说不清。Tauri 会把整个 binaries/sharp
  // 打进安装包，残留也会一起被打包。
  // .gitkeep 是被 git 跟踪的占位文件，删掉会在工作区留下一条删除记录。
  if (fs.existsSync(RUNTIME_DIR)) {
    fs.rmSync(RUNTIME_DIR, { recursive: true, force: true });
  }
  fs.mkdirSync(RUNTIME_DIR, { recursive: true });
  fs.writeFileSync(path.join(RUNTIME_DIR, '.gitkeep'), '');

  // 多个平台共用一个 sharp/ 目录：每个平台的包各占一个子目录，互不干扰。
  const platformDest = copyIntoRuntime(platformPackage.dir);

  // 复制之后再校验一次。少了任何一样，安装后的 sidecar 都会在 require 阶段退出、
  // stdout 一行都不写（表现为「ping 超时」）。
  const nativeDir = path.join(platformDest, 'lib');
  if (!fs.existsSync(path.join(nativeDir, platformPackage.native))) {
    console.error(`\n❌  sharp native module missing after copy: ${path.join(nativeDir, platformPackage.native)}`);
    return false;
  }
  if (cfg.libvipsPackage) {
    const libvipsDest = copyIntoRuntime(libvipsPackage.dir);
    // .node 自带的动态库搜索路径是几条相对于它自己所在目录（$ORIGIN）的候选，其中两条
    // 覆盖了 libvips 包与平台包并排放置的情况：
    //   $ORIGIN/../../../node_modules/@img/sharp-libvips-<platform>/lib      npm 的标准布局
    //   $ORIGIN/../../../../node_modules/@img/sharp-libvips-<platform>/lib    外面再包一层（本脚本：sharp/）
    // 按这两条核对复制结果：至少一条要能找到每一个库。目录层级一变，运行时就找不到
    // libvips，进程在 require 阶段退出、stdout 一行都不写。
    const underScope = [...cfg.libvipsPackage.split('/'), 'lib'];
    const searchPaths = [
      path.resolve(nativeDir, '..', '..', '..', 'node_modules', ...underScope),
      path.resolve(nativeDir, '..', '..', '..', '..', 'node_modules', ...underScope),
    ];
    for (const library of libvipsPackage.libraries) {
      if (!fs.existsSync(path.join(libvipsDest, 'lib', library))) {
        console.error(`\n❌  ${library} missing after copy under ${libvipsDest}`);
        return false;
      }
      if (!searchPaths.some((dir) => fs.existsSync(path.join(dir, library)))) {
        console.error(
          `\n❌  ${library} is not where the native module looks for it. It searches:\n` +
          searchPaths.map((dir) => `    ${dir}\n`).join('') +
          `    Keep both packages side by side under the same node_modules/@img/.`
        );
        return false;
      }
    }
  } else {
    // Windows：动态库与 .node 在同一个 lib/ 目录里。
    const shared = fs.readdirSync(nativeDir).filter((name) => /\.dll$/.test(name));
    if (shared.length === 0) {
      console.error(`\n❌  libvips libraries missing next to ${platformPackage.native} in ${nativeDir}`);
      return false;
    }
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

  console.log('\n🔧  LightAlbum Sharp Sidecar Builder (v3.0.0)');
  console.log(`    Platforms: ${requestedPlatforms.join(', ')}`);
  console.log(`    Node:      ${process.version}`);
  console.log(`    Root dir:  ${ROOT_DIR}`);
  console.log(`    Out dir:   ${BIN_DIR}`);

  if (!fs.existsSync(BIN_DIR)) {
    fs.mkdirSync(BIN_DIR, { recursive: true });
    console.log(`    Created:   ${BIN_DIR}`);
  }

  const pkgCommand = checkPrereqs();

  let ok = 0;
  let ng = 0;
  for (const p of requestedPlatforms) {
    if (buildTarget(p, pkgCommand)) {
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
    console.log('  ✅  Done. Binaries in:\n     ' + BIN_DIR + '\n');
    console.log('  📂  Expected directory layout:');
    console.log(`       ${BIN_DIR}`);
    console.log(`       ├── sharp-worker-{triple}[.exe]`);
    console.log(`       └── sharp/node_modules/@img/`);
    console.log(`           ├── sharp-{platform}/lib/             ← .node（Windows 上 dll 也在这里）`);
    console.log(`           └── sharp-libvips-{platform}/lib/      ← libvips 的 .so / .dylib（非 Windows）\n`);
  }
}

main();
