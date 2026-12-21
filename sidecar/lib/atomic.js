'use strict';
// sidecar/lib/atomic.js
//
// 输出文件原子写入：先写到同目录的临时文件，完成后 rename 到目标路径。
// 直接写最终路径时，进程崩溃/超时/磁盘写满会留下半个缩略图或导出文件，
// Rust 侧只检查 exists()，会把损坏文件当成已生成成功。

const fs   = require('fs');
const path = require('path');
const crypto = require('crypto');

function tempPathFor(dest) {
  const dir = path.dirname(dest);
  const base = path.basename(dest);
  const suffix = `${process.pid}.${Date.now()}.${crypto.randomBytes(4).toString('hex')}`;
  return path.join(dir, `.${base}.${suffix}.tmp`);
}

/**
 * 用 writeTemp(tmpPath) 写临时文件，成功后原子替换 dest；失败时清理临时文件。
 * @template T
 * @param {string} dest
 * @param {(tmp: string) => Promise<T>} writeTemp
 * @returns {Promise<T>}
 */
async function writeAtomic(dest, writeTemp) {
  const dir = path.dirname(dest);
  fs.mkdirSync(dir, { recursive: true });
  const tmp = tempPathFor(dest);
  try {
    const result = await writeTemp(tmp);
    fs.renameSync(tmp, dest);
    return result;
  } catch (e) {
    try { fs.unlinkSync(tmp); } catch (_) { /* already gone */ }
    throw e;
  }
}

module.exports = { writeAtomic };
