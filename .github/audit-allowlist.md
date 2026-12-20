# 依赖审计白名单

`pnpm audit`（前端）、`cargo audit`（Rust）、`npm audit`（sidecar）里**已知、暂时无法
立即修复**的公告记在这里。每一条必须写明：影响范围、为什么不马上修、处理期限。

到期没有处理的，下一位维护者应当把对应的审计改回阻断，或者在这里重新评估并写明理由。

## 当前条目

无。

## 已处理的条目（留作记录）

- **sidecar：sharp 0.32.6**（高危）：libvips / libheif / librsvg 的公告。2026-12-20 升级到
  0.35.6 解决；原生库的目录布局随之改变，打包脚本、Rust 侧的运行时定位与发布流程一起改了，
  见 `sidecar/scripts/bundle.js` 的文件头。
- **sidecar：semver 7.0.0 – 7.8.5**（中危）：随 sharp 升级到 7.8.6 消失。
