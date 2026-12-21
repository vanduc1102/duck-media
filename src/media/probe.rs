//! ffprobe wrapper: parse one media file into `MediaInfo`.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VideoStream {
    pub index: u64,
    pub codec: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<i64>,
    pub width: u64,
    pub height: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pix_fmt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioStream {
    pub index: u64,
    pub codec: String,
    pub channels: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_layout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SubtitleStream {
    pub index: u64,
    pub codec: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub forced: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    /// ffprobe `format.format_name` (comma-separated, e.g. "mov,mp4,…").
    pub container: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f64>,
    pub size_bytes: u64,
    #[serde(default)]
    pub video: Vec<VideoStream>,
    #[serde(default)]
    pub audio: Vec<AudioStream>,
    #[serde(default)]
    pub subtitles: Vec<SubtitleStream>,
}

/// Probe with the SQLite cache (keyed by path+size+mtime): unchanged files
/// are not re-probed.
pub async fn probe_cached(
    store: Option<&crate::store::Store>,
    ffprobe: &Path,
    path: &Path,
    meta: &std::fs::Metadata,
) -> Result<MediaInfo> {
    let key = path.to_string_lossy().into_owned();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    if let Some(store) = store {
        if let Some(cached) = store.get_probe(&key, meta.len(), mtime) {
            return Ok(cached);
        }
    }
    let info = probe_file(ffprobe, path).await?;
    if let Some(store) = store {
        store.put_probe(&key, meta.len(), mtime, &info);
    }
    Ok(info)
}

pub async fn probe_file(ffprobe: &Path, path: &Path) -> Result<MediaInfo> {
    let mut cmd = tokio::process::Command::new(ffprobe);
    cmd.arg("-v")
        .arg("quiet")
        .arg("-print_format")
        .arg("json")
        .arg("-show_format")
        .arg("-show_streams")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .context("ffprobe timed out")??;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let hint = stderr.lines().next().unwrap_or("unknown error");
        bail!("ffprobe failed for {}: {}", path.display(), hint.trim());
    }
    parse_ffprobe_json(&output.stdout, path)
}

pub fn parse_ffprobe_json(bytes: &[u8], path: &Path) -> Result<MediaInfo> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).context("invalid ffprobe output")?;
    let size_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut info = MediaInfo {
        size_bytes,
        ..MediaInfo::default()
    };
    if let Some(format) = value.get("format") {
        info.container = str_of(format, "format_name");
        info.duration_secs = str_of(format, "duration").parse::<f64>().ok();
        if info.size_bytes == 0 {
            info.size_bytes = str_of(format, "size").parse::<u64>().unwrap_or(0);
        }
    }
    let streams = value
        .get("streams")
        .and_then(|s| s.as_array())
        .cloned()
        .unwrap_or_default();
    for stream in &streams {
        let index = u64_of(stream, "index");
        let codec = str_of(stream, "codec_name");
        let tags = stream.get("tags");
        let language = tags
            .and_then(|t| t.get("language"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let title = tags
            .and_then(|t| t.get("title"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        match str_of(stream, "codec_type").as_str() {
            "video" => {
                let attached_pic = stream
                    .get("disposition")
                    .and_then(|d| d.get("attached_pic"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                if attached_pic != 0 {
                    continue;
                }
                info.video.push(VideoStream {
                    index,
                    codec,
                    profile: opt_str(stream, "profile"),
                    level: stream.get("level").and_then(|v| v.as_i64()),
                    width: u64_of(stream, "width"),
                    height: u64_of(stream, "height"),
                    fps: fps_of(stream),
                    pix_fmt: opt_str(stream, "pix_fmt"),
                    bit_depth: u64_of_opt(stream, "bits_per_raw_sample")
                        .or_else(|| u64_of_opt(stream, "bits_per_sample")),
                });
            }
            "audio" => info.audio.push(AudioStream {
                index,
                codec,
                channels: u64_of(stream, "channels"),
                channel_layout: opt_str(stream, "channel_layout"),
                language: language.clone(),
            }),
            "subtitle" => {
                let forced = stream
                    .get("disposition")
                    .and_then(|d| d.get("forced"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0)
                    != 0;
                info.subtitles.push(SubtitleStream {
                    index,
                    codec,
                    language,
                    title,
                    forced,
                });
            }
            _ => {}
        }
    }
    Ok(info)
}

fn fps_of(stream: &serde_json::Value) -> Option<f64> {
    for key in ["avg_frame_rate", "r_frame_rate"] {
        let raw = str_of(stream, key);
        if raw == "0/0" || raw.is_empty() {
            continue;
        }
        if let Some((num, den)) = raw.split_once('/') {
            if let (Ok(n), Ok(d)) = (num.parse::<f64>(), den.parse::<f64>()) {
                if d > 0.0 {
                    return Some(n / d);
                }
            }
        } else if let Ok(v) = raw.parse::<f64>() {
            return Some(v);
        }
    }
    None
}

fn str_of(value: &serde_json::Value, key: &str) -> String {
    match value.get(key) {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn opt_str(value: &serde_json::Value, key: &str) -> Option<String> {
    let s = str_of(value, key);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn u64_of(value: &serde_json::Value, key: &str) -> u64 {
    u64_of_opt(value, key).unwrap_or(0)
}

fn u64_of_opt(value: &serde_json::Value, key: &str) -> Option<u64> {
    match value.get(key) {
        Some(serde_json::Value::Number(n)) => n.as_u64(),
        Some(serde_json::Value::String(s)) => s.parse::<u64>().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{
      "streams": [
        {"index":0,"codec_name":"hevc","codec_type":"video","profile":"Main 10","level":123,
         "width":3840,"height":2160,"avg_frame_rate":"24000/1001","pix_fmt":"yuv420p10le",
         "disposition":{"attached_pic":0}},
        {"index":1,"codec_name":"dts","codec_type":"audio","channels":6,
         "channel_layout":"5.1(side)","tags":{"language":"eng"}},
        {"index":2,"codec_name":"pgssub","codec_type":"subtitle",
         "tags":{"language":"eng"}},
        {"index":3,"codec_name":"mjpeg","codec_type":"video","disposition":{"attached_pic":1}}
      ],
      "format": {"format_name":"matroska,webm","duration":"5420.5","size":"1234567"}
    }"#;

    #[test]
    fn parses_fixture_and_skips_attached_pic() {
        let dir = assert_fs::TempDir::new().unwrap();
        let file = dir.path().join("movie.mkv");
        std::fs::write(&file, b"x").unwrap();
        let info = parse_ffprobe_json(FIXTURE.as_bytes(), &file).unwrap();
        assert_eq!(info.container, "matroska,webm");
        assert_eq!(info.duration_secs, Some(5420.5));
        assert_eq!(info.video.len(), 1);
        assert_eq!(info.video[0].codec, "hevc");
        assert_eq!(info.video[0].profile.as_deref(), Some("Main 10"));
        assert_eq!(info.video[0].width, 3840);
        assert!((info.video[0].fps.unwrap() - 23.976).abs() < 0.01);
        assert_eq!(info.audio.len(), 1);
        assert_eq!(info.audio[0].codec, "dts");
        assert_eq!(info.audio[0].language.as_deref(), Some("eng"));
        assert_eq!(info.subtitles[0].language.as_deref(), Some("eng"));
    }
}
