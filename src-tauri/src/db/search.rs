// src-tauri/src/db/search.rs
//
// 搜索与统计查询
//
// 修复说明（骨架版 SQL 注入漏洞）：
//   骨架版通过字符串拼接构建 WHERE 条件，存在 SQL 注入风险。
//   本版本全部改用 rusqlite params! 绑定参数。
//
// Phase-C（搜索增强）：
//   1. search() 文本搜索改用 search_text 索引列（V5 迁移后可用），
//      将 file_name/camera_make/camera_model 三路 LIKE 合并为单列查询，
//      在 idx_photos_search_text 索引辅助下性能显著提升。
//   2. suggestions() 补全标签路径：返回结构扩展 tags 字段，
//      匹配 tags.name LIKE ?。
//   3. SearchSuggestions 结构体新增 tags: Vec<TagSuggestion> 字段，
//      与 IPC 层 types/ipc.ts 保持对齐。

use crate::db::photo::{row_to_photo_thumb, PhotoPage, PhotoThumb, PHOTO_THUMB_SELECT};
use crate::error::Result;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

/// 非私密相册视图的通用过滤条件。
///
/// 私密相册照片只能通过 `photos_list(album_id=...)` + 会话令牌读取；
/// 全局搜索、标签视图、补全建议与库统计都必须排除它们，否则会绕过
/// `photos_list` 的 SEC-H3 检查。
fn escape_like(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

const PRIVATE_EXCLUSION: &str = "NOT EXISTS (\
    SELECT 1 FROM album_photos ap_priv \
    INNER JOIN albums a_priv ON ap_priv.album_id = a_priv.id \
    WHERE ap_priv.photo_id = p.id \
    AND COALESCE(a_priv.is_private, 0) = 1\
)";

/// 没有私密相册时返回常量真值，跳过每行一次的关联子查询。
///
/// 这条 `NOT EXISTS` 是相关子查询，10 万行图库上单次 COUNT 要多花
/// 60–90 ms；而绝大多数图库根本没有私密相册，此时它的结果恒为真。
/// 先用一条走索引的 `EXISTS` 判断（实测 0.0 ms），没有私密相册就直接
/// 省掉这个条件。
pub fn private_exclusion(conn: &Connection) -> &'static str {
    let has_private = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM albums WHERE COALESCE(is_private, 0) = 1)",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap_or(1);
    if has_private != 0 {
        PRIVATE_EXCLUSION
    } else {
        "1"
    }
}

// Phase-C：标签建议精简结构（避免循环依赖 db::tag）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagSuggestion {
    pub id: String,
    pub name: String,
    pub color: String,
}

// ─────────────────────────────────────────────────────────
//  搜索请求
// ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchQuery {
    pub text: Option<String>,      // 文件名模糊搜索
    pub date_from: Option<String>, // ISO 8601
    pub date_to: Option<String>,
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub has_gps: Option<bool>,
    pub format: Option<String>,
    pub rating: Option<i32>, // 最低评分
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    /// Phase-B（M-12）：按标签 ID 过滤，AND 语义（照片必须包含所有指定标签）
    pub tag_ids: Option<Vec<String>>,
}

// ─────────────────────────────────────────────────────────
//  统计信息
// ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryStats {
    pub total_photos: i64,
    pub total_favorites: i64,
    pub total_albums: i64,
    pub total_size_bytes: i64,
    pub format_distribution: Vec<FormatCount>,
    pub camera_distribution: Vec<CameraCount>,
    pub date_range: DateRange,
    pub monthly_counts: Vec<MonthCount>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormatCount {
    pub format: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraCount {
    pub camera: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DateRange {
    pub earliest: Option<String>,
    pub latest: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonthCount {
    pub month: String, // "YYYY-MM"
    pub count: i64,
}

// ─────────────────────────────────────────────────────────
//  搜索实现
// ─────────────────────────────────────────────────────────

/// 全文搜索（参数化查询，安全版本）
pub fn search(conn: &Connection, q: &SearchQuery) -> Result<PhotoPage> {
    let limit = q.limit.unwrap_or(200).min(1000);

    let mut conds: Vec<String> = vec!["p.is_deleted = 0".into(), private_exclusion(conn).into()];
    let mut bind: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

    // Phase-C：文本搜索改用 search_text 索引列（V5 迁移后填充）
    // 回退策略：若 search_text 为 NULL（V5 迁移前的历史数据），
    //   COALESCE(p.search_text, p.file_name) 确保不漏查旧记录。
    if let Some(ref text) = q.text {
        let pattern = format!("%{}%", escape_like(text));
        bind.push(Box::new(pattern));
        conds.push(format!(
            "COALESCE(p.search_text, p.file_name) LIKE ?{} ESCAPE '\\'",
            bind.len()
        ));
    }

    if let Some(ref from) = q.date_from {
        bind.push(Box::new(from.clone()));
        conds.push(format!("p.created_at >= ?{}", bind.len()));
    }

    if let Some(ref to) = q.date_to {
        bind.push(Box::new(to.clone()));
        conds.push(format!("p.created_at <= ?{}", bind.len()));
    }

    if let Some(ref make) = q.camera_make {
        let pattern = format!("%{}%", escape_like(make));
        bind.push(Box::new(pattern));
        conds.push(format!("p.camera_make LIKE ?{}", bind.len()));
    }

    if let Some(ref model) = q.camera_model {
        let pattern = format!("%{}%", escape_like(model));
        bind.push(Box::new(pattern));
        conds.push(format!("p.camera_model LIKE ?{}", bind.len()));
    }

    if let Some(true) = q.has_gps {
        conds.push("p.gps_lat IS NOT NULL".into());
    }

    if let Some(ref fmt) = q.format {
        bind.push(Box::new(fmt.clone()));
        conds.push(format!("p.format = ?{}", bind.len()));
    }

    if let Some(min_rating) = q.rating {
        if min_rating > 0 {
            bind.push(Box::new(min_rating));
            conds.push(format!("p.rating >= ?{}", bind.len()));
        }
    }

    // Phase-B（M-12）：标签过滤（AND 语义：照片必须拥有全部指定标签）
    // 每个 tag_id 生成一个独立的 EXISTS 子查询，避免 JOIN 导致行重复
    if let Some(ref ids) = q.tag_ids {
        for tag_id in ids {
            bind.push(Box::new(tag_id.clone()));
            conds.push(format!(
                "EXISTS (SELECT 1 FROM photo_tags pt WHERE pt.photo_id = p.id AND pt.tag_id = ?{})",
                bind.len()
            ));
        }
    }

    let where_clause = format!("WHERE {}", conds.join(" AND "));

    // 总数：只有首页需要（前端只读取 pages[0].total）。
    // 翻页时再跑 COUNT(*) 会随滚动反复扫描整表，因此 cursor 存在时跳过。
    let total: i64 = if q.cursor.is_some() {
        0
    } else {
        let count_sql = format!("SELECT COUNT(*) FROM photos p {where_clause}");
        let mut stmt = conn.prepare(&count_sql)?;
        let mut val = 0i64;
        stmt.query_and_then(
            rusqlite::params_from_iter(bind.iter().map(|b| b.as_ref())),
            |row| row.get::<_, i64>(0),
        )?
        .for_each(|r| {
            if let Ok(v) = r {
                val = v;
            }
        });
        val
    };

    // 游标
    let cursor_clause = if let Some(ref c) = q.cursor {
        if let Some((val, cid)) = c.split_once("::") {
            bind.push(Box::new(val.to_string()));
            let vi = bind.len();
            bind.push(Box::new(cid.to_string()));
            let ci = bind.len();
            format!("AND (p.created_at < ?{vi} OR (p.created_at = ?{vi} AND p.id < ?{ci}))")
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    bind.push(Box::new(limit as i64 + 1));
    let data_sql = format!(
        "SELECT {PHOTO_THUMB_SELECT} FROM photos p {where_clause} {cursor_clause} \
         ORDER BY p.created_at DESC, p.id DESC \
         LIMIT ?{}",
        bind.len()
    );

    let mut stmt = conn.prepare(&data_sql)?;
    let mut items: Vec<PhotoThumb> = stmt
        .query_and_then(
            rusqlite::params_from_iter(bind.iter().map(|b| b.as_ref())),
            |row| row_to_photo_thumb(row).map_err(crate::error::AppError::from),
        )?
        .collect::<Result<_>>()?;

    let next_cursor = if items.len() > limit as usize {
        items.pop();
        items.last().map(|p| format!("{}::{}", p.created_at, p.id))
    } else {
        None
    };

    Ok(PhotoPage {
        items,
        next_cursor,
        total,
    })
}

// ─────────────────────────────────────────────────────────
//  搜索建议（自动补全）
// ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchSuggestions {
    pub file_names: Vec<String>,
    pub cameras: Vec<String>,
    pub folders: Vec<String>,
    /// Phase-C：标签名称建议（匹配 tags.name LIKE ?）
    pub tags: Vec<TagSuggestion>,
}

pub fn suggestions(conn: &Connection, q: &str, limit: u32) -> Result<SearchSuggestions> {
    let pattern = format!("%{}%", escape_like(q));
    let excl = private_exclusion(conn);

    // 文件名建议
    let mut stmt = conn.prepare(&format!(
        "SELECT DISTINCT p.file_name FROM photos p \
         WHERE p.file_name LIKE ?1 ESCAPE '\\' AND p.is_deleted = 0 \
         AND {excl} \
         ORDER BY p.imported_at DESC LIMIT ?2",
    ))?;
    let file_names: Vec<String> = stmt
        .query_map(params![pattern, limit], |row| row.get(0))?
        .collect::<std::result::Result<_, _>>()?;

    // 相机型号建议
    let mut stmt = conn.prepare(&format!(
        "SELECT DISTINCT p.camera_model FROM photos p \
         WHERE p.camera_model LIKE ?1 ESCAPE '\\' AND p.is_deleted = 0 \
         AND {excl} \
         ORDER BY p.camera_model LIMIT ?2",
    ))?;
    let cameras: Vec<String> = stmt
        .query_map(params![pattern, limit], |row| {
            row.get::<_, Option<String>>(0)
        })?
        .filter_map(|r| r.ok())
        .flatten()
        .collect();

    // 文件夹建议
    let mut stmt = conn.prepare(&format!(
        "SELECT DISTINCT p.folder_path FROM photos p \
         WHERE p.folder_path LIKE ?1 ESCAPE '\\' AND p.is_deleted = 0 \
         AND {excl} \
         ORDER BY p.folder_path LIMIT ?2",
    ))?;
    let folders: Vec<String> = stmt
        .query_map(params![pattern, limit], |row| row.get(0))?
        .collect::<std::result::Result<_, _>>()?;

    // Phase-C：标签建议。未解锁私密相册的公共补全不返回只被私密照片使用的标签。
    let mut stmt = conn.prepare(&format!(
        "SELECT t.id, t.name, t.color FROM tags t \
         WHERE t.name LIKE ?1 ESCAPE '\\' \
           AND ( \
             NOT EXISTS (SELECT 1 FROM photo_tags pt WHERE pt.tag_id = t.id) \
             OR EXISTS ( \
               SELECT 1 FROM photo_tags pt \
               INNER JOIN photos p ON p.id = pt.photo_id \
               WHERE pt.tag_id = t.id AND p.is_deleted = 0 AND {excl} \
             ) \
           ) \
         ORDER BY t.usage_count DESC, t.name ASC LIMIT ?2"
    ))?;
    let tags: Vec<TagSuggestion> = stmt
        .query_map(params![pattern, limit], |row| {
            Ok(TagSuggestion {
                id: row.get(0)?,
                name: row.get(1)?,
                color: row.get(2)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;

    Ok(SearchSuggestions {
        file_names,
        cameras,
        folders,
        tags,
    })
}

// ─────────────────────────────────────────────────────────
//  库统计（状态栏 / 信息面板）
// ─────────────────────────────────────────────────────────

/// 图库统计的聚合查询。
///
/// P-01：这是全表扫描最集中的地方——7 条独立聚合，10 万行图库上单次
/// 约 60–120 ms。结果由 `stats_cache` 按 revision 缓存，同一 revision 下
/// 不再重复执行。
pub fn library_stats(conn: &Connection) -> Result<LibraryStats> {
    let excl = private_exclusion(conn);
    // 基础计数（排除私密相册照片，避免统计信息泄漏其数量/体积）
    let total_photos: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM photos p WHERE p.is_deleted = 0 AND {excl}"),
        [],
        |row| row.get(0),
    )?;

    let total_favorites: i64 = conn.query_row(
        &format!(
            "SELECT COUNT(*) FROM photos p WHERE p.is_deleted = 0 AND p.is_favorite = 1 AND {excl}"
        ),
        [],
        |row| row.get(0),
    )?;

    // 公开统计不包含私密相册本身：否则「相册数」会泄漏存在私密相册及其数量。
    let total_albums: i64 = conn.query_row(
        "SELECT COUNT(*) FROM albums WHERE COALESCE(is_private, 0) = 0",
        [],
        |row| row.get(0),
    )?;

    let total_size_bytes: i64 = conn.query_row(
        &format!(
            "SELECT COALESCE(SUM(p.file_size), 0) FROM photos p WHERE p.is_deleted = 0 AND {excl}"
        ),
        [],
        |row| row.get(0),
    )?;

    // 格式分布
    let mut stmt = conn.prepare(&format!(
        "SELECT p.format, COUNT(*) as cnt FROM photos p \
         WHERE p.is_deleted = 0 AND {excl} \
         GROUP BY p.format ORDER BY cnt DESC",
    ))?;
    let format_distribution: Vec<FormatCount> = stmt
        .query_map([], |row| {
            Ok(FormatCount {
                format: row.get(0)?,
                count: row.get(1)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;

    // 相机分布（Top 10）
    let mut stmt = conn.prepare(&format!(
        "SELECT COALESCE(p.camera_model, p.camera_make, '未知相机') as cam, \
                COUNT(*) as cnt \
         FROM photos p WHERE p.is_deleted = 0 \
         AND (p.camera_model IS NOT NULL OR p.camera_make IS NOT NULL) \
         AND {excl} \
         GROUP BY cam ORDER BY cnt DESC LIMIT 10",
    ))?;
    let camera_distribution: Vec<CameraCount> = stmt
        .query_map([], |row| {
            Ok(CameraCount {
                camera: row.get(0)?,
                count: row.get(1)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;

    // 日期范围
    let date_range: DateRange = conn.query_row(
        &format!(
            "SELECT MIN(p.created_at), MAX(p.created_at) FROM photos p \
             WHERE p.is_deleted = 0 AND {excl}"
        ),
        [],
        |row| {
            Ok(DateRange {
                earliest: row.get(0)?,
                latest: row.get(1)?,
            })
        },
    )?;

    // 近 12 个月计数
    let mut stmt = conn.prepare(&format!(
        "SELECT strftime('%Y-%m', p.created_at) as month, COUNT(*) as cnt \
         FROM photos p WHERE p.is_deleted = 0 AND {excl} \
           AND p.created_at >= strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-12 months') \
         GROUP BY month ORDER BY month DESC",
    ))?;
    let monthly_counts: Vec<MonthCount> = stmt
        .query_map([], |row| {
            Ok(MonthCount {
                month: row.get(0)?,
                count: row.get(1)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;

    Ok(LibraryStats {
        total_photos,
        total_favorites,
        total_albums,
        total_size_bytes,
        format_distribution,
        camera_distribution,
        date_range,
        monthly_counts,
    })
}
