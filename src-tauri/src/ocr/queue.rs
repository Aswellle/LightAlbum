// src-tauri/src/ocr/queue.rs
//
// OCR 任务的 DB 驱动队列。
//
// 状态机：
//   pending → processing → done | empty | unsupported | failed
//   failed 可由用户重试回到 pending；processing 超时由调度器恢复为 pending。
//
// 约束：
//   - 全局索引只收录非私密照片（复用 db::search 的 PRIVATE_EXCLUSION）；
//   - 认领与状态迁移都在事务里完成；
//   - 完成写回前重新校验 photos.file_hash，内容变化则重新入队；
//   - OCR empty / unsupported 是合法终态，不参与自动重试。

use rusqlite::{params, Connection, OptionalExtension};

use crate::db::search::private_exclusion;
use crate::error::Result;
use crate::ocr::OCR_ENGINE_ID;

pub const STATUS_PENDING: &str = "pending";
pub const STATUS_PROCESSING: &str = "processing";
pub const STATUS_DONE: &str = "done";
pub const STATUS_EMPTY: &str = "empty";
pub const STATUS_UNSUPPORTED: &str = "unsupported";
pub const STATUS_FAILED: &str = "failed";

pub const MAX_ATTEMPTS: i64 = 3;

#[derive(Debug, Clone)]
pub struct OcrJob {
    pub photo_id: String,
    pub file_path: String,
    pub file_hash: String,
    pub format: String,
    pub attempts: i64,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrCounts {
    pub pending: i64,
    pub processing: i64,
    pub done: i64,
    pub empty: i64,
    pub unsupported: i64,
    pub failed: i64,
    pub total_photos: i64,
}

impl OcrCounts {
    pub fn indexed(&self) -> i64 {
        self.done + self.empty + self.unsupported
    }
}

/// 为整个图库入队（首次启用/重建索引）。只处理非私密且未删除的照片。
///
/// 先把私密照片遗留的 OCR 行清掉：用户可能在 OCR 关闭期间把照片移进私密相册，
/// 重新启用后不能继续保留这些文字索引。
pub fn enqueue_all(conn: &Connection) -> Result<usize> {
    prune_private(conn)?;
    let excl = private_exclusion(conn);
    let tx = conn.unchecked_transaction()?;

    // 内容或引擎版本变化的行重新排队。
    let requeued = tx.execute(
        &format!(
            "UPDATE photo_ocr SET
                status = 'pending', attempts = 0, last_error = NULL,
                next_attempt_at = NULL, queued_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                engine = ?1,
                file_hash = (SELECT p.file_hash FROM photos p WHERE p.id = photo_ocr.photo_id)
             WHERE photo_id IN (
                SELECT p.id FROM photos p WHERE p.is_deleted = 0 AND {excl}
             )
             AND (
                file_hash != (SELECT p.file_hash FROM photos p WHERE p.id = photo_ocr.photo_id)
                OR engine != ?1
             )"
        ),
        params![OCR_ENGINE_ID],
    )?;

    let inserted = tx.execute(
        &format!(
            "INSERT OR IGNORE INTO photo_ocr (photo_id, file_hash, status, engine)
             SELECT p.id, p.file_hash, 'pending', ?1
             FROM photos p
             WHERE p.is_deleted = 0 AND {excl}"
        ),
        params![OCR_ENGINE_ID],
    )?;

    tx.commit()?;
    Ok(requeued + inserted)
}

/// 为扫描/watcher 新增或内容变化的路径入队。
pub fn enqueue_paths(conn: &Connection, paths: &[String]) -> Result<usize> {
    if paths.is_empty() {
        return Ok(0);
    }
    let excl = private_exclusion(conn);
    let now = "strftime('%Y-%m-%dT%H:%M:%SZ','now')";
    let mut total = 0usize;
    for chunk in paths.chunks(400) {
        let placeholders = (0..chunk.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "INSERT INTO photo_ocr (photo_id, file_hash, status, engine, queued_at, updated_at)
             SELECT p.id, p.file_hash, 'pending', ?1, {now}, {now}
             FROM photos p
             WHERE p.file_path IN ({placeholders}) AND p.is_deleted = 0 AND {excl}
             ON CONFLICT(photo_id) DO UPDATE SET
                status = CASE
                    WHEN photo_ocr.file_hash = excluded.file_hash
                         AND photo_ocr.engine = excluded.engine
                         AND photo_ocr.status IN ('done','empty','unsupported')
                    THEN photo_ocr.status
                    ELSE 'pending'
                END,
                file_hash = excluded.file_hash,
                engine = excluded.engine,
                attempts = CASE WHEN photo_ocr.file_hash = excluded.file_hash
                                  AND photo_ocr.engine = excluded.engine
                                THEN photo_ocr.attempts ELSE 0 END,
                last_error = CASE WHEN photo_ocr.file_hash = excluded.file_hash
                                   AND photo_ocr.engine = excluded.engine
                                 THEN photo_ocr.last_error ELSE NULL END,
                next_attempt_at = NULL,
                queued_at = excluded.queued_at,
                updated_at = excluded.updated_at"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut values: Vec<&dyn rusqlite::types::ToSql> = Vec::with_capacity(chunk.len() + 1);
        let engine = OCR_ENGINE_ID;
        values.push(&engine);
        for p in chunk {
            values.push(p);
        }
        total += stmt.execute(values.as_slice())?;
    }
    Ok(total)
}

/// 认领一个 pending 任务并置为 processing。
pub fn claim_next(conn: &Connection) -> Result<Option<OcrJob>> {
    let excl = private_exclusion(conn);
    let tx = conn.unchecked_transaction()?;
    let job = tx
        .query_row(
            &format!(
                "SELECT o.photo_id, p.file_path, p.file_hash, p.format, o.attempts
                 FROM photo_ocr o
                 INNER JOIN photos p ON p.id = o.photo_id
                 WHERE o.status = 'pending'
                   AND p.is_deleted = 0
                   AND {excl}
                   AND (o.next_attempt_at IS NULL OR o.next_attempt_at <= unixepoch())
                 ORDER BY o.queued_at ASC, o.photo_id ASC
                 LIMIT 1"
            ),
            [],
            |row| {
                Ok(OcrJob {
                    photo_id: row.get(0)?,
                    file_path: row.get(1)?,
                    file_hash: row.get(2)?,
                    format: row.get(3)?,
                    attempts: row.get(4)?,
                })
            },
        )
        .optional()?;

    if let Some(ref j) = job {
        tx.execute(
            "UPDATE photo_ocr SET status = 'processing',
                updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
             WHERE photo_id = ?1 AND status = 'pending'",
            params![j.photo_id],
        )?;
    }
    tx.commit()?;
    Ok(job)
}

/// 按 photo_id 入队（照片从私密相册移出后重新进入全局索引）。
pub fn enqueue_photo_ids(conn: &Connection, photo_ids: &[String]) -> Result<usize> {
    if photo_ids.is_empty() {
        return Ok(0);
    }
    let mut paths: Vec<String> = Vec::new();
    for chunk in photo_ids.chunks(400) {
        let placeholders = (0..chunk.len())
            .map(|i| format!("?{}", i + 1))
            .collect::<Vec<_>>()
            .join(", ");
        let mut stmt = conn.prepare(&format!(
            "SELECT file_path FROM photos WHERE id IN ({placeholders})"
        ))?;
        let mut values: Vec<&dyn rusqlite::types::ToSql> = Vec::with_capacity(chunk.len());
        for id in chunk {
            values.push(id);
        }
        let rows = stmt.query_map(values.as_slice(), |row| row.get::<_, String>(0))?;
        for row in rows {
            paths.push(row?);
        }
    }
    enqueue_paths(conn, &paths)
}

/// 相同 file_hash 的既有识别结果（内容去重）。
pub struct SharedResult {
    pub status: String,
    pub text: Option<String>,
    pub line_count: i64,
    pub mean_conf: Option<f64>,
}

pub fn find_shared_result(
    conn: &Connection,
    file_hash: &str,
    exclude_photo_id: &str,
) -> Result<Option<SharedResult>> {
    if file_hash.is_empty() {
        return Ok(None);
    }
    // 只复用公开、未删除照片的既有结果：私密照片即使因为历史原因还留着
    // OCR 行，也不能把它的文字带给别的照片。
    let excl = private_exclusion(conn);
    Ok(conn
        .query_row(
            &format!(
                "SELECT o.status, o.text, o.line_count, o.mean_conf
                 FROM photo_ocr o
                 INNER JOIN photos p ON p.id = o.photo_id
                 WHERE o.file_hash = ?1
                   AND o.photo_id != ?2
                   AND o.status IN ('done','empty')
                   AND p.is_deleted = 0
                   AND {excl}
                 ORDER BY CASE o.status WHEN 'done' THEN 0 ELSE 1 END
                 LIMIT 1"
            ),
            params![file_hash, exclude_photo_id],
            |row| {
                Ok(SharedResult {
                    status: row.get(0)?,
                    text: row.get(1)?,
                    line_count: row.get(2)?,
                    mean_conf: row.get(3)?,
                })
            },
        )
        .optional()?)
}

/// 写回成功/空结果。写回前重新校验照片 hash；
/// 内容已变化时重新入队并返回 `false`。
pub fn finish(
    conn: &Connection,
    job: &OcrJob,
    status: &str,
    text: Option<&str>,
    line_count: i64,
    mean_conf: f32,
) -> Result<bool> {
    let current_hash: Option<String> = conn
        .query_row(
            "SELECT file_hash FROM photos WHERE id = ?1",
            params![job.photo_id],
            |row| row.get(0),
        )
        .optional()?;
    if current_hash.as_deref() != Some(job.file_hash.as_str()) {
        requeue_for_new_hash(conn, &job.photo_id)?;
        return Ok(false);
    }
    // 推理期间照片可能被移进私密相册。清理逻辑可能已经删掉这一行，但这里
    // 再检查一次当前归属：私密照片的 OCR 文本绝不写回全局索引。
    if crate::auth::access::photo_in_private_album(conn, &job.photo_id) {
        conn.execute(
            "DELETE FROM photo_ocr WHERE photo_id = ?1",
            params![job.photo_id],
        )?;
        return Ok(false);
    }
    let text_len = text.map(|t| t.chars().count() as i64).unwrap_or(0);
    conn.execute(
        "UPDATE photo_ocr SET
            status = ?2, text = ?3, text_len = ?4, line_count = ?5,
            mean_conf = ?6, engine = ?7, last_error = NULL,
            indexed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'),
            updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
         WHERE photo_id = ?1",
        params![
            job.photo_id,
            status,
            text,
            text_len,
            line_count,
            f64::from(mean_conf),
            OCR_ENGINE_ID,
        ],
    )?;
    Ok(true)
}

fn requeue_for_new_hash(conn: &Connection, photo_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE photo_ocr SET
            status = 'pending', attempts = 0, last_error = NULL,
            next_attempt_at = NULL,
            queued_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'),
            updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'),
            file_hash = (SELECT file_hash FROM photos WHERE id = ?1),
            engine = ?2
         WHERE photo_id = ?1",
        params![photo_id, OCR_ENGINE_ID],
    )?;
    Ok(())
}

/// 记录一次失败。前两次自动重试（60s / 120s），第三次进入 failed。
pub fn fail(conn: &Connection, job: &OcrJob, error: &str) -> Result<()> {
    let attempts = job.attempts + 1;
    let short: String = error.chars().take(500).collect();
    if attempts < MAX_ATTEMPTS {
        conn.execute(
            "UPDATE photo_ocr SET
                status = 'pending', attempts = ?2, last_error = ?3,
                next_attempt_at = unixepoch() + ?4,
                updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
             WHERE photo_id = ?1",
            params![job.photo_id, attempts, short, 60 * attempts],
        )?;
    } else {
        conn.execute(
            "UPDATE photo_ocr SET
                status = 'failed', attempts = ?2, last_error = ?3,
                updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
             WHERE photo_id = ?1",
            params![job.photo_id, attempts, short],
        )?;
    }
    Ok(())
}

/// 把超时的 processing 恢复为 pending（进程崩溃/强退后）。
pub fn recover_stale(conn: &Connection) -> Result<usize> {
    Ok(conn.execute(
        "UPDATE photo_ocr SET
            status = 'pending',
            updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
         WHERE status = 'processing'
           AND updated_at < strftime('%Y-%m-%dT%H:%M:%SZ','now','-10 minutes')",
        [],
    )?)
}

pub fn retry_failed(conn: &Connection) -> Result<usize> {
    Ok(conn.execute(
        "UPDATE photo_ocr SET
            status = 'pending', attempts = 0, last_error = NULL,
            next_attempt_at = NULL,
            queued_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'),
            updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
         WHERE status = 'failed'",
        [],
    )?)
}

pub fn clear(conn: &Connection) -> Result<usize> {
    Ok(conn.execute("DELETE FROM photo_ocr", [])?)
}

pub fn counts(conn: &Connection) -> Result<OcrCounts> {
    let mut counts = OcrCounts::default();
    let excl = private_exclusion(conn);
    // 计数同样排除私密相册照片：状态数字不能泄露私密照片的数量。
    let mut stmt = conn.prepare(&format!(
        "SELECT o.status, COUNT(*) FROM photo_ocr o
         INNER JOIN photos p ON p.id = o.photo_id
         WHERE p.is_deleted = 0 AND {excl}
         GROUP BY o.status"
    ))?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (status, n) = row?;
        match status.as_str() {
            STATUS_PENDING => counts.pending = n,
            STATUS_PROCESSING => counts.processing = n,
            STATUS_DONE => counts.done = n,
            STATUS_EMPTY => counts.empty = n,
            STATUS_UNSUPPORTED => counts.unsupported = n,
            STATUS_FAILED => counts.failed = n,
            _ => {}
        }
    }
    counts.total_photos = conn.query_row(
        &format!("SELECT COUNT(*) FROM photos p WHERE p.is_deleted = 0 AND {excl}"),
        [],
        |row| row.get(0),
    )?;
    Ok(counts)
}

/// 删除所有属于私密相册的照片的 OCR 数据，返回删除的行数。
///
/// 即使另一张公开照片的 `file_hash` 相同，也不保留私密照片自己的这一行：
/// 公开照片有自己的行，内容相同的结果可以从它那里复用；保留私密照片的行
/// 会让私密照片的文字继续留在 `photo_ocr` / FTS 表里。
pub fn prune_private(conn: &Connection) -> Result<usize> {
    let excl = private_exclusion(conn);
    Ok(conn.execute(
        &format!(
            "DELETE FROM photo_ocr
             WHERE photo_id IN (
                SELECT o.photo_id FROM photo_ocr o
                INNER JOIN photos p ON p.id = o.photo_id
                WHERE NOT ({excl})
             )"
        ),
        [],
    )?)
}
