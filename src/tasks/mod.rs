//! Background copy/move tasks.
//!
//! The web UI can hand a copy or move over to the server instead of keeping an
//! HTTP request open. Tasks run on the server, are reported through
//! `__duck-media__/tasks` and can be canceled.
//!
//! A task prefers `rsync` when the installed rsync understands
//! `--info=progress2` (rsync 3+). Otherwise it falls back to an internal copy
//! that reports progress itself. Moves try `rename(2)` first, which is atomic
//! and instant within one filesystem; a cross-device move falls back to a copy
//! plus source removal.

use crate::auth::AccessControl;
use crate::media::{MediaConfig, MediaSnapshot};
use anyhow::{anyhow, Context, Result};
use hyper::Method;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs::Metadata;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::Semaphore;
use walkdir::WalkDir;

use self::engine::*;
use self::info::{compute_totals, scan_info};

/// Path of the task API relative to the served root.
pub const TASKS_PATH: &str = "__duck-media__/tasks";

mod engine;
mod info;
mod media;

pub use info::ItemInfo;

/// Finished tasks kept around so the UI can report their outcome.
const MAX_TASKS: usize = 200;
/// Unfinished tasks accepted before new requests are rejected.
const MAX_PENDING: usize = 64;
/// Tasks allowed to work at the same time.
const MAX_CONCURRENT: usize = 4;
const BUF_SIZE: usize = 65536;
const CANCEL_POLL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskAction {
    Copy,
    Move,
    /// Compute information about the source entry; for folders the
    /// recursive aggregates are calculated in the background.
    Info,
    /// Recursively check media files against an LG TV profile.
    #[serde(rename = "compat-scan")]
    CompatScan,
    /// Convert a file so it is compatible with the chosen profile.
    Normalize,
    /// Convert MKV to MP4.
    Convert,
    /// Search OpenSubtitles for subtitles for a media file.
    #[serde(rename = "subtitle-search")]
    SubtitleSearch,
    /// Download a chosen subtitle as a sidecar file.
    #[serde(rename = "subtitle-download")]
    SubtitleDownload,
    /// Batch-download missing subtitle sidecars for a folder/file.
    #[serde(rename = "subtitle-fetch")]
    SubtitleFetch,
}

impl TaskAction {
    pub fn action_name(self) -> &'static str {
        match self {
            Self::Copy => "copy",
            Self::Move => "move",
            Self::Info => "info",
            Self::CompatScan => "compat-scan",
            Self::Normalize => "normalize",
            Self::Convert => "convert",
            Self::SubtitleSearch => "subtitle-search",
            Self::SubtitleDownload => "subtitle-download",
            Self::SubtitleFetch => "subtitle-fetch",
        }
    }

    pub fn is_media(self) -> bool {
        matches!(
            self,
            Self::CompatScan
                | Self::Normalize
                | Self::Convert
                | Self::SubtitleSearch
                | Self::SubtitleDownload
                | Self::SubtitleFetch
        )
    }
}

/// How copy/move tasks treat destinations that already exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConflictPolicy {
    /// Replace existing destinations.
    #[default]
    Overwrite,
    /// Keep existing destinations and copy/move only missing entries.
    Skip,
    /// Replace only when the source was modified more recently.
    Newer,
    /// Replace only when source and destination sizes differ.
    DifferentSize,
    /// Replace when the source is newer or its size differs.
    NewerOrDifferentSize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Canceled,
}

impl TaskStatus {
    fn finished(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Canceled)
    }
}

/// Snapshot of a task, serialized for the task API.
#[derive(Debug, Clone, Serialize)]
pub struct TaskSnapshot {
    pub id: u64,
    pub action: TaskAction,
    pub source: String,
    pub destination: String,
    pub conflict: ConflictPolicy,
    pub status: TaskStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<&'static str>,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub files_done: u64,
    pub files_total: u64,
    pub skipped: u64,
    /// Computed details, present on completed `info` tasks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub info: Option<ItemInfo>,
    /// Media details, present on media tasks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media: Option<MediaSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub created_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
}

/// A validated copy/move request.
pub struct TaskSpec {
    pub action: TaskAction,
    /// Path shown to clients, relative to the served root, with a leading `/`.
    pub source: String,
    pub destination: String,
    pub source_abs: PathBuf,
    pub destination_abs: PathBuf,
    /// Authenticated user that created the task, or `None` for anonymous access.
    pub owner: Option<String>,
    pub conflict: ConflictPolicy,
    /// Access rules and served root, used by `info` scans to skip entries
    /// the creating user may not read.
    pub auth: AccessControl,
    pub serve_root: PathBuf,
    pub media: Option<Arc<MediaConfig>>,
    pub profile: Option<String>,
    /// Requested subtitle languages (subtitle actions).
    pub languages: Vec<String>,
    /// Chosen OpenSubtitles file id (subtitle-download).
    pub subtitle_file_id: Option<u64>,
    /// Chosen subtitle language (subtitle-download).
    pub subtitle_language: Option<String>,
    /// Replace the source file after a successful normalize/convert.
    pub replace_source: bool,
    /// Re-run normalize/convert even if a matching record exists.
    pub force: bool,
    /// Preferred default audio language (normalize/convert).
    pub audio_language: Option<String>,
    /// Preferred subtitle language to extract (normalize/convert).
    pub preferred_subtitle_language: Option<String>,
}

#[derive(Default)]
struct TaskState {
    status: Option<TaskStatus>,
    engine: Option<&'static str>,
    bytes_done: u64,
    bytes_total: u64,
    files_done: u64,
    files_total: u64,
    skipped: u64,
    info: Option<ItemInfo>,
    media: Option<MediaSnapshot>,
    percent: Option<u8>,
    error: Option<String>,
    started_at: Option<u64>,
    finished_at: Option<u64>,
}

pub struct Task {
    pub id: u64,
    pub action: TaskAction,
    pub source: String,
    pub destination: String,
    pub conflict: ConflictPolicy,
    source_abs: PathBuf,
    destination_abs: PathBuf,
    owner: Option<String>,
    auth: AccessControl,
    serve_root: PathBuf,
    media: Option<Arc<MediaConfig>>,
    profile: Option<String>,
    languages: Vec<String>,
    subtitle_file_id: Option<u64>,
    subtitle_language: Option<String>,
    replace_source: bool,
    audio_language: Option<String>,
    preferred_subtitle_language: Option<String>,
    force: bool,
    created_at: u64,
    state: Mutex<TaskState>,
    canceled: AtomicBool,
}

impl Task {
    fn new(id: u64, spec: TaskSpec) -> Self {
        Self {
            id,
            action: spec.action,
            source: spec.source,
            destination: spec.destination,
            conflict: spec.conflict,
            source_abs: spec.source_abs,
            destination_abs: spec.destination_abs,
            owner: spec.owner,
            auth: spec.auth,
            serve_root: spec.serve_root,
            media: spec.media,
            profile: spec.profile,
            languages: spec.languages,
            subtitle_file_id: spec.subtitle_file_id,
            subtitle_language: spec.subtitle_language,
            replace_source: spec.replace_source,
            audio_language: spec.audio_language,
            preferred_subtitle_language: spec.preferred_subtitle_language,
            force: spec.force,
            created_at: now_ms(),
            state: Mutex::new(TaskState::default()),
            canceled: AtomicBool::new(false),
        }
    }

    fn state(&self) -> MutexGuard<'_, TaskState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn snapshot(&self) -> TaskSnapshot {
        let state = self.state();
        TaskSnapshot {
            id: self.id,
            action: self.action,
            source: self.source.clone(),
            destination: self.destination.clone(),
            conflict: self.conflict,
            status: state.status.unwrap_or(TaskStatus::Queued),
            engine: state.engine,
            bytes_done: state.bytes_done,
            bytes_total: state.bytes_total,
            files_done: state.files_done,
            files_total: state.files_total,
            skipped: state.skipped,
            info: state.info.clone(),
            media: state.media.clone(),
            percent: state.percent,
            error: state.error.clone(),
            created_at: self.created_at,
            started_at: state.started_at,
            finished_at: state.finished_at,
        }
    }

    pub fn is_finished(&self) -> bool {
        self.state()
            .status
            .map(TaskStatus::finished)
            .unwrap_or_default()
    }

    pub fn is_canceled(&self) -> bool {
        self.canceled.load(Ordering::SeqCst)
    }

    pub fn is_owned_by(&self, user: Option<&str>) -> bool {
        self.owner.as_deref() == user
    }

    /// Ask the worker to stop. A queued task never starts; a running task stops
    /// at its next cancellation check.
    pub fn cancel(&self) {
        self.canceled.store(true, Ordering::SeqCst);
        let mut state = self.state();
        if state.status.is_none() {
            state.status = Some(TaskStatus::Canceled);
            state.finished_at = Some(now_ms());
        }
    }

    fn set_running(&self, engine: Option<&'static str>) {
        let mut state = self.state();
        if state.status.is_none() {
            state.status = Some(TaskStatus::Running);
            state.started_at = Some(now_ms());
        }
        if engine.is_some() {
            state.engine = engine;
        }
    }

    fn set_engine(&self, engine: Option<&'static str>) {
        self.state().engine = engine;
    }

    fn set_info(&self, info: ItemInfo) {
        self.state().info = Some(info);
    }

    pub(crate) fn set_media(&self, media: MediaSnapshot) {
        self.state().media = Some(media);
    }

    fn set_totals(&self, bytes_total: u64, files_total: u64) {
        let mut state = self.state();
        state.bytes_total = bytes_total;
        state.files_total = files_total;
        state.percent = percent_of(state.bytes_done, bytes_total)
            .or_else(|| percent_of(state.files_done, files_total));
    }

    fn add_bytes(&self, count: u64) {
        let mut state = self.state();
        state.bytes_done = state.bytes_done.saturating_add(count);
        state.percent = percent_of(state.bytes_done, state.bytes_total)
            .or_else(|| percent_of(state.files_done, state.files_total));
    }

    fn add_files(&self, count: u64) {
        let mut state = self.state();
        state.files_done = state.files_done.saturating_add(count);
        if state.bytes_total == 0 {
            state.percent = percent_of(state.files_done, state.files_total);
        }
    }

    fn add_skipped(&self, files: u64, bytes: u64) {
        let mut state = self.state();
        state.skipped = state.skipped.saturating_add(files);
        state.bytes_done = state.bytes_done.saturating_add(bytes);
        state.files_done = state.files_done.saturating_add(files);
        state.percent = percent_of(state.bytes_done, state.bytes_total)
            .or_else(|| percent_of(state.files_done, state.files_total));
    }

    fn set_files(&self, done: u64, total: u64) {
        let mut state = self.state();
        state.files_done = done;
        state.files_total = total;
    }

    pub(crate) fn set_percent(&self, percent: u8) {
        let mut state = self.state();
        state.percent = Some(percent.min(100));
    }

    fn complete(&self) {
        let mut state = self.state();
        state.status = Some(TaskStatus::Completed);
        state.percent = Some(100);
        if state.bytes_total > 0 {
            state.bytes_done = state.bytes_total;
        }
        if state.files_total > 0 {
            state.files_done = state.files_total;
        }
        state.finished_at = Some(now_ms());
    }

    fn fail(&self, status: TaskStatus, error: Option<String>) {
        let mut state = self.state();
        state.status = Some(status);
        state.error = error;
        state.finished_at = Some(now_ms());
    }
}

pub struct TaskManager {
    tasks: Mutex<IndexMap<u64, Arc<Task>>>,
    sem: Arc<Semaphore>,
    next_id: AtomicU64,
    rsync: bool,
}

impl TaskManager {
    pub fn new(allow_rsync: bool) -> Self {
        Self {
            tasks: Mutex::new(IndexMap::new()),
            sem: Arc::new(Semaphore::new(MAX_CONCURRENT)),
            next_id: AtomicU64::new(0),
            rsync: allow_rsync && detect_rsync(),
        }
    }

    /// Schedule a task. Returns `None` when too many tasks are already pending.
    pub fn create(self: &Arc<Self>, spec: TaskSpec) -> Option<Arc<Task>> {
        let mut tasks = self.lock();
        if tasks.values().filter(|task| !task.is_finished()).count() >= MAX_PENDING {
            return None;
        }
        if tasks.len() >= MAX_TASKS {
            let finished: Vec<u64> = tasks
                .iter()
                .filter(|(_, task)| task.is_finished())
                .map(|(id, _)| *id)
                .collect();
            for id in finished {
                if tasks.len() < MAX_TASKS {
                    break;
                }
                tasks.shift_remove(&id);
            }
            if tasks.len() >= MAX_TASKS {
                return None;
            }
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let task = Arc::new(Task::new(id, spec));
        tasks.insert(id, task.clone());
        drop(tasks);

        spawn(self.clone(), task.clone());
        Some(task)
    }

    pub fn list(&self) -> Vec<Arc<Task>> {
        self.lock().values().cloned().collect()
    }

    pub fn get(&self, id: u64) -> Option<Arc<Task>> {
        self.lock().get(&id).cloned()
    }

    fn lock(&self) -> MutexGuard<'_, IndexMap<u64, Arc<Task>>> {
        self.tasks.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl std::fmt::Debug for TaskManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskManager")
            .field("rsync", &self.rsync)
            .finish()
    }
}

fn spawn(manager: Arc<TaskManager>, task: Arc<Task>) {
    tokio::spawn(async move {
        let Ok(permit) = manager.sem.clone().acquire_owned().await else {
            return;
        };
        if task.is_canceled() {
            task.fail(TaskStatus::Canceled, None);
            return;
        }
        let result = manager.run(&task).await;
        match result {
            Ok(()) => task.complete(),
            Err(_) if task.is_canceled() => task.fail(TaskStatus::Canceled, None),
            Err(err) => task.fail(TaskStatus::Failed, Some(err.to_string())),
        }
        drop(permit);
    });
}

impl TaskManager {
    async fn run(&self, task: &Task) -> Result<()> {
        let src = task.source_abs.clone();
        let dst = task.destination_abs.clone();
        let meta = tokio::fs::symlink_metadata(&src)
            .await
            .with_context(|| format!("source {} is not readable", task.source))?;
        let is_dir = meta.is_dir();
        let dest_meta = tokio::fs::symlink_metadata(&dst).await.ok();
        let dest_existed = dest_meta.is_some();

        if task.action.is_media() {
            return self.run_media(task).await;
        }

        if task.action == TaskAction::Info {
            let (bytes, files) = if is_dir {
                compute_totals(&src).await.unwrap_or_default()
            } else {
                (copied_entry_bytes(&meta), 1)
            };
            task.set_running(Some("internal"));
            task.set_totals(bytes, files);
            let info = scan_info(task, &src, &meta).await?;
            task.set_info(info);
            return Ok(());
        }

        if let Some(parent) = dst.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }

        // Moving a directory onto an existing directory merges entry by
        // entry (like copy): each entry is checked against the conflict
        // policy, moved entries leave the source, and skipped entries stay.
        // Deciding the whole tree at the top level (or renaming it onto the
        // existing directory) would skip it wholesale or fail.
        if task.action == TaskAction::Move
            && is_dir
            && dest_meta.as_ref().is_some_and(|meta| meta.is_dir())
        {
            task.set_running(Some("internal"));
            let (bytes, files) = compute_totals(&src).await.unwrap_or_default();
            task.set_totals(bytes, files);
            move_entry(task, &src, &dst).await?;
            return Ok(());
        }

        if task.action == TaskAction::Move {
            if let Some(dest_meta) = dest_meta.as_ref() {
                if !conflict_allows_overwrite(task, &meta, dest_meta) {
                    task.add_skipped(1, copied_entry_bytes(&meta));
                    return Ok(());
                }
            }
            task.set_running(Some("rename"));
            match tokio::fs::rename(&src, &dst).await {
                Ok(()) => return Ok(()),
                Err(err) if is_cross_device(&err) => {}
                Err(err) => return Err(err).context("failed to rename"),
            }
        }
        if is_dir {
            if let Some(dest_meta) = dest_meta.as_ref() {
                if !dest_meta.is_dir() && task.conflict != ConflictPolicy::Overwrite {
                    task.add_skipped(1, 0);
                    return Ok(());
                }
            }
            tokio::fs::create_dir_all(&dst)
                .await
                .with_context(|| format!("failed to create {}", dst.display()))?;
        } else if dest_meta.as_ref().is_some_and(|meta| meta.is_dir())
            && task.conflict == ConflictPolicy::Overwrite
        {
            return Err(anyhow!("destination is a directory"));
        }

        let use_rsync = self.rsync && task.conflict == ConflictPolicy::Overwrite;
        // Fail before transferring any data when the destination directory
        // cannot accept new entries (for example a read-only share), instead
        // of discovering it partway through a long copy.
        let probe_dir = if is_dir {
            dst.as_path()
        } else {
            dst.parent().unwrap_or_else(|| Path::new("."))
        };
        let probe_result = ensure_destination_writable(probe_dir).await;
        let result = match probe_result {
            Err(err) => Err(err),
            Ok(()) if use_rsync => {
                task.set_running(Some("rsync"));
                match run_rsync(task, &src, &dst, is_dir).await {
                    Ok(()) => Ok(()),
                    Err(err) if is_unsupported_option(&err) => {
                        task.set_engine(Some("internal"));
                        run_internal(task, &src, &dst, is_dir).await
                    }
                    Err(err) => Err(err),
                }
            }
            Ok(()) => {
                task.set_running(Some("internal"));
                run_internal(task, &src, &dst, is_dir).await
            }
        };

        if let Err(err) = result {
            if !dest_existed {
                let _ = remove_path(&dst).await;
            }
            return Err(err);
        }

        if task.action == TaskAction::Move {
            if task.is_canceled() {
                if !dest_existed {
                    let _ = remove_path(&dst).await;
                }
                return Err(canceled());
            }
            if let Err(err) = remove_path(&src).await {
                return Err(err)
                    .with_context(|| format!("failed to remove source {}", task.source));
            }
        }
        Ok(())
    }
}
