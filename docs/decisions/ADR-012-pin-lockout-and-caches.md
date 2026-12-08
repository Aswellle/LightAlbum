# ADR-012：PIN 锁定持久化、统计缓存与实体索引

## Context

三处彼此独立的问题被一并处理，因为它们都涉及「进程内状态如何与真实数据
保持一致」：

1. **PIN 暴力破解保护**用进程内的 `HashMap<String, Instant>` 记录失败次数。
   两个缺口：
   - 关掉应用再打开，失败次数清零——暴力破解只要重启即可重置；
   - `album_verify_password` 先检查锁定、放锁，再跑 bcrypt（约 300ms），
     最后才累加失败次数。这段时间里并发请求都能通过前置检查。

2. **`library_stats`** 是 7 条全表聚合，侧边栏与统计面板都会调用。图库不变时
   反复执行纯属浪费（10 万行约 60–120 ms）。

3. **`photoEntityStore`** 每次 mutation 都 `{ ...byId }` 复制整个键集合。
   10 万实体下实测 `patch()` 84 ms，连续 100 次 8.1 秒——滚动时主线程直接卡死。

## Decision

### PIN 锁定

- 失败计数与锁定截止时间落进 `private_album_lockout` 表（v7 迁移），
  用绝对 Unix 秒而非 `Instant`，重启后仍然有效；
- 整个「读状态 → bcrypt → 写状态」过程持有**按相册的** `tokio::sync::Mutex`，
  同一相册的验证严格串行，不同相册互不影响；
- 成功后只清除该相册的记录。

### 统计缓存

- `StatsCache` 以图库 revision 为键缓存 `LibraryStats`；
- revision 由所有改变图库数据的批次推进（扫描、watcher、写操作），因此缓存
  自然失效，不需要手动 invalidate；
- 计算在锁外执行，避免持锁上百毫秒阻塞其它统计请求；
- 只写入不旧于当前缓存的结果，防止迟到的旧计算结果覆盖新值。

### 实体索引

- `byId` 从 `Record<string, PhotoEntity>` 改为 `Map<string, PhotoEntity>`，
  mutation 就地增删改，不再复制；
- 实体对象本身仍不可变：`patch()` 生成新对象替换旧值，订阅单个 id 的组件
  靠引用比较正常工作；
- 整体变化信号改由 `version` 计数器提供；需要「任意实体变了」的消费者
  订阅 `version`。

实测（`tests/bench/entity_store.bench.ts`，10 万实体）：

| 操作 | 改前 | 改后 |
| --- | --- | --- |
| `upsertMany(100)` | 81 ms | 0.024 ms |
| `patch(id)` | 84 ms | 0.002 ms |
| `patch × 100` | 8160 ms | 0.101 ms |
| `removeMany(100)` | 83 ms | 0.017 ms |

## Alternatives

- **PIN 状态写进 settings.json**：那是用户可编辑的配置，安全性依赖用户不改它；
  且并发写与损坏处理都要另写一套。数据库表天然支持原子更新。
- **统计缓存用定时过期**：图库不变时仍会周期性重算，且变化后最长要等一个
  周期才更新。revision 方案两者都解决。
- **实体存储用 immer**：引入新依赖，且每次 mutation 仍要遍历 proxy 生成新
  对象；对 10 万实体不划算。
- **保留 Record 但用 Object.assign 复用对象**：`Object.keys`/展开仍然 O(N)，
  无法解决根因。

## Consequences

- `byId` 是可变 Map，**不能**把它放进 React state 或 memo 依赖（引用不变）。
  这一点写在 `photoEntityStore.ts` 的文件头与各 selector 注释里。
- v7 迁移会创建新索引与表；旧库升级前已有 WAL checkpoint + 备份机制。
- 统计缓存意味着 `search_stats` 在 revision 不变时返回同一份对象副本。

## Security

PIN 锁定持久化直接消除「重启即重置」的绕过路径；按相册串行化消除并发绕过。
两者都不改变 bcrypt work factor（仍为 12）。

## Testing

- `src-tauri/src/auth/lockout.rs`：阈值、指数退避、按相册隔离、成功后清除、
  跨连接（模拟重启）保留。
- `src-tauri/src/db/stats_cache.rs`：同 revision 复用、新 revision 重算、
  旧 revision 不覆盖新缓存、手动失效。
- `tests/bench/entity_store.bench.ts`：可重复的实体更新基准。
