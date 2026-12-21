//! Locating ffmpeg/ffprobe/mkvmerge on this Linux host.

use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Stdio;

#[derive(Debug, Clone, Default, Serialize)]
pub struct ToolInfo {
    pub found: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Toolchain {
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
    pub mkvmerge: Option<PathBuf>,
}

impl Toolchain {
    pub fn has_ffmpeg(&self) -> bool {
        self.ffmpeg.is_some() && self.ffprobe.is_some()
    }

    pub fn status_json(&self, tools_dir: &Path) -> serde_json::Value {
        serde_json::json!({
            "ffmpeg": info(&self.ffmpeg),
            "ffprobe": info(&self.ffprobe),
            "mkvmerge": info(&self.mkvmerge),
            "tools_dir": tools_dir.display().to_string(),
            "hint": if self.has_ffmpeg() { "" } else {
                "Install ffmpeg/ffprobe (e.g. apt install ffmpeg)"
            },
        })
    }
}

fn info(path: &Option<PathBuf>) -> ToolInfo {
    match path {
        Some(p) => ToolInfo {
            found: true,
            path: Some(p.display().to_string()),
            version: tool_version(p),
        },
        None => ToolInfo::default(),
    }
}

fn tool_version(path: &Path) -> Option<String> {
    let out = std::process::Command::new(path)
        .arg("-version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines().next().map(|l| l.trim().to_string())
}

/// Resolve a tool: explicit config path > `<tools-dir>/bin` > `PATH`.
pub fn detect(
    ffmpeg: Option<&Path>,
    ffprobe: Option<&Path>,
    mkvmerge: Option<&Path>,
    tools_dir: &Path,
) -> Toolchain {
    Toolchain {
        ffmpeg: find("ffmpeg", ffmpeg, tools_dir),
        ffprobe: find("ffprobe", ffprobe, tools_dir),
        mkvmerge: find("mkvmerge", mkvmerge, tools_dir),
    }
}

fn find(name: &str, explicit: Option<&Path>, tools_dir: &Path) -> Option<PathBuf> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Some(p.to_path_buf());
        }
        // An explicit but missing path means "not here": fall through to
        // the bundled tools dir and PATH rather than failing hard.
    }
    let bundled = tools_dir.join("bin").join(name);
    if bundled.is_file() {
        return Some(bundled);
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_prefers_bundled_over_path() {
        let dir = assert_fs::TempDir::new().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("ffmpeg"), b"x").unwrap();
        let tc = detect(None, None, None, dir.path());
        assert_eq!(tc.ffmpeg, Some(bin.join("ffmpeg")));
    }
}
