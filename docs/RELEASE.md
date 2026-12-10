# Release Guide

> 发行系统使用**不可变发行账本**模型：一个版本号 = 一个 commit = 一个 Release，已发布的 Release / Tag 永不改写。
> 这些约束由 GitHub 侧的 Tag Ruleset、Immutable Releases 与 `release` environment 强制执行；此处只描述可执行流程。

## Versioning

四个文件必须一致，由 `pnpm version:check` 校验：

| 文件 | 字段 |
|---|---|
| `package.json` | `"version"` |
| `src-tauri/tauri.conf.json` | `"version"` |
| `src-tauri/Cargo.toml` | `[package] version` |
| `src-tauri/Cargo.lock` | `[[package]] light-album` 的 `version` |

只改 `package.json`，其余由脚本同步（禁止手改，容易漏 `Cargo.lock`）：

```bash
# 先同步 Tag 历史：版本递增以「已占用 Tag」为基准，不是 package.json
git fetch origin --tags --prune

pnpm version:bump           # 默认 patch：从最近的 Tag 推导（0.7.1 → 0.7.2）
pnpm version:bump patch     # 同上，显式写法
pnpm version:bump minor     # 只有 version-policy.json 有精确授权时才成功
pnpm version:bump major     # 0.x 阶段即 1.0.0，需要 kind: "stable" 授权
pnpm version:set 0.7.2      # 指定候选版本；同样受政策约束，不是后门
pnpm version:check          # 四处版本 + 发行说明一致性（不读 Tag）
pnpm version:policy:check   # 当前候选版本是否符合递增政策（需要完整 Tag）
```

### 版本号语义

规则由 `scripts/version-policy.mjs` 实现，本地脚本、发行预检、发行演练与
Tag 触发的 CI 共用同一套判断。

#### 0.x：Patch 是常规发行单位

**在 0.x 阶段，PATCH 表示「下一次向用户交付的常规产品更新」，不只是 bugfix。**
新功能、体验优化、性能提升、安全修复、重构、依赖升级——全部走 Patch。

| 更新内容 | 版本递增 | 是否需要授权 |
|---|---|---|
| Bug / 安全 / 性能 / UI 改进 | Patch | 否 |
| 新增小功能或完整用户功能 | Patch | 否 |
| 内部重构、依赖更新 | Patch | 否 |
| 完成明确产品里程碑 | Minor | **是** |
| 正式进入稳定产品阶段 | 0.x → 1.0.0 | **是** |

不得按功能数量、代码行数、提交数量或开发任务规模自动升 Minor。
「攒了一批功能」不是升 Minor 的理由——这正是 0.4 → 0.7 每一跳都跨次版本号
所暴露的问题。

#### 0.x：Minor 需要精确授权

`0.y.z → 0.(y+1).0` 必须同时满足：

1. 目标版本 patch 为 `0`，且是当前 Minor 的直接后继。
2. 与最近已占用 Tag 之间没有其他未处理的稳定版本。
3. `version-policy.json` 中存在 `fromVersion` / `toVersion` / `kind: "minor"`
   完全匹配的授权记录。
4. 记录包含里程碑名称、理由、审批链接、审批人、日期，且不是占位文本。

JSON 记录只证明仓库里有一项具体、可审计的决策。**它不能证明 PR 获得了真实
审批**——那必须靠 Branch Protection / Ruleset 对 `version-policy.json` 启用
Required Review。不要以为写一条 JSON 就等于审批完成。

#### 0.x → 1.0.0：独立稳定阶段转换

目标只能是 `1.0.0`，必须存在 `kind: "stable"` 的精确授权。`0.x → 1.1.0` 被拒绝。
`1.0.0` 不能当作普通功能发行或「开发到某个数字」的自然结果。

#### 1.x 起：严格 SemVer

| 变更 | 允许的版本变化 |
|---|---|
| 向后兼容的修复 | Patch +1 |
| 向后兼容的新功能 | Minor +1，Patch 归零 |
| 破坏兼容的变更 | Major +1，Minor / Patch 归零 |

1.x 不再套用 0.x 的「功能都走 Patch」策略。

#### 任何阶段：禁止跳号

候选版本必须是最近已占用稳定 Tag 的**合法直接后继**。版本按整数比较，
`0.7.10 > 0.7.9`；字符串排序被视为实现缺陷。

| 最近 Tag | 候选 | 结果 |
|---|---|---|
| `v0.7.1` | `0.7.2` | 允许 |
| `v0.7.1` | `0.7.3` | 拒绝：跳过 `0.7.2` |
| `v0.7.9` | `0.7.10` | 允许 |
| `v0.7.9` | `0.8.0` | 仅在有精确 Minor 授权时允许 |
| `v0.7.9` | `0.8.1` | 拒绝：Minor 转换必须从 `.0` 开始 |
| `v0.7.9` | `1.0.0` | 仅在有 Stable 授权时允许 |
| `v1.0.1` | `1.1.0` | 允许（严格 SemVer） |
| `v1.0.1` | `1.2.0` | 拒绝：跳过 `1.1.0` |

### Tag 是版本占用的事实来源

已存在的 Tag 一律视为已占用，即使 Release workflow 失败、Draft 资产不完整、
Release 尚未 Publish。原因见开头的不可变发行账本模型：Tag 一旦推送就不该移动，
因此同一版本号不能再被另一个 commit 使用。

`version:bump` 从最近的 Tag 推导，而不是给 `package.json` 加一：
如果 `package.json` 已经是尚未打 Tag 的 `0.7.2`，再 bump 一次会提示
「已是当前候选」并保持幂等，不会重复消耗版本号。

浅克隆、无 Tag、配置损坏、无法确定唯一基准版本都会失败（fail closed），
不会退回到「按 package.json 猜一个」。

### `version-policy.json`

仓库根目录的授权账本，初始为空：

```json
{ "schemaVersion": 1, "approvedTransitions": [] }
```

需要跨 Minor 时追加一条记录（必须经过 PR 审查）：

```json
{
  "fromVersion": "0.7.9",
  "toVersion": "0.8.0",
  "kind": "minor",
  "milestone": "明确的产品阶段名称",
  "rationale": "说明该版本线代表的产品能力基线，以及为什么不属于普通增量更新。",
  "approvalRef": "https://github.com/Aswellle/LightAlbum/pull/123",
  "approvedBy": "维护者 GitHub 登录名",
  "approvedAt": "YYYY-MM-DD"
}
```

`kind: "stable"` 的记录形状相同，但 `toVersion` 必须是 `1.0.0`。
历史记录保留作审计用途，不会授权其他版本。

## Release process

### 1. Prepare

- 同步 Tag：`git fetch origin --tags --prune`。
- 定版本号：常规发行直接 `pnpm version:bump`（默认 patch）。只有符合上节
  Minor 条件、且已在 `version-policy.json` 记录授权时，才 `pnpm version:bump minor`。
- `CHANGELOG.md`：把 `[Unreleased]` 提升为新版本小节（`## [0.7.2] — YYYY-MM-DD`），条目按 Added / Changed / Fixed 归类。
- 写 `release_notes.md`：**用户视角**的发行说明，按「实现 / 添加 / 修复」分条，不含文件名、组件名、令牌等实现细节——它会被用作 GitHub Release 正文（`--notes-file` **原样**发布）。版式约定：
  - **下载表格放在正文末尾**（最后一个二级标题必须是 `## 下载`）：先读更新内容，再看下载。
  - **不要写指向 Releases 页面的链接**：正文本身就显示在发行页面上。
  - 只描述本版本的代码变动；**不要提及未发布或发布失败的版本**。
  - 前两条由 `pnpm release:preflight` 校验（`scripts/release-notes.mjs` 的 `checkReleaseNotesFormat`）。
- 提交：`chore(release): bump version to X.Y.Z and update CHANGELOG`。

> **版本号不用手改**：`pnpm version:set X.Y.Z`（或 `pnpm version:bump …`）会把
> `package.json` / `tauri.conf.json` / `Cargo.toml` / `Cargo.lock` **与 `release_notes.md`**
> （标题行 + 下载文件名）一起同步到目标版本；`pnpm version:check` 在 `release_notes.md`
> 与四文件不一致时直接失败，避免把上一版的文件名发出去。正文里的历史版本引用不会被改写。

### 2. Release rehearsal（tag 前必须）

版本号写入四个文件后仍然是**暂定**的；tag 才是不可变承诺。必须在拟发布的**同一个 commit** 上先跑一次三平台 release 构建演练，不创建 tag / Release：

```bash
gh workflow run release-rehearsal.yml --ref main
gh run watch <run-id>          # 或打开 Actions 页面
```

演练使用与 `release.yml` 相同的 Windows x64 / macOS Apple Silicon / Linux x64 构建矩阵、sidecar 打包和更新签名，只校验安装包与签名，不发布任何内容。Linux AppImage 步骤会通过 `LD_LIBRARY_PATH` 解析 Sharp 内置的 libvips。

- **演练失败**：在 main 修复并重新运行，继续使用**同一个候选版本号**。此时没有 tag，因此不会产生僵尸版本号，也不需要升版本。
- **演练全绿**：才进入下一步 preflight / tag。
- **禁止用 tag 验证发行构建**。tag 一旦推送就不可移动或复用；若 tag 已推送后才发现构建失败，只能升 patch 版本，并按 0.6.1 / 0.7.1 的先例在 CHANGELOG 记录未发布版本。

### 3. Preflight and tag（不要手写 `git tag`）

```bash
pnpm release:preflight v0.7.2   # tag 格式 · 四处版本一致 · 平台矩阵 · 工作树干净 · 在 main 上 · 版本政策 · Tag 未占用
pnpm release:tag v0.7.2         # 再次 preflight → 创建**附注** tag 并推送 → 触发 Release workflow
```

`release:tag` 会重新执行完整 preflight，因此不存在「先通过检查、再改代码打 Tag」
的窗口。脚本是 create-only：不会删除、覆盖或移动任何已有 Tag。

版本政策是 preflight 的一部分：候选版本不是最近已占用 Tag 的合法直接后继、
Minor / Stable 没有精确授权、Tag 已被占用——任一情况都会失败，且失败发生在
创建 Tag 之前。

参数直接跟在脚本名后（`pnpm release:tag -- v0.7.2` 会把 `--` 原样传给脚本并报错）。

### 4. What the workflow does

```
Checkout（完整历史 + 全部 Tag）
  → Tag 格式 / 四处版本 / 版本政策 + Tag 指向当前 commit   ← 最早阻断非法版本
  → 更新签名密钥 / 不可变与 Draft 状态
  → Full CI (workflow_call) → Dependency audit
  → Create Draft Release (release_id)
  → Build Windows x64 / macOS Apple Silicon / Linux x64（同一 release_id）
  → Verify Assets（三个平台产物 · 更新包与 .sig · latest.json 版本与 URL · 仍为 Draft）
  → release Environment（人工批准）
  → Publish → 不可变
```

版本政策在 **preflight 的第一步**执行，早于任何耗时构建：非法版本不会消耗
三平台构建时间，也不会创建 Draft。GitHub 侧无法用本地脚本替代这道关口——
即使有人绕过 `pnpm release:tag` 直接推送 Tag，workflow 仍会拒绝。

> **发行平台固定为三平台**：Windows x64 / macOS Apple Silicon / Linux x64。
> 不再提供 macOS Intel（`x86_64-apple-darwin`）—— Intel macOS 已不在新系统更新的支持范围内，
> 且该 job 是矩阵里最慢的一条（实测 23m53s vs Apple Silicon 11m23s）。
> `pnpm release:preflight` 会校验这条约束（`scripts/release-platforms.mjs`）：
> 缺少任一保留平台、或重新引入 Intel，都会让预检直接失败。

### 5. Finalize（必须在发布前完成——发布后不可改写）

1. Releases 页面打开 Draft，确认三个平台的资产齐全（命名见文末表格）。
2. 正文**不需要手工替换**：`prepare-release` 用 `--notes-file release_notes.md` 创建 Draft（文件缺失时才退回 `--generate-notes`）。若在创建 Draft 后改过 `release_notes.md`，重跑 workflow 会重新同步正文；Draft 状态允许编辑，一旦 Publish 即不可变。
3. 批准 `release` environment 的 deployment（Actions → 该 run → Review deployments），workflow 完成 Publish。

## GitHub environment settings（必需，一次性）

`release` environment 除了 **Required reviewers**，还必须**允许 tag 部署**。否则 publish 作业会失败：

> Tag "v0.4.0" is not allowed to deploy to release due to environment protection rules.

Settings → Environments → `release` → **Deployment branches and tags** → Edit:

- *Selected branches and tags* → 添加一条 **Tag** 规则，pattern `v*`（推荐，作用域最小）；或
- *All branches*（宽松）。

注意：`Protected branches only` 永远不匹配 tag——这正是默认/常见配置下 tag 发行被拒的原因。Required reviewers 是另一道门，**不能替代**该规则：被规则拒绝的 deployment 根本不会进入等待批准状态。

其余一次性设置（**Immutable Releases**、**Tag Ruleset**）：

- Settings → General → Releases → Enable release immutability（对 v0.2.0+ 生效）。
- Settings → Rules → Rulesets → Target Tag `v*` → Restrict creations、Block force pushes、Restrict updates。

## Failure recovery

| 场景 | 处理 |
|---|---|
| CI 失败 | 修代码 → main → **新版本号**；绝不移动失败的 tag |
| 单平台构建失败（Tag / Commit 未变，Release 仍为 Draft） | Actions → 该 run → **Re-run failed jobs** |
| publish 被 environment 规则拒绝 | 按上节补 tag 规则 → **Re-run failed jobs**（Tag / Commit 未变，允许重跑） |
| Draft 的正文/标题不合格 | Publish 之前用 `gh release edit --notes-file` 或网页编辑 |
| 已发布后发现 bug | 新版本号（0.7.3）→ 新 tag → 新 Release；**禁止**重传资产或改写已发布 Release |

## Code signing

### Windows

Unsigned Windows builds trigger SmartScreen warnings. To sign:
1. Obtain an EV code-signing certificate from a CA (DigiCert, Sectigo, etc.).
2. Add the certificate as GitHub Actions secrets: `WINDOWS_CERTIFICATE` (Base64 PFX) + `WINDOWS_CERTIFICATE_PASSWORD`.
3. Add signing config to `tauri.conf.json` under `bundle.windows.certificateThumbprint` or use environment variables per the Tauri docs.

### macOS

Distributing outside the Mac App Store requires notarization:
1. Enroll in the Apple Developer Program.
2. Create an App ID, provisioning profile, and distribution certificate.
3. Add secrets: `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_PASSWORD`.
4. Configure the `tauri-action` in `release.yml` with the signing environment variables.

## Updater signing（应用内更新）

应用内更新使用 `tauri-plugin-updater`：客户端从
`https://github.com/Aswellle/LightAlbum/releases/latest/download/latest.json`
读取清单，下载更新包，并在安装前用内置的 **minisign 公钥**校验更新包签名（签名值来自 `latest.json`）。
已发布客户端只信任 `src-tauri/tauri.conf.json > plugins.updater.pubkey`，
**公钥一旦随版本发布就不能随意更换**。

### 一次性配置

1. 在可信机器上生成密钥对（私钥绝不提交到仓库）：

   ```bash
   pnpm tauri signer generate -w ~/.tauri/lightalbum.key
   ```

   - `lightalbum.key`：私钥，只用于发行环境；必须离线备份。建议设置密码保护（CI 中通过 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` 提供；未加密则留空）。
   - `lightalbum.key.pub`：公钥，写入 `plugins.updater.pubkey`，随应用发布。

2. 在 GitHub 仓库添加 Actions Secrets：

   | Secret | 内容 |
   |---|---|
   | `TAURI_SIGNING_PRIVATE_KEY` | 私钥文件的**完整内容**（base64 文本；不要只填路径） |
   | `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | 私钥密码；未加密时可不创建该 secret |

3. Release workflow 会把两个 secret 注入 `tauri-action`；缺失时 preflight 直接失败。

### 更新资产与清单

`bundle.createUpdaterArtifacts = true`（Tauri v2 格式）会生成：

| 平台 | 更新包 | 签名 |
|---|---|---|
| Windows | `LightAlbum_x.y.z_x64-setup.exe`（NSIS 安装包本身） | `.exe.sig` |
| macOS | `LightAlbum_x.y.z_aarch64.app.tar.gz` | `.app.tar.gz.sig` |
| Linux | `LightAlbum_x.y.z_amd64.AppImage`（AppImage 本身） | `.AppImage.sig` |

`tauri-action` 会上传这些资产并维护 Draft 中的 `latest.json`，其中：

- `version` 必须与 tag 去掉 `v` 后完全一致；
- `platforms` 至少包含 `windows-x86_64`、`darwin-aarch64`、`linux-x86_64`；
- 每个平台的 `url` 必须是 `https://github.com/<repo>/releases/download/<tag>/<file>`，`signature` 必须是 `.sig` 文件的完整文本（不是 URL）。

tauri-action 默认把 `url` 写成 `https://api.github.com/repos/<owner>/<repo>/releases/assets/<id>`。
该端点对未认证请求按 IP 限流（60 次/小时），而更新客户端不带令牌：重试几次就会
收到 403，界面上只能显示「更新包下载失败」。因此 `verify` 作业在发布前用
`scripts/updater-manifest.mjs` 把清单改写成上面的稳定下载地址并回写 Draft，
再重新下载校验——客户端拿到的必须是改写后的版本。

`verify` 作业会下载 `latest.json` 并逐项校验上述条件；任一平台缺少更新包、签名或
清单条目、或 URL 仍指向 API 资产端点，都会阻止发布。Windows 使用 `installMode: passive`，
并设置 `updaterJsonPreferNsis: true`，确保清单选中 NSIS 而不是 MSI。

### 密钥丢失 / 轮换

- **丢失私钥**：现有客户端无法验证新版本。只能发布一个内置新公钥的新版本，让用户手动安装一次；不要删除旧 Release。
- **轮换密钥**：旧版本客户端仍会拒绝新签名，因此必须始终保留"从 Releases 手动下载"的升级路径。
- **不要为了排障关闭签名校验**：网络问题通过重试解决，签名失败只能重新构建。

### 平台边界

- Windows：NSIS 安装版支持应用内更新；MSI 安装用户需手动升级。
- macOS：Apple Silicon 的 `.app.tar.gz` 支持应用内更新；未签名 / 未公证的构建不能视为可靠的自动升级。
- Linux：仅 AppImage 支持应用内更新；DEB / RPM 用户需手动升级。

## Build artifacts

`bundle.targets = "all"`，产物按 Tauri 默认命名（`{productName}_{version}_{arch}[_{locale}]`，Linux 使用小写包名）：

| 平台 | 产物 |
|------|----------|
| Windows | `LightAlbum_x.y.z_x64-setup.exe`（NSIS）、`LightAlbum_x.y.z_x64_en-US.msi`，另附 `-setup.exe.sig` |
| macOS | `LightAlbum_x.y.z_aarch64.dmg`（Apple Silicon；另附 `.app.tar.gz` 与 `.app.tar.gz.sig`）—— 不再提供 Intel 版本 |
| Linux | `LightAlbum_x.y.z_amd64.AppImage`、`LightAlbum_x.y.z_amd64.deb`、`LightAlbum-x.y.z-1.x86_64.rpm`，另附 `AppImage.sig` |

产物名与资产数量以 `gh release view <tag> --json assets` 的实际列表为准。引入更新签名后，每个平台会额外出现 `.sig` 文件，Release 中还会有 `latest.json`。

## Hotfix releases

For critical fixes (security vulnerabilities, data-loss bugs):
1. Branch from the release tag: `git checkout -b hotfix/0.7.2 v0.7.1`
2. Apply the minimum fix.
3. `pnpm version:bump`（hotfix 也是 patch，不需要写理由）+ CHANGELOG，再 `pnpm release:tag v0.7.2`，push。
4. Merge the hotfix branch back to `main`.

hotfix 的版本递增与普通发行相同：它仍然是 patch。Hotfix 是工作流属性（从已发布
Tag 拉分支、只做最小修复），不是版本号语义——不要因为「紧急」就升 Minor。

注意 `version:bump` 以**最近的 Tag** 为基准，而 hotfix 分支的 Tag 历史可能落后于
main。若 main 上已有更高的 Tag，应显式 `pnpm version:set <下一个 patch>` 并确认
版本政策通过，而不是依赖自动推导。
