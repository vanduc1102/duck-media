//! Media features: tool detection (initially), then probe/profiles/convert/subtitles.

pub mod tools;

use crate::args::MediaArgs;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Shared media configuration, built once from `MediaArgs` at startup.
pub struct MediaConfig {
    pub ffmpeg_path: Option<PathBuf>,
    pub ffprobe_path: Option<PathBuf>,
    pub mkvmerge_path: Option<PathBuf>,
    pub tools_dir: PathBuf,
    pub install_missing_tools: bool,
    /// Serialises static-tool downloads.
    pub install_lock: Mutex<()>,
}

impl MediaConfig {
    pub fn from_args(media: &MediaArgs) -> Arc<Self> {
        Arc::new(Self {
            ffmpeg_path: media.ffmpeg_path.clone(),
            ffprobe_path: media.ffprobe_path.clone(),
            mkvmerge_path: media.mkvmerge_path.clone(),
            tools_dir: media.tools_dir_path(),
            install_missing_tools: media.install_missing_tools,
            install_lock: Mutex::new(()),
        })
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
