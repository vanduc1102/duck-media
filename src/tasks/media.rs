//! Media task actions: compat-scan (normalize/convert/subtitles follow).

use super::engine::{canceled, conflict_allows_overwrite};
use super::info::relative_slash;
use super::{Task, TaskAction, TaskManager};
use crate::media::convert;
use crate::media::probe::{probe_file, MediaInfo};
use crate::media::profiles::{evaluate, Profile};
use crate::media::subtitles::{opensubtitles_hash, pick_best_candidate, OpenSubtitlesClient};
use crate::media::{
    is_media_file, CompatEntry, MediaConfig, MediaSnapshot, ProbeSummary, Reason,
    SubtitleFetchResult,
};
use anyhow::{anyhow, Context, Result};
use hyper::Method;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

impl TaskManager {
    pub(super) async fn run_media(&self, task: &Task) -> Result<()> {
        match task.action {
            TaskAction::CompatScan => self.run_compat_scan(task).await,
            TaskAction::Normalize | TaskAction::Convert => self.run_convert(task).await,
            TaskAction::SubtitleSearch => self.run_subtitle_search(task).await,
            TaskAction::SubtitleDownload => self.run_subtitle_download(task).await,
            TaskAction::SubtitleFetch => self.run_subtitle_fetch(task).await,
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
    async fn run_convert(&self, task: &Task) -> Result<()> {
        let config = media_config(task)?;
        let profile = task_profile(task, &config);
        let src = task.source_abs.clone();
        let dst = task.destination_abs.clone();
        let src_meta = tokio::fs::symlink_metadata(&src)
            .await
            .with_context(|| format!("source {} is not readable", task.source))?;
        task.set_running(Some("ffmpeg"));

        let job_id = start_job(task, &config, Some(&profile.id), None);
        let result = self
            .run_convert_inner(task, &config, &profile, &src, &dst, &src_meta)
            .await;
        match &result {
            Ok(()) => finish_job(task, &config, job_id, "completed", None),
            Err(err) if task.is_canceled() => {
                finish_job(task, &config, job_id, "canceled", Some(&err.to_string()))
            }
            Err(err) => finish_job(task, &config, job_id, "failed", Some(&err.to_string())),
        }
        result
    }

    async fn run_convert_inner(
        &self,
        task: &Task,
        config: &Arc<MediaConfig>,
        profile: &Profile,
        src: &Path,
        dst: &Path,
        src_meta: &std::fs::Metadata,
    ) -> Result<()> {
        let toolchain = config.ensure_tools().await?;
        let ffmpeg = toolchain
            .ffmpeg
            .clone()
            .ok_or_else(|| anyhow!("ffmpeg not available"))?;
        let ffprobe = toolchain
            .ffprobe
            .clone()
            .ok_or_else(|| anyhow!("ffprobe not available"))?;

        let info = probe_with_cache(task, config, &ffprobe, src, src_meta).await?;
        let report = evaluate(&info, profile);
        let source_rel_key = relative_slash(&task.serve_root, src);
        let source_mtime = mtime_ms(src_meta);
        let mut snapshot = MediaSnapshot {
            profile: Some(profile.id.clone()),
            scanned: 1,
            ..MediaSnapshot::default()
        };

        if task.action == TaskAction::Normalize && report.compatible {
            snapshot.already_compatible = true;
            snapshot.output = Some(task.source.clone());
            task.set_media(snapshot);
            task.set_totals(src_meta.len(), 1);
            task.add_files(1);
            return Ok(());
        }

        // Skip files already normalized/converted unless Force is set (or the
        // source changed, the profile differs, or the recorded output is gone).
        if !task.force {
            if let Some(store) = &config.store {
                if let Some(record) = store.get_normalization(&source_rel_key) {
                    let output_exists = task.serve_root.join(&record.output_rel).is_file();
                    if output_exists
                        && record.source_size == src_meta.len()
                        && record.source_mtime_ms == source_mtime
                        && record.profile == profile.id
                    {
                        snapshot.already_normalized = true;
                        snapshot.output = Some(format!("/{}", record.output_rel));
                        snapshot.warnings.push(format!(
                            "already normalized to /{} (profile {}); enable Force to re-normalize",
                            record.output_rel, record.profile
                        ));
                        task.set_media(snapshot);
                        task.set_totals(src_meta.len(), 1);
                        task.add_files(1);
                        return Ok(());
                    }
                }
            }
        }

        if let Ok(dest_meta) = tokio::fs::symlink_metadata(dst).await {
            if dest_meta.is_dir() {
                anyhow::bail!("destination is a directory");
            }
            if dst != src && !conflict_allows_overwrite(task, src_meta, &dest_meta) {
                snapshot
                    .warnings
                    .push("destination exists and conflict policy skips it".into());
                snapshot.skipped = 1;
                task.set_media(snapshot);
                task.add_skipped(1, src_meta.len());
                return Ok(());
            }
        }
        if let Some(parent) = dst.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }

        let stem = src
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "output".to_string());
        let src_dir = src.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let final_sidecar = |lang: &str| src_dir.join(format!("{stem}.{lang}.srt"));
        let plan = convert::build_plan(
            src,
            &convert::partial_mp4_path(dst),
            &info,
            convert::ConvertOptions {
                profile,
                crf: config.crf,
                audio_language: task.audio_language.as_deref(),
                subtitle_language: task.preferred_subtitle_language.as_deref(),
            },
            &|lang| convert::partial_sidecar_path(&final_sidecar(lang)),
            &final_sidecar,
        );
        let retained: Vec<convert::SidecarPlan> = plan
            .sidecars
            .iter()
            .filter(|sc| {
                !sc.final_path.exists() || task.conflict == super::ConflictPolicy::Overwrite
            })
            .cloned()
            .collect();

        task.set_totals(src_meta.len(), 1);
        let _permit = config
            .transcode_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| anyhow!("media concurrency semaphore closed"))?;

        let partial = convert::partial_mp4_path(dst);
        let run_result = convert::run_ffmpeg(&ffmpeg, &plan.args, info.duration_secs, task).await;
        if let Err(err) = run_result {
            let _ = tokio::fs::remove_file(&partial).await;
            for sc in &plan.sidecars {
                let _ = tokio::fs::remove_file(&sc.temp_path).await;
            }
            return Err(err);
        }

        let out_meta = tokio::fs::metadata(&partial)
            .await
            .context("ffmpeg produced no output file")?;
        if out_meta.len() == 0 {
            let _ = tokio::fs::remove_file(&partial).await;
            anyhow::bail!("ffmpeg produced an empty output file");
        }

        // Verify the output actually satisfies the profile.
        let mut warnings = plan.warnings.clone();
        if plan.video_transcode {
            warnings.push("video transcoded to H.264 (source codec not in profile)".into());
        }
        match probe_file(&ffprobe, &partial).await {
            Ok(out_info) => {
                let out_report = evaluate(&out_info, profile);
                if !out_report.compatible {
                    for reason in &out_report.reasons {
                        warnings.push(format!("output still incompatible: {}", reason.message));
                    }
                }
            }
            Err(err) => {
                let _ = tokio::fs::remove_file(&partial).await;
                return Err(err).context("converted output failed verification probe");
            }
        }

        tokio::fs::rename(&partial, dst)
            .await
            .with_context(|| format!("failed to move output into place at {}", dst.display()))?;
        let mut done_sidecars = Vec::new();
        for sc in &retained {
            if sc.temp_path.exists() {
                tokio::fs::rename(&sc.temp_path, &sc.final_path).await?;
                done_sidecars.push(format!(
                    "/{}",
                    relative_slash(&task.serve_root, &sc.final_path)
                ));
            }
        }
        for sc in &plan.sidecars {
            let _ = tokio::fs::remove_file(&sc.temp_path).await;
        }

        if task.replace_source && dst != src {
            tokio::fs::remove_file(src)
                .await
                .with_context(|| format!("failed to remove source {}", task.source))?;
        }

        if let Some(store) = &config.store {
            let final_meta = tokio::fs::metadata(dst).await.ok();
            store.save_normalization(&crate::store::NormalizedRecord {
                source_rel: source_rel_key,
                output_rel: relative_slash(&task.serve_root, dst),
                profile: profile.id.clone(),
                source_size: src_meta.len(),
                source_mtime_ms: source_mtime,
                output_size: final_meta.as_ref().map(|m| m.len()).unwrap_or(0),
                output_mtime_ms: final_meta.as_ref().map(mtime_ms).unwrap_or(0),
                normalized_at: crate::store::now_ms(),
            });
        }

        snapshot.output = Some(task.destination.clone());
        snapshot.sidecars = done_sidecars;
        snapshot.warnings = warnings;
        task.set_media(snapshot);
        task.add_files(1);
        Ok(())
    }
    async fn run_subtitle_search(&self, task: &Task) -> Result<()> {
        let config = media_config(task)?;
        task.set_running(Some("opensubtitles"));
        let client = subtitle_client(&config)?;
        let src = task.source_abs.clone();
        let size = tokio::fs::metadata(&src).await.map(|m| m.len()).ok();
        let hash = opensubtitles_hash(&src).await.ok();
        let languages = if task.languages.is_empty() {
            config.subtitle_languages.clone()
        } else {
            task.languages.clone()
        };
        let mut candidates = Vec::new();
        if let (Some(hash), Some(size)) = (&hash, size) {
            candidates = client
                .search(Some(hash), Some(size), &languages, None)
                .await?;
        }
        if candidates.is_empty() {
            let stem = src
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
                .replace(['.', '_'], " ");
            let query = stem.trim().to_string();
            if !query.is_empty() {
                candidates = client.search(None, None, &languages, Some(&query)).await?;
            }
        }
        task.set_media(MediaSnapshot {
            subtitle_candidates: candidates,
            scanned: 1,
            ..MediaSnapshot::default()
        });
        Ok(())
    }

    async fn run_subtitle_download(&self, task: &Task) -> Result<()> {
        let config = media_config(task)?;
        let src = task.source_abs.clone();
        let file_id = task
            .subtitle_file_id
            .ok_or_else(|| anyhow!("file_id is required"))?;
        let language = task
            .subtitle_language
            .clone()
            .filter(|l| !l.is_empty())
            .or_else(|| task.languages.first().cloned())
            .unwrap_or_else(|| "en".to_string());
        task.set_running(Some("opensubtitles"));

        let job_id = start_job(task, &config, None, Some(&language));
        let result: Result<()> = async {
            let stem = src
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "subtitle".to_string());
            let dir = src.parent().map(|p| p.to_path_buf()).unwrap_or_default();
            let final_path = dir.join(format!("{stem}.{language}.srt"));
            if final_path.exists() && task.conflict == super::ConflictPolicy::Skip {
                task.set_media(MediaSnapshot {
                    warnings: vec!["subtitle sidecar already exists".into()],
                    skipped: 1,
                    ..MediaSnapshot::default()
                });
                task.add_skipped(1, 0);
                return Ok(());
            }
            let client = subtitle_client(&config)?;
            let bytes = client.download(file_id).await?;
            let temp = convert::partial_sidecar_path(&final_path);
            tokio::fs::write(&temp, &bytes)
                .await
                .context("failed to write subtitle file")?;
            tokio::fs::rename(&temp, &final_path)
                .await
                .context("failed to move subtitle into place")?;
            task.set_media(MediaSnapshot {
                output: Some(task.source.clone()),
                sidecars: vec![format!(
                    "/{}",
                    relative_slash(&task.serve_root, &final_path)
                )],
                scanned: 1,
                ..MediaSnapshot::default()
            });
            task.add_files(1);
            Ok(())
        }
        .await;
        match &result {
            Ok(()) => finish_job(task, &config, job_id, "completed", None),
            Err(err) if task.is_canceled() => {
                finish_job(task, &config, job_id, "canceled", Some(&err.to_string()))
            }
            Err(err) => finish_job(task, &config, job_id, "failed", Some(&err.to_string())),
        }
        result
    }
    async fn run_subtitle_fetch(&self, task: &Task) -> Result<()> {
        let config = media_config(task)?;
        let src = task.source_abs.clone();
        let meta = tokio::fs::symlink_metadata(&src)
            .await
            .with_context(|| format!("source {} is not readable", task.source))?;
        task.set_running(Some("opensubtitles"));
        let job_id = start_job(task, &config, None, None);
        let result = self
            .run_subtitle_fetch_inner(task, &config, &src, &meta)
            .await;
        match &result {
            Ok(()) => finish_job(task, &config, job_id, "completed", None),
            Err(err) if task.is_canceled() => {
                finish_job(task, &config, job_id, "canceled", Some(&err.to_string()))
            }
            Err(err) => finish_job(task, &config, job_id, "failed", Some(&err.to_string())),
        }
        result
    }

    async fn run_subtitle_fetch_inner(
        &self,
        task: &Task,
        config: &Arc<MediaConfig>,
        src: &Path,
        meta: &std::fs::Metadata,
    ) -> Result<()> {
        let client = subtitle_client(config)?;
        let languages: Vec<String> = if task.languages.is_empty() {
            config.subtitle_languages.clone()
        } else {
            task.languages.clone()
        };
        let (files, skipped) = collect_media_files(task, src, meta).await?;
        task.set_totals(0, files.len() as u64);
        let mut snapshot = MediaSnapshot {
            scanned: 0,
            skipped,
            ..MediaSnapshot::default()
        };
        task.set_media(snapshot.clone());
        for (path, file_meta) in &files {
            if task.is_canceled() {
                return Err(canceled());
            }
            let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "subtitle".to_string());
            let rel_path = format!("/{}", relative_slash(&task.serve_root, path));
            let plain_sidecar = dir.join(format!("{stem}.srt")).is_file();
            let mut missing: Vec<String> = Vec::new();
            for (idx, lang) in languages.iter().enumerate() {
                let sidecar = dir.join(format!("{stem}.{lang}.srt"));
                let exists = sidecar.is_file() || (idx == 0 && plain_sidecar);
                if exists {
                    snapshot.subtitle_results.push(SubtitleFetchResult {
                        path: rel_path.clone(),
                        language: lang.clone(),
                        status: "exists".into(),
                        sidecar: Some(format!("/{}", relative_slash(&task.serve_root, &sidecar))),
                        message: None,
                    });
                } else {
                    missing.push(lang.clone());
                }
            }
            if missing.is_empty() {
                snapshot.skipped += 1;
                snapshot.scanned += 1;
                task.add_skipped(1, 0);
                task.set_media(snapshot.clone());
                continue;
            }
            // With access rules, the user needs write access on the media file
            // to create a sidecar next to it.
            if task.auth.has_rules() {
                let rel = relative_slash(&task.serve_root, path);
                let allowed = task
                    .auth
                    .can_access(task.owner.as_deref(), &rel, &Method::PUT, &task.serve_root)
                    .await;
                if !allowed {
                    snapshot
                        .warnings
                        .push(format!("no write access: {rel_path}"));
                    for lang in &missing {
                        snapshot.subtitle_results.push(SubtitleFetchResult {
                            path: rel_path.clone(),
                            language: lang.clone(),
                            status: "failed".into(),
                            sidecar: None,
                            message: Some("permission denied".into()),
                        });
                    }
                    snapshot.scanned += 1;
                    snapshot.skipped += 1;
                    task.add_skipped(1, 0);
                    task.set_media(snapshot.clone());
                    continue;
                }
            }
            let size = Some(file_meta.len());
            let hash = opensubtitles_hash(path).await.ok();
            let mut candidates = Vec::new();
            let mut search_err: Option<String> = None;
            if let (Some(hash), Some(size)) = (&hash, size) {
                match client.search(Some(hash), Some(size), &missing, None).await {
                    Ok(found) => candidates = found,
                    Err(err) => search_err = Some(err.to_string()),
                }
            }
            if search_err.is_none() && candidates.is_empty() {
                let query = stem.replace(['.', '_'], " ");
                let query = query.trim().to_string();
                if !query.is_empty() {
                    match client.search(None, None, &missing, Some(&query)).await {
                        Ok(found) => candidates = found,
                        Err(err) => search_err = Some(err.to_string()),
                    }
                }
            }
            for lang in &missing {
                if let Some(err) = &search_err {
                    snapshot.subtitle_results.push(SubtitleFetchResult {
                        path: rel_path.clone(),
                        language: lang.clone(),
                        status: "failed".into(),
                        sidecar: None,
                        message: Some(err.clone()),
                    });
                    continue;
                }
                let Some(candidate) = pick_best_candidate(&candidates, lang) else {
                    snapshot.subtitle_results.push(SubtitleFetchResult {
                        path: rel_path.clone(),
                        language: lang.clone(),
                        status: "not_found".into(),
                        sidecar: None,
                        message: None,
                    });
                    continue;
                };
                match client.download(candidate.id).await {
                    Ok(bytes) => {
                        let final_path = dir.join(format!("{stem}.{lang}.srt"));
                        let temp = convert::partial_sidecar_path(&final_path);
                        let write_result: Result<()> = async {
                            tokio::fs::write(&temp, &bytes)
                                .await
                                .context("failed to write subtitle file")?;
                            tokio::fs::rename(&temp, &final_path)
                                .await
                                .context("failed to move subtitle into place")?;
                            Ok(())
                        }
                        .await;
                        match write_result {
                            Ok(()) => {
                                let sidecar_rel =
                                    format!("/{}", relative_slash(&task.serve_root, &final_path));
                                snapshot.sidecars.push(sidecar_rel.clone());
                                snapshot.subtitle_results.push(SubtitleFetchResult {
                                    path: rel_path.clone(),
                                    language: lang.clone(),
                                    status: "downloaded".into(),
                                    sidecar: Some(sidecar_rel),
                                    message: None,
                                });
                            }
                            Err(err) => {
                                let _ = tokio::fs::remove_file(&temp).await;
                                snapshot.subtitle_results.push(SubtitleFetchResult {
                                    path: rel_path.clone(),
                                    language: lang.clone(),
                                    status: "failed".into(),
                                    sidecar: None,
                                    message: Some(err.to_string()),
                                });
                            }
                        }
                    }
                    Err(err) => {
                        snapshot.subtitle_results.push(SubtitleFetchResult {
                            path: rel_path.clone(),
                            language: lang.clone(),
                            status: "failed".into(),
                            sidecar: None,
                            message: Some(err.to_string()),
                        });
                    }
                }
            }
            snapshot.scanned += 1;
            task.set_media(snapshot.clone());
            task.add_files(1);
        }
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

fn subtitle_client(config: &Arc<MediaConfig>) -> Result<OpenSubtitlesClient> {
    // User-saved settings (#30, #32) override config/env without a restart;
    // the API key can be saved from the subtitle dialog as well.
    let saved = config
        .store
        .as_ref()
        .map(|store| store.opensubtitles_settings());
    let api_key = saved
        .as_ref()
        .and_then(|s| s.api_key.clone())
        .or_else(|| config.opensubtitles_api_key.clone())
        .filter(|k| !k.is_empty())
        .ok_or_else(|| {
            anyhow!(
                "opensubtitles_not_configured: set --opensubtitles-api-key or save an API key in the subtitle dialog"
            )
        })?;
    let mut client = OpenSubtitlesClient::new(
        api_key,
        config.opensubtitles_username.clone(),
        config.opensubtitles_password.clone(),
    )?;
    if let Some(saved) = saved {
        client.apply_settings(saved.base_url, saved.username, saved.password);
    }
    Ok(client)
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

fn start_job(
    task: &Task,
    config: &Arc<MediaConfig>,
    profile: Option<&str>,
    language: Option<&str>,
) -> Option<i64> {
    config.store.as_ref().and_then(|store| {
        store.start_job(
            task.action.action_name(),
            task.source.trim_start_matches('/'),
            Some(task.destination.trim_start_matches('/')),
            profile,
            language,
        )
    })
}

fn finish_job(
    task: &Task,
    config: &Arc<MediaConfig>,
    job_id: Option<i64>,
    status: &str,
    error: Option<&str>,
) {
    let _ = task;
    if let (Some(store), Some(id)) = (&config.store, job_id) {
        store.finish_job(id, status, error);
    }
}
