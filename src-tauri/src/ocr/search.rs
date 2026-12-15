// src-tauri/src/ocr/search.rs
//
// OCR 结果检索。
//
// - 3 个字符及以上的查询优先走 FTS5 trigram；1–2 个字符（中文短词常见）
//   回退 instr()。FTS 表不可用时全部走 instr()，应用仍可启动。
// - 所有查询都通过 photos 主表并复用 PRIVATE_EXCLUSION：
//   私密相册照片即使仍有 OCR 行，也不会出现在全局结果里。
// - 结果分页仍由 query_paged 的 keyset 游标负责，这里只提供 WHERE 片段。

use rusqlite::{params, Connection, OptionalExtension, ToSql};

use crate::db::search::private_exclusion;
use crate::error::Result;

/// FTS5 表是否可用（迁移时创建失败会退回 instr）。
pub fn fts_available(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'photo_ocr_fts')",
        [],
        |row| row.get::<_, i64>(0),
    )
    .map(|v| v != 0)
    .unwrap_or(false)
}

fn fts_phrase(query: &str) -> String {
    format!("\"{}\"", query.replace('"', "\"\""))
}

/// 构造 `query_paged` 使用的 OCR 条件。
///
/// `next_index` 是下一个绑定参数序号（从 1 开始）。
/// 返回 `(SQL 片段, 绑定值)`；空查询返回 None。
pub fn build_condition(
    conn: &Connection,
    query: &str,
    next_index: usize,
) -> Option<(String, Box<dyn ToSql>)> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    if fts_available(conn) && trimmed.chars().count() >= 3 {
        Some((
            format!(
                "p.id IN (SELECT o.photo_id FROM photo_ocr o \
                 INNER JOIN photo_ocr_fts ON photo_ocr_fts.rowid = o.id \
                 WHERE photo_ocr_fts MATCH ?{next_index} AND o.status = 'done')"
            ),
            Box::new(fts_phrase(trimmed)),
        ))
    } else {
        Some((
            format!(
                "p.id IN (SELECT photo_id FROM photo_ocr \
                 WHERE status = 'done' AND instr(lower(text), lower(?{next_index})) > 0)"
            ),
            Box::new(trimmed.to_string()),
        ))
    }
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrSnippet {
    pub photo_id: String,
    pub file_name: String,
    pub snippet: String,
}

/// 搜索建议：直接返回若干条 OCR 命中片段（不做分页）。
pub fn suggestions(conn: &Connection, query: &str, limit: usize) -> Result<Vec<OcrSnippet>> {
    let trimmed = query.trim();
    if trimmed.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let excl = private_exclusion(conn);
    let use_fts = fts_available(conn) && trimmed.chars().count() >= 3;
    let sql = if use_fts {
        format!(
            "SELECT o.photo_id, p.file_name, o.text
             FROM photo_ocr o
             INNER JOIN photo_ocr_fts ON photo_ocr_fts.rowid = o.id
             INNER JOIN photos p ON p.id = o.photo_id
             WHERE photo_ocr_fts MATCH ?1 AND o.status = 'done'
               AND p.is_deleted = 0 AND {excl}
             ORDER BY p.created_at DESC
             LIMIT ?2"
        )
    } else {
        format!(
            "SELECT o.photo_id, p.file_name, o.text
             FROM photo_ocr o
             INNER JOIN photos p ON p.id = o.photo_id
             WHERE o.status = 'done'
               AND instr(lower(o.text), lower(?1)) > 0
               AND p.is_deleted = 0 AND {excl}
             ORDER BY p.created_at DESC
             LIMIT ?2"
        )
    };
    let mut stmt = conn.prepare(&sql)?;
    let key = if use_fts {
        fts_phrase(trimmed)
    } else {
        trimmed.to_string()
    };
    let rows = stmt.query_map(params![key, limit as i64], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    })?;
    let needle = trimmed.to_lowercase();
    let mut out = Vec::new();
    for row in rows {
        let (photo_id, file_name, text) = row?;
        let Some(text) = text else { continue };
        if let Some(snippet) = make_snippet(&text, &needle) {
            out.push(OcrSnippet {
                photo_id,
                file_name,
                snippet,
            });
        }
        if out.len() >= limit {
            break;
        }
    }
    Ok(out)
}

fn make_snippet(text: &str, needle_lower: &str) -> Option<String> {
    let lower = text.to_lowercase();
    let pos = lower.find(needle_lower)?;
    if !text.is_char_boundary(pos) {
        return None;
    }
    let start = floor_char_boundary(text, pos.saturating_sub(48));
    let end = ceil_char_boundary(text, (pos + needle_lower.len() + 96).min(text.len()));
    Some(
        text[start..end]
            .replace('\n', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// 为少量命中照片生成受长度限制的文字片段。
pub fn snippets(
    conn: &Connection,
    query: &str,
    photo_ids: &[String],
    limit: usize,
) -> Result<Vec<OcrSnippet>> {
    let query = query.trim();
    if query.is_empty() || photo_ids.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let ids: Vec<&String> = photo_ids.iter().take(50).collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = (0..ids.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let excl = private_exclusion(conn);
    let sql = format!(
        "SELECT o.photo_id, p.file_name, o.text
         FROM photo_ocr o
         INNER JOIN photos p ON p.id = o.photo_id
         WHERE o.photo_id IN ({placeholders})
           AND o.status = 'done' AND p.is_deleted = 0 AND {excl}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut values: Vec<&dyn ToSql> = Vec::with_capacity(ids.len() + 1);
    values.push(&query);
    for id in &ids {
        values.push(id);
    }
    let rows = stmt.query_map(values.as_slice(), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    })?;

    let needle = query.to_lowercase();
    let mut out = Vec::new();
    for row in rows {
        let (photo_id, file_name, text) = row?;
        let Some(text) = text else { continue };
        let lower = text.to_lowercase();
        let Some(pos) = lower.find(&needle) else {
            continue;
        };
        // 注意：to_lowercase 可能改变字节长度；用字符边界兜底。
        if !text.is_char_boundary(pos) {
            continue;
        }
        let start = pos.saturating_sub(48);
        let end = (pos + needle.len() + 96).min(text.len());
        let start = floor_char_boundary(&text, start);
        let end = ceil_char_boundary(&text, end);
        let snippet: String = text[start..end]
            .replace('\n', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        out.push(OcrSnippet {
            photo_id,
            file_name,
            snippet,
        });
        if out.len() >= limit {
            break;
        }
    }
    Ok(out)
}

fn floor_char_boundary(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_char_boundary(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// 判断 OCR 表是否为空（供状态接口区分「未启用」与「已启用无结果」）。
pub fn has_any(conn: &Connection) -> bool {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM photo_ocr)", [], |row| {
        row.get::<_, i64>(0)
    })
    .map(|v| v != 0)
    .unwrap_or(false)
}

/// 读取一张照片的 OCR 文本（供私有相册外的调试/测试使用）。
pub fn get_text(conn: &Connection, photo_id: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT text FROM photo_ocr WHERE photo_id = ?1 AND status = 'done'",
            params![photo_id],
            |row| row.get(0),
        )
        .optional()?)
}
