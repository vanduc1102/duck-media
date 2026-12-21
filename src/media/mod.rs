//! Media features: tool detection (initially), then probe/profiles/convert/subtitles.

pub mod tools;

use crate::args::MediaArgs;
use std::path::PathBuf;
use std::sync::Arc;

/// Shared media configuration, built once from `MediaArgs` at startup.
pub struct MediaConfig {
    pub ffmpeg_path: Option<PathBuf>,
    pub ffprobe_path: Option<PathBuf>,
    pub mkvmerge_path: Option<PathBuf>,
    pub tools_dir: PathBuf,
}

impl MediaConfig {
    pub fn from_args(media: &MediaArgs) -> Arc<Self> {
        Arc::new(Self {
            ffmpeg_path: media.ffmpeg_path.clone(),
            ffprobe_path: media.ffprobe_path.clone(),
            mkvmerge_path: media.mkvmerge_path.clone(),
            tools_dir: media.tools_dir_path(),
        })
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
