//! Media features: tool detection (initially), then probe/profiles/convert/subtitles.
// Probe/profile APIs are consumed by the scan task (#6).
#![allow(dead_code)]

pub mod probe;
pub mod profiles;
pub mod tools;

use serde::Serialize;

use crate::args::MediaArgs;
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
}

impl MediaConfig {
    pub fn from_args(media: &MediaArgs) -> anyhow::Result<Arc<Self>> {
        let profiles = profiles::load_profiles(media)?;
        Ok(Arc::new(Self {
            ffmpeg_path: media.ffmpeg_path.clone(),
            ffprobe_path: media.ffprobe_path.clone(),
            mkvmerge_path: media.mkvmerge_path.clone(),
            tools_dir: media.tools_dir_path(),
            install_missing_tools: media.install_missing_tools,
            install_lock: Mutex::new(()),
            profiles,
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
