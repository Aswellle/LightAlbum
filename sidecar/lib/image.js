'use strict';
// sidecar/lib/image.js
//
// 统一图片加载入口。
//
// 背景：
//   sharp 的预编译 libvips 只包含 AV1 (AVIF) 解码，不含 HEVC (HEIC/HEIF) 解码器，
//   直接对 .heic 调用 sharp() 会在解码阶段报
//   "heif: Unsupported feature: Unsupported codec (4.3000)"。
//
// 解决：
//   对 .heic/.heif 先用 heic-decode（libheif-js WASM，内置 HEVC 解码）解成 RGBA，
//   再交给 sharp 处理；其余格式仍走 sharp 原生路径。
//
// 注意：
//   heic-decode 的 display() 会应用 HEIF 的旋转/镜像变换，因此 HEIC 分支
//   不再调用 .rotate()，避免二次旋转。其他格式保持 sharp 的 .rotate() 自动转正。

const sharp = require('sharp');
const fs    = require('fs');
const path  = require('path');

const HEIC_EXTENSIONS = new Set(['.heic', '.heif']);

// 单张图片允许的像素总数（约 2.68 亿像素，与 sharp 的默认上限一致）。
// 解码器会按文件头声明的尺寸一次性分配内存；关闭这个限制会让畸形文件
// 或解压炸弹把 sidecar 进程直接撑爆。
const MAX_INPUT_PIXELS = 268_435_456;

let decodeHeic = null;

function isHeic(input) {
  return HEIC_EXTENSIONS.has(path.extname(String(input)).toLowerCase());
}

async function assertWithinPixelLimit(input) {
  try {
    const meta = await sharp(input, { failOnError: false, limitInputPixels: false }).metadata();
    const width = meta.width || 0;
    const height = meta.height || 0;
    if (width > 0 && height > 0 && width * height > MAX_INPUT_PIXELS) {
      throw new Error(`Image too large: ${width}x${height} exceeds ${MAX_INPUT_PIXELS} pixels`);
    }
  } catch (e) {
    // 只拦截尺寸超限；读不出头部尺寸时交给后面的解码器按各自限制处理。
    if (e && /Image too large/.test(String(e.message || e))) throw e;
  }
}

async function decodeHeicToRaw(input) {
  await assertWithinPixelLimit(input);
  if (!decodeHeic) decodeHeic = require('heic-decode');
  const { data, width, height } = await decodeHeic({
    buffer: fs.readFileSync(input),
  });
  return {
    data: Buffer.from(data.buffer, data.byteOffset, data.byteLength),
    info: { width, height, channels: 4 },
  };
}

/**
 * 解码为未压缩像素（缩略图路径使用）。
 * @returns {Promise<{data: Buffer, info: {width:number,height:number,channels:number}}>}
 */
async function decodeToRaw(input) {
  if (isHeic(input)) {
    return decodeHeicToRaw(input);
  }
  return sharp(input, {
    failOnError:      false,
    limitInputPixels: MAX_INPUT_PIXELS,
    sequentialRead:   true,
  })
    .rotate()
    .raw()
    .toBuffer({ resolveWithObject: true });
}

/**
 * 创建 sharp 处理链（decode / export 路径使用）。
 * HEIC 分支返回 raw 输入实例；其他格式保持文件输入 + 自动转正。
 * @returns {Promise<import('sharp')>}
 */
async function createPipeline(input) {
  if (isHeic(input)) {
    try {
      const { data, info } = await decodeHeicToRaw(input);
      return sharp(data, { raw: info });
    } catch (error) {
      // 交给 sharp 原生路径重试，让错误信息保持原有的可诊断性
      // （例如文件损坏 / 非 HEVC 的 HEIF）。
      return sharp(input, {
        failOnError:      false,
        limitInputPixels: MAX_INPUT_PIXELS,
        sequentialRead:   true,
      }).rotate();
    }
  }
  return sharp(input, {
    failOnError:      false,
    limitInputPixels: MAX_INPUT_PIXELS,
    sequentialRead:   true,
  }).rotate();
}

module.exports = { isHeic, decodeToRaw, createPipeline };
