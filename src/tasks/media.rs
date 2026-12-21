//! Media task actions: compat-scan (normalize/convert/subtitles follow).

use super::engine::canceled;
use super::info::relative_slash;
use super::{Task, TaskAction, TaskManager};
use crate::media::probe::{probe_file, MediaInfo};
use crate::media::profiles::{evaluate, Profile};
use crate::media::{is_media_file, CompatEntry, MediaConfig, MediaSnapshot, ProbeSummary, Reason};
use anyhow::{anyhow, Context, Result};
use hyper::Method;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

impl TaskManager {
    pub(super) async fn run_media(&self, task: &Task) -> Result<()> {
        match task.action {
            TaskAction::CompatScan => self.run_compat_scan(task).await,
            _ => unreachable!("run_media called for non-media action"),
        }
    }

    async fn run_compat_scan(&self, task: &Task) -> Result<()> {
        let config = media_config(task)?;
        let profile = task_profile(task, &config);
        let src = task.source_abs.clone();
        let meta = tokio::fs::symlink_metadata(&src)
            .await
            .with_context(|| format!("source {} is not readable", task.source))?;
        task.set_running(Some("ffprobe"));

        let (files, skipped) = collect_media_files(task, &src, &meta).await?;
        task.set_running(Some("ffprobe"));
        task.set_totals(0, files.len() as u64);

        let mut snapshot = MediaSnapshot {
            profile: Some(profile.id.clone()),
            skipped,
            ..MediaSnapshot::default()
        };
        task.set_media(snapshot.clone());

        if files.is_empty() {
            finish_scan(task, &config, &profile, "completed", &snapshot, None);
            return Ok(());
        }
        let toolchain = match config.ensure_tools().await {
            Ok(tc) => tc,
            Err(err) => {
                finish_scan(
                    task,
                    &config,
                    &profile,
                    "failed",
                    &snapshot,
                    Some(&err.to_string()),
                );
                return Err(err);
            }
        };
        let ffprobe = toolchain
            .ffprobe
            .clone()
            .ok_or_else(|| anyhow!("ffprobe not available after install"))?;

        for (path, file_meta) in &files {
            if task.is_canceled() {
                snapshot.scanned = task.snapshot().files_done;
                finish_scan(task, &config, &profile, "canceled", &snapshot, None);
                return Err(canceled());
            }
            let entry = match probe_with_cache(task, &config, &ffprobe, path, file_meta).await {
                Ok(info) => {
                    let report = evaluate(&info, &profile);
                    CompatEntry {
                        path: display_path(task, path),
                        compatible: report.compatible,
                        suggested_action: if report.compatible {
                            "none".to_string()
                        } else {
                            "normalize".to_string()
                        },
                        reasons: report.reasons,
                        probe: ProbeSummary::from_info(&info),
                    }
                }
                Err(err) => CompatEntry {
                    path: display_path(task, path),
                    compatible: false,
                    reasons: vec![Reason::new("probe_failed", err.to_string())],
                    suggested_action: "normalize".to_string(),
                    probe: ProbeSummary::default(),
                },
            };
            if !entry.compatible {
                snapshot.incompatible += 1;
            }
            snapshot.entries.push(entry);
            snapshot.scanned += 1;
            task.set_media(snapshot.clone());
            task.add_files(1);
        }
        finish_scan(task, &config, &profile, "completed", &snapshot, None);
        Ok(())
    }
}

fn media_config(task: &Task) -> Result<Arc<MediaConfig>> {
    task.media
        .clone()
        .ok_or_else(|| anyhow!("media features are not configured on this server"))
}

fn task_profile(task: &Task, config: &Arc<MediaConfig>) -> Profile {
    config.profiles.resolve(task.profile.as_deref()).clone()
}

fn display_path(task: &Task, path: &Path) -> String {
    format!("/{}", relative_slash(&task.serve_root, path))
}

fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

async fn probe_with_cache(
    task: &Task,
    config: &Arc<MediaConfig>,
    ffprobe: &Path,
    path: &Path,
    meta: &std::fs::Metadata,
) -> Result<MediaInfo> {
    let key = path.to_string_lossy().into_owned();
    let mtime = mtime_ms(meta);
    if let Some(store) = &config.store {
        if let Some(cached) = store.get_probe(&key, meta.len(), mtime) {
            return Ok(cached);
        }
    }
    let info = probe_file(ffprobe, path).await?;
    if let Some(store) = &config.store {
        store.put_probe(&key, meta.len(), mtime, &info);
    }
    let _ = task;
    Ok(info)
}

/// Collect media files under `src` (or `src` itself), respecting the task
/// owner's read access like the `info` scan. Returns (files, skipped).
async fn collect_media_files(
    task: &Task,
    src: &Path,
    meta: &std::fs::Metadata,
) -> Result<(Vec<(PathBuf, std::fs::Metadata)>, u64)> {
    if !meta.is_dir() {
        return Ok((
            if is_media_file(src) {
                vec![(src.to_path_buf(), meta.clone())]
            } else {
                Vec::new()
            },
            0,
        ));
    }
    let mut files = Vec::new();
    let mut skipped = 0u64;
    let mut stack = vec![src.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries = match tokio::fs::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        loop {
            let entry = match entries.next_entry().await {
                Ok(Some(entry)) => entry,
                Ok(None) => break,
                Err(_) => {
                    skipped += 1;
                    break;
                }
            };
            let path = entry.path();
            let entry_meta = match tokio::fs::symlink_metadata(&path).await {
                Ok(m) => m,
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            if task.auth.has_rules() {
                let rel = relative_slash(&task.serve_root, &path);
                let allowed = task
                    .auth
                    .can_access(task.owner.as_deref(), &rel, &Method::GET, &task.serve_root)
                    .await;
                if !allowed {
                    skipped += 1;
                    continue;
                }
            }
            let ft = entry_meta.file_type();
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() && is_media_file(&path) {
                files.push((path, entry_meta));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok((files, skipped))
}

fn finish_scan(
    task: &Task,
    config: &Arc<MediaConfig>,
    profile: &Profile,
    status: &str,
    snapshot: &MediaSnapshot,
    error: Option<&str>,
) {
    if let Some(store) = &config.store {
        let finished = crate::store::now_ms();
        store.save_scan(
            task.source.trim_start_matches('/'),
            &profile.id,
            status,
            task.created_at as i64,
            finished,
            snapshot.scanned,
            snapshot.incompatible,
            snapshot.skipped,
            error,
            &snapshot.entries,
        );
    }
}
