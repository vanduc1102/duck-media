//! Media features: tool detection (initially), then probe/profiles/convert/subtitles.
// Probe/profile/store APIs are consumed by the scan/convert tasks (#6/#7).
#![allow(dead_code)]

pub mod probe;
pub mod profiles;
pub mod tools;

use serde::Serialize;

use crate::args::MediaArgs;
use crate::store::Store;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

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
