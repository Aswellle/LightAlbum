//! Restrict the Tauri asset protocol to the current library.
//!
//! The previous configuration allowed `**` — every readable file on the
//! machine — so any renderer compromise could read arbitrary local files.
//! The scope is now built from data the user actually imported:
//!
//! - the thumbnail cache (`{data_dir}/thumbnails`, recursively);
//! - watched library roots (recursively), so newly scanned files are served
//!   immediately;
//! - every photo's parent folder (non-recursively), which keeps originals
//!   readable after a folder is removed without deleting its photos.
//!
//! Runtime additions are applied by `import_scan`; the full set is rebuilt
//! from SQLite on every startup, so removals cannot leave stale grants.

use crate::error::Result;
use crate::state::AppState;
use rusqlite::Connection;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager};

/// Filesystem roots granted to the asset protocol.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct AssetRoots {
    /// Granted recursively (library roots and the thumbnail cache).
    pub recursive: Vec<PathBuf>,
    /// Granted for direct children only (individual photo folders).
    pub flat: Vec<PathBuf>,
}

/// Collect the roots that the asset protocol needs for the current library.
pub fn collect_roots(conn: &Connection, thumb_dir: &Path) -> Result<AssetRoots> {
    let mut recursive = BTreeSet::new();
    recursive.insert(thumb_dir.to_path_buf());

    let mut stmt = conn.prepare("SELECT path FROM watched_folders")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    for row in rows {
        recursive.insert(PathBuf::from(row?));
    }
    drop(stmt);

    let mut photo_folders = BTreeSet::new();
    let mut stmt =
        conn.prepare("SELECT DISTINCT folder_path FROM photos WHERE folder_path <> ''")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    for row in rows {
        photo_folders.insert(PathBuf::from(row?));
    }

    // A watched root already grants its whole tree; only folders outside those
    // roots need a separate (non-recursive) grant. Libraries with many
    // subfolders otherwise register thousands of redundant glob patterns.
    let flat = photo_folders
        .into_iter()
        .filter(|folder| !recursive.iter().any(|root| folder.starts_with(root)))
        .collect();

    Ok(AssetRoots {
        recursive: recursive.into_iter().collect(),
        flat,
    })
}

/// Grant the asset protocol everything the persisted library references.
///
/// Called once during startup, after migrations have run.
pub fn allow_library_roots(app: &AppHandle, state: &AppState) -> Result<()> {
    let conn = state.conn()?;
    let roots = collect_roots(&conn, &state.thumb_dir)?;
    let scope = app.asset_protocol_scope();

    for path in roots.recursive {
        allow_directory(&scope, &path, true);
    }
    for path in roots.flat {
        allow_directory(&scope, &path, false);
    }
    Ok(())
}

/// Grant a newly imported library root immediately, before its scan finishes.
pub fn allow_folder(app: &AppHandle, folder: &Path) {
    allow_directory(&app.asset_protocol_scope(), folder, true);
}

fn allow_directory(scope: &tauri::scope::fs::Scope, path: &Path, recursive: bool) {
    // The asset handler canonicalizes requested paths. On Windows that adds
    // the `\\?\` verbatim prefix, which does not match a plain `C:\...`
    // pattern. Feed the canonical form so Tauri registers both spellings.
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Err(e) = scope.allow_directory(&canonical, recursive) {
        tracing::warn!(
            "failed to grant asset scope for {}: {e}",
            canonical.display()
        );
    }
}
