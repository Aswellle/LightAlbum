# ADR-013：library:changed 的局部刷新与 v7 排序索引

## Context

### 事件

Rust 侧 `library:changed` 的 `added` / `modified` / `removed` 携带的是**文件
路径**，而前端实体与集合都以 `photo_id` 为键。前端无法建立这个映射，因此
只能把所有已加载分页整体失效重取。

深度滚动后（例如已加载 40 页）一次 watcher 事件就会触发 40 次分页请求，
在十万级图库上是明显的抖动与流量浪费。

### 排序索引

`ORDER BY file_name` 需要大小写不敏感，并需要 `id` 作为稳定次级键
（同名文件的分页不能重复或漏项）。原有的 `idx_photos_file_name` 是单列且
没有 `id`，keyset 分页条件 `(file_name > ?) OR (file_name = ? AND id > ?)`
无法完全走索引。

## Decision

### 事件处理

1. 新增命令 `photos_resolve_paths(paths)`，一次 `IN (...)` 把路径批量解析成
   `{ id, filePath, isDeleted }`；
2. 事件在 **200ms 窗口内合并**（连续的文件变化只触发一次解析）；
3. 按合并结果做局部更新：
   - `removed` 对应的实体与集合条目直接移除；
   - `modified` 只失效对应照片的详情缓存；
   - `added` 才让当前挂载视图重取首页（顺序/总数只能由后端重算）；
   - `stats` / `folders` 仍然失效（聚合值确实变了）。
4. 兜底：路径数超过 2000、解析失败、或检测到 revision 缺口时，退回整表刷新。

### 索引

v7 迁移新增：

```sql
CREATE INDEX idx_photos_deleted_file_name_id
    ON photos(is_deleted, file_name COLLATE NOCASE, id);
```

`is_deleted` 放在**最前面**是实测结论：几乎所有列表查询都带 `is_deleted = 0`，
把它作为索引前缀，SQLite 才能「先定位到未删除的行，再按索引顺序读取」；
否则它会选择 `idx_photos_not_deleted` 然后用 `TEMP B-TREE` 排序
（10 万行时 `EXPLAIN QUERY PLAN` 里能看到 `USE TEMP B-TREE FOR ORDER BY`）。

同时 `ORDER BY`、游标比较、索引三处使用**同一个** collation
（`file_name COLLATE NOCASE`）——只改其中一处会让分页顺序与排序不一致。

## Alternatives

- **把 photo_id 直接放进事件**：需要扫描线程与 watcher 在 emit 前查库，
  在批处理路径上增加一次往返；且删除事件发生时记录可能已经不存在。
  前端批量解析更简单，也更容易合并。
- **前端按路径本地匹配**：`PhotoEntity` 没有 `filePath` 字段（F-05 精简投影
  刻意去掉了它），加回来会让每页多传一个长字符串。
- **完全移除 invalidateQueries**：会破坏顺序与总数的正确性。本方案只把
  「整表重取」降级为「首页重取 + 局部更新」，兜底路径保留。
- **索引不带 is_deleted**：实测会退化为临时排序，见上。

## Consequences

- 事件处理多一次 IPC（`photos_resolve_paths`），但只在 200ms 合并窗口结束时
  发生一次，远少于原来的 N 次分页请求。
- 新增照片时首页仍会重取一次（无法避免：新照片可能插入任意位置）。
- v7 索引会让写入稍慢（每次 INSERT/UPDATE 多维护一个索引），换取排序查询
  不再需要临时 B 树。

## Security

不涉及权限边界变化。`photos_resolve_paths` 只返回 `id` / `path` /
`isDeleted`，不返回任何私密相册专属内容；它也不接受任何过滤参数，
无法用来枚举照片。

## Testing

- `src/__tests__/data/eventRouter.test.ts`：合并窗口只解析一次、只失效受影响
  实体、removed 实体被移除、解析失败退化为整表刷新（4 项）。
- `src-tauri/tests/data_integrity_test.rs`：`EXPLAIN QUERY PLAN` 断言使用
  复合索引且不出现 `TEMP B-TREE`；大小写不敏感排序；同名文件的 keyset
  分页无重复无遗漏。
- `src-tauri/tests/schema_migration_test.rs`：v7 幂等、v6 无损升级、
  索引与锁定表存在。
