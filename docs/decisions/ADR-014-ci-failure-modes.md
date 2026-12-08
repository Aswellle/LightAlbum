# ADR-014：CI 反复失败的两个根因与处置

## Context

推送几乎每次都会出现 CI 失败，且失败项与当次改动内容无关。翻查历史记录，
失败集中在两类，各自都有明确的机制，而不是偶发的网络抖动：

### 一、打包后 sidecar 在 Linux/macOS 上必然崩溃

`sidecar/test/packaged.js` 在 CI（Linux x64）上报 `timeout waiting for reply
to ping`，超时 30 秒后失败。二进制存在、大小正常（79.1 MB），说明 pkg 打包
本身成功。

真正的原因在 `sidecar/scripts/bundle.js`：它把 sharp 的 vendor 目录**拍平**了。

sharp 的原生模块在编译时写死 RPATH（见 `sharp/binding.gyp`）：

```
Linux:  -Wl,-rpath,'$ORIGIN/../../vendor/<vips>/<platform>-<arch>/lib'
macOS:  -Wl,-rpath,'@loader_path/../../vendor/<vips>/<platform>-<arch>/lib'
```

`$ORIGIN` / `@loader_path` 是 `sharp-<platform>.node` 所在目录
（`sharp/build/Release`），因此运行时它按 `../../vendor/8.14.5/linux-x64/lib`
去找 libvips。而 bundle.js 把库拷到了 `vendor/lib`，层级被抹掉，dlopen 失败。

失败表现极具误导性：`sharp` 在 `require` 阶段抛错，进程立刻退出，**stdout
一行都不写**。测试端只看到「没有响应」，于是报超时——看起来像进程卡死，
实际是进程启动即死。更糟的是 `packaged.js` 当时对 stderr 调用了 `resume()`
把它丢弃，真实错误信息完全没有留下。

Windows 不受影响：它的加载器先查模块所在目录，`.dll` 就躺在
`build/Release` 旁边。所以这个 bug 只在 Linux/macOS 上暴露，本地 Windows
开发时怎么跑都是绿的。

### 二、依赖审计随上游公告变红

`cargo audit` 与 `pnpm audit` 的结论取决于 RustSec / npm 的**外部实时公告
库**，与这次推送改了什么无关。2026-12-07 的失败就是实例：`serde_json
1.0.150` 在 2026-12-06 被披露两个漏洞，第二天所有推送的 CI 都红，包括
只改了 Rust 代码的那次。

这类失败有三个特征，都指向「不该挂在 push 路径上」：

- 修复动作是升级依赖，与当前改动无关；
- 同一条公告会让此后每一次推送都失败，直到有人专门处理；
- 深夜发布公告时无人值守，失败会累积。

历史上这个检查被反复增删：2026-09 因 npmmirror 不支持 audit 端点而移除，
2026-12 又以 E-03 的名义加回。加回时把「必须有失败能力」理解成了「必须
挂在每次 push 上」，于是同一个问题换了个形式复发。

## Decision

### 打包布局

1. `bundle.js` 保留 `vendor/<vips>/<platform>/` 的完整层级，不再拍平。
2. 按目标平台选择 vendor 目录（`win32-x64` / `darwin-x64` /
   `darwin-arm64v8` / `linux-x64`，与 `sharp/lib/platform.js` 的命名规则
   一致），跨平台混用时立即失败。
3. 打包前清空 `binaries/sharp`，避免上一次的旧布局被误认为本次产物。
4. 打包后校验 RPATH 指向的目录确实存在。

### 测试

1. `packaged.js` 收集子进程 stderr，并把它拼进错误信息；进程退出时立即
   失败，而不是等满 30 秒。
2. 新增静态断言：暂存目录里必须存在 `vendor/<vips>/<platform>/lib`。
   即使当前平台的加载器恰好不受影响（Windows），布局错了也要让测试失败。

### 安装版升级路径

`SidecarHandle::resolve_runtime` 原本只比较二进制大小来决定是否重新暂存。
旧版本拍平布局的用户升级后，二进制大小可能相同，于是会继续复用那个在
Linux/macOS 上必然崩溃的运行时。现在同时校验布局，不一致就重拷。

### 审计

把 `cargo audit` / `pnpm audit` 移到独立的 `audit.yml`，按「什么时候真的
需要审计」触发：

- 依赖清单或锁文件变化时（真正可能引入漏洞的改动，合并前拦住）；
- 每天定时扫一次（上游新公告在没有代码改动时也能被发现）；
- 手动触发；
- 发行流程显式调用（发布是对外承诺，依赖必须干净）。

失败能力没有被削弱：真的引入高危依赖时这个 workflow 会红。它只是不再拿
外部状态去否决与依赖无关的推送。

## Alternatives

- **把 `packaged.js` 的断言放宽/跳过**：等于承认打包坏了也能过，正是
  E-02 想防的事。拒绝。
- **在 Linux 上设置 `LD_LIBRARY_PATH` 兜底**：掩盖布局错误，且安装到用户
  机器上时没有这个变量。只在 linuxdeploy 打包 AppImage 时用，不能作为
  运行时依赖。
- **把 audit 降级为 warning（`continue-on-error`）**：告警会被忽略，等于
  移除检查。
- **审计仍挂在 push 上，但允许失败**：与降级同义。
- **把 job 名改掉以反映内容变化**：分支保护的必需检查按字符串精确匹配，
  改名会让它们永远停在 expected。保留原名并加注释说明。

## Consequences

- `binaries/sharp` 的体积略增（`lib/` 之外多了 `versions.json` 等），但
  这是 sharp 运行时所必需的。
- 依赖漏洞的发现会晚最多一天（定时任务），除非改动触及锁文件。发行前
  仍会强制审计。
- 新增的 `audit.yml` 需要出现在分支保护的必需检查之外——它按路径触发，
  不保证每次都有，不适合作为必需项。

## Testing

- `sidecar/test/packaged.js`：布局断言 + stderr 诊断 + 真实二进制端到端。
- `src-tauri/src/thumbnail/sidecar.rs`：`versioned_vendor_layout_is_detected`、
  `flattened_vendor_layout_forces_a_restage`。
- CI 实测：`Packaged sidecar test` 在 Linux runner 上通过（此前超时）。
