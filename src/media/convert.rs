//! ffmpeg conversion engine: build an argv from probe+profile, run it
//! with progress + cancellation.

use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};

use super::probe::MediaInfo;
use super::profiles::Profile;
use crate::tasks::Task;

const TEXT_SUBTITLE_CODECS: &[&str] = &["srt", "ass", "ssa", "mov_text", "text"];

/// Whether a subtitle codec is text-based (can be extracted as SRT/WebVTT).
pub fn is_text_subtitle_codec(codec: &str) -> bool {
    TEXT_SUBTITLE_CODECS.contains(&codec)
}

#[derive(Debug, Clone)]
pub struct SidecarPlan {
    pub temp_path: PathBuf,
    pub final_path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct ConvertPlan {
    pub args: Vec<String>,
    pub sidecars: Vec<SidecarPlan>,
    pub video_transcode: bool,
    pub warnings: Vec<String>,
}

/// Build the ffmpeg argv for converting `src` to the MP4 temp output
/// `dst_temp`, extracting text subtitles to sidecar temp files.
/// Stream-copy is used when streams already satisfy the profile.
pub fn build_plan(
    src: &Path,
    dst_temp: &Path,
    info: &MediaInfo,
    profile: &Profile,
    crf: u32,
    sidecar_temp: &dyn Fn(&str) -> PathBuf,
    sidecar_final: &dyn Fn(&str) -> PathBuf,
) -> ConvertPlan {
    let mut warnings = Vec::new();
    let mut args: Vec<String> = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-nostdin".into(),
        "-stats_period".into(),
        "1".into(),
        "-y".into(),
        "-i".into(),
        src.display().to_string(),
    ];

    let video_transcode = info
        .video
        .first()
        .is_some_and(|v| !profile.video_codecs.contains(&v.codec));
    args.push("-map".into());
    args.push("0:v:0".into());
    if !info.audio.is_empty() {
        args.push("-map".into());
        args.push("0:a".into());
    }
    if video_transcode {
        args.extend([
            "-c:v".into(),
            "libx264".into(),
            "-preset".into(),
            "medium".into(),
            "-crf".into(),
            crf.to_string(),
        ]);
        let video = &info.video[0];
        let over_height = profile.max_height.is_some_and(|max| video.height > max);
        let over_width = profile.max_width.is_some_and(|max| video.width > max);
        if over_height || over_width {
            let max_w = profile.max_width.unwrap_or(video.width).to_string();
            let max_h = profile.max_height.unwrap_or(video.height).to_string();
            args.extend([
                "-vf".into(),
                format!(
                    "scale='min({max_w},iw)':'min({max_h},ih)':force_original_aspect_ratio=decrease"
                ),
            ]);
        }
    } else {
        args.extend(["-c:v".into(), "copy".into()]);
    }

    // Per-stream audio decisions: copy streams that already satisfy the
    // profile, transcode only offending ones (and downmix over-limit channels).
    for (index, audio) in info.audio.iter().enumerate() {
        let codec_allowed = profile.audio_codecs.contains(&audio.codec);
        let channels_ok = audio.channels <= profile.max_audio_channels;
        if codec_allowed && channels_ok {
            args.extend([format!("-c:a:{index}"), "copy".into()]);
        } else {
            args.extend([
                format!("-c:a:{index}"),
                "aac".into(),
                format!("-b:a:{index}"),
                "192k".into(),
            ]);
            if !channels_ok {
                args.extend([
                    format!("-ac:a:{index}"),
                    profile.max_audio_channels.to_string(),
                ]);
            }
        }
    }

    args.extend([
        "-map_metadata".into(),
        "-1".into(),
        "-f".into(),
        "mp4".into(),
        "-movflags".into(),
        "+faststart".into(),
        dst_temp.display().to_string(),
    ]);

    let mut sidecars = Vec::new();
    let mut used_langs: Vec<String> = Vec::new();
    for sub in &info.subtitles {
        if TEXT_SUBTITLE_CODECS.contains(&sub.codec.as_str()) {
            let mut lang = sub
                .language
                .clone()
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| "und".to_string());
            if used_langs.contains(&lang) {
                lang = format!("{lang}-{}", sub.index);
            }
            used_langs.push(lang.clone());
            let temp = sidecar_temp(&lang);
            let fin = sidecar_final(&lang);
            args.extend([
                "-map".into(),
                format!("0:{}", sub.index),
                "-c:s".into(),
                "srt".into(),
                "-f".into(),
                "srt".into(),
                temp.display().to_string(),
            ]);
            sidecars.push(SidecarPlan {
                temp_path: temp,
                final_path: fin,
            });
        } else {
            warnings.push(format!(
                "subtitle stream {} ({}) is bitmap/non-text and was dropped; OCR is not supported",
                sub.index, sub.codec
            ));
        }
    }

    ConvertPlan {
        args,
        sidecars,
        video_transcode,
        warnings,
    }
}

/// Temp output path for a conversion destination (`<dst>.duck-media-partial.mp4`
/// collapsed to `<stem>.duck-media-partial.mp4` in the same directory).
pub fn partial_mp4_path(destination: &Path) -> PathBuf {
    let stem = destination
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "output".to_string());
    destination.with_file_name(format!("{stem}.duck-media-partial.mp4"))
}

pub fn partial_sidecar_path(final_path: &Path) -> PathBuf {
    let name = final_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "subtitle.srt".to_string());
    final_path.with_file_name(format!("{name}.duck-media-partial"))
}

pub async fn run_ffmpeg(
    ffmpeg: &Path,
    args: &[String],
    duration_secs: Option<f64>,
    task: &Task,
) -> Result<()> {
    let mut cmd = tokio::process::Command::new(ffmpeg);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().context("failed to start ffmpeg")?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("missing ffmpeg stderr"))?;
    let mut lines = BufReader::new(stderr).lines();
    let mut tail: Vec<String> = Vec::new();
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(250)) => {
                if task.is_canceled() {
                    let _ = child.kill().await;
                    bail!("canceled");
                }
            }
            line = lines.next_line() => {
                match line.context("failed to read ffmpeg output")? {
                    Some(line) => {
                        if let Some(pct) = progress_percent(&line, duration_secs) {
                            task.set_percent(pct);
                        }
                        tail.push(line);
                        if tail.len() > 8 { tail.remove(0); }
                    }
                    None => break,
                }
            }
        }
    }
    let status = child.wait().await.context("failed to wait for ffmpeg")?;
    if !status.success() {
        let message = tail
            .iter()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("; ");
        if message.is_empty() {
            bail!("ffmpeg exited with {status}");
        }
        bail!("{message}");
    }
    Ok(())
}

fn progress_percent(line: &str, duration_secs: Option<f64>) -> Option<u8> {
    let total = duration_secs?;
    if total <= 0.0 {
        return None;
    }
    let idx = line.find("time=")?;
    let rest = &line[idx + 5..];
    let stamp = rest.split_whitespace().next()?;
    let mut parts = stamp.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    let elapsed = h * 3600.0 + m * 60.0 + s;
    Some(((elapsed / total) * 100.0).clamp(0.0, 100.0) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::probe::{AudioStream, MediaInfo, SubtitleStream, VideoStream};
    use crate::media::profiles::presets;
    use std::path::PathBuf;

    fn sample() -> MediaInfo {
        MediaInfo {
            container: "matroska,webm".into(),
            duration_secs: Some(100.0),
            size_bytes: 1,
            video: vec![VideoStream {
                index: 0,
                codec: "h264".into(),
                width: 1920,
                height: 1080,
                ..VideoStream::default()
            }],
            audio: vec![AudioStream {
                index: 1,
                codec: "dts".into(),
                channels: 6,
                ..AudioStream::default()
            }],
            subtitles: vec![
                SubtitleStream {
                    index: 2,
                    codec: "ass".into(),
                    language: Some("eng".into()),
                    ..SubtitleStream::default()
                },
                SubtitleStream {
                    index: 3,
                    codec: "pgssub".into(),
                    language: Some("vie".into()),
                    ..SubtitleStream::default()
                },
            ],
        }
    }

    #[test]
    fn plan_copies_video_transcodes_dts_extracts_text_subs() {
        let profile = presets().into_iter().find(|p| p.id == "lg-safe").unwrap();
        let plan = build_plan(
            Path::new("/lib/movie.mkv"),
            &partial_mp4_path(Path::new("/lib/movie.mp4")),
            &sample(),
            &profile,
            18,
            &|lang| PathBuf::from(format!("/lib/movie.{lang}.srt.duck-media-partial")),
            &|lang| PathBuf::from(format!("/lib/movie.{lang}.srt")),
        );
        let joined = plan.args.join(" ");
        assert!(joined.contains("-c:v copy"), "{joined}");
        assert!(joined.contains("-c:a:0 aac -b:a:0 192k"), "{joined}");
        assert!(!joined.contains("-ac:a:0"), "{joined}");
        assert!(joined.contains("-map 0:2"), "{joined}");
        assert!(!joined.contains("0:3"), "{joined}");
        assert!(!plan.video_transcode);
        assert_eq!(plan.sidecars.len(), 1);
        assert_eq!(
            plan.sidecars[0].final_path,
            PathBuf::from("/lib/movie.eng.srt")
        );
        assert_eq!(plan.warnings.len(), 1);
        assert!(plan.warnings[0].contains("pgssub"));
    }

    #[test]
    fn plan_transcodes_unsupported_video() {
        let profile = presets().into_iter().find(|p| p.id == "lg-safe").unwrap();
        let mut info = sample();
        info.video[0].codec = "av1".into();
        let plan = build_plan(
            Path::new("/lib/movie.mkv"),
            Path::new("/tmp/out.mp4"),
            &info,
            &profile,
            20,
            &|_| PathBuf::from("/tmp/x.srt"),
            &|_| PathBuf::from("/lib/x.srt"),
        );
        assert!(plan.video_transcode);
        assert!(plan.args.join(" ").contains("libx264"));
        assert!(plan.args.join(" ").contains("-crf 20"));
    }

    fn audio_test_info(audio: Vec<AudioStream>) -> MediaInfo {
        let mut info = sample();
        info.audio = audio;
        info.subtitles.clear();
        info
    }

    fn audio_stream(codec: &str, channels: u64) -> AudioStream {
        AudioStream {
            index: 1,
            codec: codec.to_string(),
            channels,
            ..AudioStream::default()
        }
    }

    fn plan_for_audio(audio: Vec<AudioStream>, profile_id: &str) -> String {
        let profile = presets().into_iter().find(|p| p.id == profile_id).unwrap();
        let info = audio_test_info(audio);
        build_plan(
            Path::new("/lib/movie.mkv"),
            Path::new("/lib/movie.partial.mp4"),
            &info,
            &profile,
            18,
            &|_| PathBuf::from("/tmp/x.srt"),
            &|_| PathBuf::from("/lib/x.srt"),
        )
        .args
        .join(" ")
    }

    #[test]
    fn mixed_audio_tracks_keep_allowed_copy() {
        let joined = plan_for_audio(
            vec![audio_stream("aac", 2), audio_stream("dts", 6)],
            "lg-safe",
        );
        assert!(joined.contains("-c:a:0 copy"), "{joined}");
        assert!(joined.contains("-c:a:1 aac -b:a:1 192k"), "{joined}");
        assert!(!joined.contains("-ac:a:0"), "{joined}");
        assert!(!joined.contains("-ac:a:1"), "{joined}");
    }

    #[test]
    fn eight_channel_audio_downmixes_to_profile_max() {
        let safe = plan_for_audio(vec![audio_stream("aac", 8)], "lg-safe");
        assert!(safe.contains("-c:a:0 aac"), "{safe}");
        assert!(safe.contains("-ac:a:0 6"), "{safe}");
        let hd = plan_for_audio(vec![audio_stream("aac", 6)], "lg-1080p");
        assert!(hd.contains("-c:a:0 aac"), "{hd}");
        assert!(hd.contains("-ac:a:0 2"), "{hd}");
    }

    #[test]
    fn compliant_audio_is_copied_and_no_audio_emits_no_audio_args() {
        let safe = plan_for_audio(vec![audio_stream("aac", 6)], "lg-safe");
        assert!(safe.contains("-c:a:0 copy"), "{safe}");
        assert!(!safe.contains("-ac:a"), "{safe}");
        let none = plan_for_audio(vec![], "lg-safe");
        assert!(!none.contains("-c:a"), "{none}");
    }

    #[test]
    fn progress_parsing() {
        assert_eq!(
            progress_percent("frame= 100 time=00:00:50.00 speed=2x", Some(100.0)),
            Some(50)
        );
        assert_eq!(progress_percent("nothing", Some(100.0)), None);
        assert_eq!(progress_percent("time=00:00:50.00", None), None);
    }
}
