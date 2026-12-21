//! Media features: tool detection (initially), then probe/profiles/convert/subtitles.
// Probe/profile/store APIs are consumed by the scan/convert tasks (#6/#7).
#![allow(dead_code)]

pub mod convert;
pub mod probe;
pub mod profiles;
pub mod subtitles;
pub mod tools;

use serde::Serialize;

/// File extensions treated as media for scanning/probe purposes.
pub const MEDIA_EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "m4v", "avi", "mov", "ts", "m2ts", "mts", "webm", "wmv", "flv", "mpg", "mpeg",
    "3gp", "ogv",
];

pub fn is_media_file(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            let ext = ext.to_lowercase();
            MEDIA_EXTENSIONS.contains(&ext.as_str())
        })
}

use crate::args::MediaArgs;
use crate::store::Store;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{Mutex, Semaphore};

/// One reason a file is (or is not) compatible with a profile.
#[derive(Debug, Clone, Serialize)]
pub struct Reason {
    pub code: String,
    pub message: String,
}

impl Reason {
    pub fn new(code: &str, message: String) -> Self {
        Self {
            code: code.to_string(),
            message,
        }
    }
}

/// Compact probe summary shown in scan reports.
#[derive(Debug, Clone, Default, Serialize, serde::Deserialize)]
pub struct ProbeSummary {
    pub container: String,
    pub video: Vec<String>,
    pub audio: Vec<String>,
    pub subtitles: Vec<String>,
}

impl ProbeSummary {
    pub fn from_info(info: &probe::MediaInfo) -> Self {
        Self {
            container: info.container.clone(),
            video: info.video.iter().map(|v| v.codec.clone()).collect(),
            audio: info.audio.iter().map(|a| a.codec.clone()).collect(),
            subtitles: info.subtitles.iter().map(|s| s.codec.clone()).collect(),
        }
    }
}

/// One file's entry in a compatibility scan report.
#[derive(Debug, Clone, Serialize)]
pub struct CompatEntry {
    pub path: String,
    pub compatible: bool,
    pub reasons: Vec<Reason>,
    pub suggested_action: String,
    pub probe: ProbeSummary,
}

/// One OpenSubtitles search result.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct SubtitleCandidate {
    pub id: u64,
    pub language: String,
    pub release: String,
    pub downloads: u64,
    pub hearing_impaired: bool,
    pub format: String,
}

/// One per-language outcome of a `subtitle-fetch` batch.
#[derive(Debug, Clone, Serialize)]
pub struct SubtitleFetchResult {
    pub path: String,
    pub language: String,
    /// `downloaded`, `exists`, `not_found` or `failed`.
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidecar: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Media details attached to a task snapshot (absent for copy/move/info).
#[derive(Debug, Clone, Default, Serialize)]
pub struct MediaSnapshot {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<CompatEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtitle_candidates: Vec<SubtitleCandidate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sidecars: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtitle_results: Vec<SubtitleFetchResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default)]
    pub already_compatible: bool,
    /// True when normalize/convert skipped the file because a stored
    /// normalization record matched (Force unchecked).
    #[serde(default)]
    pub already_normalized: bool,
    pub scanned: u64,
    pub incompatible: u64,
    pub skipped: u64,
}

/// Shared media configuration, built once from `MediaArgs` at startup.
pub struct MediaConfig {
    pub ffmpeg_path: Option<PathBuf>,
    pub ffprobe_path: Option<PathBuf>,
    pub mkvmerge_path: Option<PathBuf>,
    pub tools_dir: PathBuf,
    pub install_missing_tools: bool,
    /// Serialises static-tool downloads.
    pub install_lock: Mutex<()>,
    pub profiles: profiles::Profiles,
    pub store: Option<Arc<Store>>,
    pub crf: u32,
    /// Guards concurrent ffmpeg transcodes (`--media-concurrency`).
    pub transcode_sem: Arc<Semaphore>,
    pub subtitle_languages: Vec<String>,
    pub opensubtitles_api_key: Option<String>,
    pub opensubtitles_username: Option<String>,
    pub opensubtitles_password: Option<String>,
}

impl MediaConfig {
    pub fn from_args(media: &MediaArgs, store: Option<Arc<Store>>) -> anyhow::Result<Arc<Self>> {
        let profiles = profiles::load_profiles(media)?;
        Ok(Arc::new(Self {
            ffmpeg_path: media.ffmpeg_path.clone(),
            ffprobe_path: media.ffprobe_path.clone(),
            mkvmerge_path: media.mkvmerge_path.clone(),
            tools_dir: media.tools_dir_path(),
            install_missing_tools: media.install_missing_tools,
            install_lock: Mutex::new(()),
            profiles,
            store,
            crf: media.media_crf,
            transcode_sem: Arc::new(Semaphore::new(media.media_concurrency.max(1))),
            subtitle_languages: media.languages(),
            opensubtitles_api_key: media.opensubtitles_api_key.clone(),
            opensubtitles_username: media.opensubtitles_username.clone(),
            opensubtitles_password: media.opensubtitles_password.clone(),
        }))
    }

    /// Toolchain with ffmpeg/ffprobe present, downloading static builds
    /// first when allowed and missing.
    pub async fn ensure_tools(self: &Arc<Self>) -> anyhow::Result<tools::Toolchain> {
        tools::ensure_tools(self).await
    }

    pub fn detect(&self) -> tools::Toolchain {
        tools::detect(
            self.ffmpeg_path.as_deref(),
            self.ffprobe_path.as_deref(),
            self.mkvmerge_path.as_deref(),
            &self.tools_dir,
        )
    }
}

/// Remove orphaned conversion temp files left behind by a crash
/// (`*.duck-media-partial` sidecars and `*.duck-media-partial.mp4` outputs).
pub fn cleanup_stale_partials(root: &Path) -> usize {
    if !root.is_dir() {
        return 0;
    }
    let mut removed = 0;
    for entry in walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if (name.ends_with(".duck-media-partial") || name.ends_with(".duck-media-partial.mp4"))
            && std::fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    removed
}
