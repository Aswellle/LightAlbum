# 依赖审计白名单

`pnpm audit`（前端）、`cargo audit`（Rust）、`npm audit`（sidecar）里**已知、暂时无法
立即修复**的公告记在这里。每一条必须写明：影响范围、为什么不马上修、处理期限。

到期没有处理的，下一位维护者应当把对应的审计改回阻断，或者在这里重新评估并写明理由。

## sidecar：sharp 0.32.6（高危，只报告、不拦截）

- **公告**（2026-12-20 `npm audit --audit-level=high` 的输出）：
  - `GHSA-f88m-g3jw-g9cj`：libvips 的 CVE-2026-33327、CVE-2026-33328、CVE-2026-35590、
    CVE-2026-35591
  - `GHSA-rgj7-g3m4-5g8c`：libheif 的 `GHSA-g89c-p67h-r497`、`GHSA-2jg2-4ch7-h545`
  - `GHSA-wq5f-xc86-pv6w`：librsvg 的 CVE-2026-96889
- **修复版本**：sharp 0.35.6（npm 标为 breaking change）。
- **影响范围**：sidecar 进程（`sharp-worker`）里 HEIC / RAW / SVG 等格式的解码。输入是
  用户图库里的文件，恶意构造的图片可能让 sidecar 进程崩溃或被利用。sidecar 以当前
  用户权限运行，只读原图、只写缩略图目录；常规格式（JPEG / PNG / WebP）不经过它。
- **为什么不马上修**：sharp 从 0.33 起原生库不再放在 `sharp/build` 与 `sharp/vendor`，
  改成按平台拆分的可选依赖（`@img/sharp-*`）。sidecar 的打包（`sidecar/package.json`
  的 `pkg.assets`、`sidecar/scripts/bundle.js`）和 Rust 侧的运行时定位
  （`src-tauri/src/thumbnail/sidecar.rs` 的 `resolve_runtime`、`sharp_layout_matches`）
  都是按旧布局写的。本次专项里 0.35.6 在 Windows 上通过了 `node test/smoke.js`，
  macOS / Linux 上的新布局没有验证过。
- **处理期限**：2027-01-31 之前完成升级（Windows / macOS / Linux 的打包各验证一次，
  发布流程里的 sidecar 构建要跟着改），然后删除本条，并去掉
  `.github/workflows/audit.yml` 里 sidecar 这一项的 `continue-on-error`。

## sidecar：semver 7.0.0 – 7.8.5（中危，不影响阻断）

- **公告**：`GHSA-rfgr-cjwv-66j6`，范围解析里的正则拒绝服务。
- **来源**：sharp 0.32.6 的运行时依赖（`npm ls semver`）；打包工具 `@yao-pkg/pkg` 的
  依赖链里也是同一个版本。没有单独评估它的实际影响。
- **为什么不单独处理**：workflow 按高危及以上阻断，它不会让审计变红；随 sharp 升级
  一起消失。
- **处理期限**：同上，2027-01-31。
