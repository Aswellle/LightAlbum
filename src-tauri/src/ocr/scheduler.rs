// src-tauri/src/ocr/scheduler.rs
//
// 低优先级、可恢复的 OCR 后台调度器。
//
// - 单 worker（硬上限 2），只在用户启用后工作；
// - 任务来自 DB 的 pending 行，不把 10 万任务塞进内存；
// - 暂停/退出后状态留在 DB，重启时 processing 行会被恢复；
// - 推理期间不持有数据库连接；
// - 内容相同的照片（file_hash 相同）直接复用已有结果，不重复推理。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::ocr::engine::{OcrEngine, PpOcrV6OnnxEngine};
use crate::ocr::image_source;
use crate::ocr::models;
use crate::ocr::queue::{self, OcrCounts, OcrJob};
use crate::state::{AppState, DbPool};
use crate::thumbnail::sidecar::SidecarHandle;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum ModelState {
    Missing,
    Downloading { downloaded: u64, total: u64 },
    Installed,
    Error { message: String },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrStatus {
    pub enabled: bool,
    pub paused: bool,
    pub model: ModelState,
    pub counts: OcrCounts,
    pub engine: String,
    pub max_image_side: u32,
}

pub struct OcrRuntime {
    enabled: AtomicBool,
    paused: AtomicBool,
    max_image_side: std::sync::atomic::AtomicU32,
    model: Mutex<ModelState>,
    engine: Mutex<Option<Arc<dyn OcrEngine>>>,
    wake: (Mutex<bool>, Condvar),
}

impl OcrRuntime {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: AtomicBool::new(enabled),
            paused: AtomicBool::new(false),
            max_image_side: std::sync::atomic::AtomicU32::new(2048),
            model: Mutex::new(ModelState::Missing),
            engine: Mutex::new(None),
            wake: (Mutex::new(false), Condvar::new()),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    pub fn set_enabled(&self, value: bool) {
        self.enabled.store(value, Ordering::SeqCst);
        if value {
            self.set_paused(false);
            self.wake();
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub fn set_paused(&self, value: bool) {
        self.paused.store(value, Ordering::SeqCst);
        if !value {
            self.wake();
        }
    }

    pub fn max_image_side(&self) -> u32 {
        self.max_image_side.load(Ordering::SeqCst)
    }

    pub fn set_max_image_side(&self, value: u32) {
        self.max_image_side
            .store(value.clamp(1024, 4096), Ordering::SeqCst);
    }

    pub fn model_state(&self) -> ModelState {
        self.model.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn set_model_state(&self, state: ModelState) {
        *self.model.lock().unwrap_or_else(|p| p.into_inner()) = state;
        self.wake();
    }

    pub fn engine(&self) -> Option<Arc<dyn OcrEngine>> {
        self.engine
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn set_engine(&self, engine: Arc<dyn OcrEngine>) {
        *self.engine.lock().unwrap_or_else(|p| p.into_inner()) = Some(engine);
    }

    fn wake(&self) {
        let (lock, cvar) = &self.wake;
        let mut flag = lock.lock().unwrap_or_else(|p| p.into_inner());
        *flag = true;
        cvar.notify_all();
    }

    fn wait(&self, timeout: Duration) {
        let (lock, cvar) = &self.wake;
        let mut flag = lock.lock().unwrap_or_else(|p| p.into_inner());
        if !*flag {
            let _ = cvar.wait_timeout(flag, timeout);
        } else {
            *flag = false;
        }
    }
}

/// 启动 OCR 后台线程（进程生命周期内只启动一次）。
pub fn start_scheduler(
    runtime: Arc<OcrRuntime>,
    app: AppHandle,
    db: DbPool,
    data_dir: PathBuf,
    sidecar: Arc<Mutex<SidecarHandle>>,
) {
    std::thread::Builder::new()
        .name("ocr-scheduler".into())
        .spawn(move || {
            // 进程重启后恢复中断的 processing 行。
            if let Ok(conn) = db.get() {
                if let Err(e) = queue::recover_stale(&conn) {
                    tracing::warn!("OCR recover_stale failed: {e}");
                }
            }
            let mut last_emit = Instant::now() - Duration::from_secs(30);

            loop {
                if !runtime.is_enabled() {
                    runtime.wait(Duration::from_millis(800));
                    continue;
                }
                if runtime.is_paused() {
                    runtime.wait(Duration::from_millis(500));
                    continue;
                }

                // 模型：未安装时等待用户下载；已安装则懒加载引擎。
                if runtime.engine().is_none() {
                    if models::verify_installed(&data_dir) {
                        match PpOcrV6OnnxEngine::load(&data_dir) {
                            Ok(engine) => {
                                let engine: Arc<dyn OcrEngine> = Arc::new(engine);
                                runtime.set_engine(engine);
                                runtime.set_model_state(ModelState::Installed);
                            }
                            Err(e) => {
                                tracing::warn!("OCR engine load failed: {e}");
                                runtime.set_model_state(ModelState::Error {
                                    message: e.to_string(),
                                });
                                runtime.wait(Duration::from_secs(5));
                                continue;
                            }
                        }
                    } else {
                        runtime.set_model_state(ModelState::Missing);
                        runtime.wait(Duration::from_secs(2));
                        continue;
                    }
                }

                let job = match db.get() {
                    Ok(conn) => match queue::claim_next(&conn) {
                        Ok(job) => job,
                        Err(e) => {
                            tracing::warn!("OCR claim failed: {e}");
                            None
                        }
                    },
                    Err(e) => {
                        tracing::warn!("OCR DB pool error: {e}");
                        None
                    }
                };

                let Some(job) = job else {
                    if last_emit.elapsed() >= Duration::from_secs(5) {
                        emit_status(&app, &runtime);
                        last_emit = Instant::now();
                    }
                    runtime.wait(Duration::from_millis(800));
                    continue;
                };

                process_job(&runtime, &db, &sidecar, &job);
                emit_status(&app, &runtime);
                last_emit = Instant::now();
            }
        })
        .expect("Failed to spawn OCR scheduler thread");
}

fn process_job(
    runtime: &OcrRuntime,
    db: &DbPool,
    sidecar: &Arc<Mutex<SidecarHandle>>,
    job: &OcrJob,
) {
    // 内容相同的照片复用已有结果。
    if let Ok(conn) = db.get() {
        match queue::find_shared_result(&conn, &job.file_hash, &job.photo_id) {
            Ok(Some(shared)) => {
                let _ = queue::finish(
                    &conn,
                    job,
                    &shared.status,
                    shared.text.as_deref(),
                    shared.line_count,
                    shared.mean_conf.unwrap_or(0.0) as f32,
                );
                return;
            }
            Ok(None) => {}
            Err(e) => tracing::warn!("OCR shared-result lookup failed: {e}"),
        }
    }

    let Some(engine) = runtime.engine() else {
        return;
    };

    let max_side = runtime.max_image_side();
    let image = match image_source::load_ocr_image(Path::new(&job.file_path), max_side, sidecar) {
        Ok(img) => img,
        Err(e) => {
            // 解码失败通常是文件暂时不可读；按可重试错误处理。
            if let Ok(conn) = db.get() {
                let _ = queue::fail(&conn, job, &e.to_string());
            }
            return;
        }
    };

    let started = Instant::now();
    match engine.recognize(&image) {
        Ok(result) => {
            let status = if result.text.is_empty() {
                queue::STATUS_EMPTY
            } else {
                queue::STATUS_DONE
            };
            if let Ok(conn) = db.get() {
                let _ = queue::finish(
                    &conn,
                    job,
                    status,
                    if result.text.is_empty() {
                        None
                    } else {
                        Some(result.text.as_str())
                    },
                    result.line_count as i64,
                    result.mean_conf,
                );
            }
            tracing::debug!(
                "OCR photo {}: {} lines, {} chars, {:.0} ms",
                job.photo_id,
                result.line_count,
                result.text.chars().count(),
                started.elapsed().as_millis()
            );
        }
        Err(e) => {
            tracing::warn!("OCR inference failed for {}: {e}", job.photo_id);
            if let Ok(conn) = db.get() {
                let _ = queue::fail(&conn, job, &e.to_string());
            }
        }
    }
}

pub fn snapshot(runtime: &OcrRuntime, db: &DbPool) -> OcrStatus {
    let counts = db
        .get()
        .ok()
        .and_then(|conn| queue::counts(&conn).ok())
        .unwrap_or_default();
    OcrStatus {
        enabled: runtime.is_enabled(),
        paused: runtime.is_paused(),
        model: runtime.model_state(),
        counts,
        engine: crate::ocr::OCR_ENGINE_ID.to_string(),
        max_image_side: runtime.max_image_side(),
    }
}

fn emit_status(app: &AppHandle, runtime: &OcrRuntime) {
    let state = app.state::<AppState>();
    let status = snapshot(runtime, &state.db);
    let _ = app.emit("ocr:status", status);
}
