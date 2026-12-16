# 全仓质量审计记录

本目录记录 LightAlbum 的长期审计制度与逐轮结果。它与既有专项文档并存且不替代它们：

- `docs/implementation/ocr-search-implementation-audit.md`（OCR 专项）
- `docs/implementation/ocr-search-benchmark.md`
- `docs/implementation/ocr-model-and-runtime-notices.md`
- `docs/performance-baseline.md`
- `docs/RELEASE.md` / `SECURITY.md`

## 目录

| 文件 | 用途 |
|---|---|
| `audit-YYYY-MM-DD.md` | 每一轮具体审计：基线、发现、历史复查、修复、测试执行记录 |
| `open-findings.md` | 当前仍然存在或延期处理的问题 |
| `coverage.md` | 模块 / 文件覆盖状态（审阅 / 仅测试覆盖 / 未复审） |

## 审计制度

1. **先发现工具与 Skills**：列出本机可用 Skills（读取 `SKILL.md`）与审计工具；未安装或未执行的项必须如实标注，不能写为已执行。
2. **基线先行**：记录 `git status --short`、分支、HEAD、四处版本、数据库 schema 版本、工作树状态；未提交的用户修改必须保留。
3. **按信任边界审计**：优先文件系统授权与删除、私密相册（命令层 / 数据层 / 资源协议三层）、图片解码与缓存、sidecar 协议、SQLite 迁移与事务、OCR 隐私与模型完整性、依赖供应链。
4. **证据优先**：每个发现给出文件:行、触发条件、根因、影响、复现方式；未验证的推断标为 Likely/Unverified，不冒充 Confirmed。
5. **最小修复 + 回归测试**：修复根因，不扩大文件访问范围、不关闭校验、不删测试；高风险模块的修改必须附专门回归测试。
6. **独立复审**：修复完成后重新审查完整 diff（IPC 契约、前后端调用、并发、迁移兼容、隐私边界），再运行完整检查与测试。
7. **如实记录**：PASS / FAIL / BLOCKED / SKIPPED / NOT RUN 逐项记录；不把未执行写成通过。
8. **提交与推送**：修复按主题拆分为独立提交（提交头英文 `type(scope): summary`，正文中文）；推送需要用户明确授权。

## 历史轮次

| 日期 | 文档 | 概要 |
|---|---|---|
| 2026-12-17 | [audit-2026-12-17.md](audit-2026-12-17.md) | 首次全仓审计：修复 la-photo 能力跨隐私转换漏洞（P1）、OCR 字典文件校验缺失、unmaintained YAML 依赖、删除相册残留锁定行；登记 sharp 依赖等高危/延期项 |
