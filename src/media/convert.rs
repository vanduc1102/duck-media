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

const TEXT_SUBTITLE_CODECS: &[&str] =
    &["srt", "subrip", "ass", "ssa", "mov_text", "text", "webvtt"];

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

/// Options controlling one conversion run.
#[derive(Debug, Clone, Copy)]
pub struct ConvertOptions<'a> {
    pub profile: &'a Profile,
    pub crf: u32,
    /// Preferred audio language: matching tracks are mapped first and marked
    /// default (all tracks are kept).
    pub audio_language: Option<&'a str>,
    /// Preferred subtitle language: only matching text subtitles are extracted.
    pub subtitle_language: Option<&'a str>,
}

/// Case-insensitive language match accepting 2- or 3-letter ISO codes.
pub fn language_matches(actual: Option<&str>, wanted: &str) -> bool {
    let Some(actual) = actual.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return false;
    }
    let actual = actual.to_lowercase();
    let wanted = wanted.to_lowercase();
    if actual == wanted {
        return true;
    }
    canonical_language(&actual) == canonical_language(&wanted)
}

fn canonical_language(code: &str) -> String {
    let canonical = match code {
        "en" | "eng" => "en",
        "vi" | "vie" => "vi",
        "fr" | "fra" | "fre" => "fr",
        "de" | "deu" | "ger" => "de",
        "es" | "spa" => "es",
        "it" | "ita" => "it",
        "pt" | "por" => "pt",
        "ja" | "jpn" => "ja",
        "ko" | "kor" => "ko",
        "zh" | "zho" | "chi" => "zh",
        "ru" | "rus" => "ru",
        "th" | "tha" => "th",
        "id" | "ind" => "id",
        "ms" | "msa" | "may" => "ms",
        "ar" | "ara" => "ar",
        "hi" | "hin" => "hi",
        "nl" | "nld" | "dut" => "nl",
        "pl" | "pol" => "pl",
        "sv" | "swe" => "sv",
        "no" | "nor" => "no",
        "da" | "dan" => "da",
        "fi" | "fin" => "fi",
        "tr" | "tur" => "tr",
        "uk" | "ukr" => "uk",
        "cs" | "ces" | "cze" => "cs",
        "el" | "ell" | "gre" => "el",
        "he" | "heb" => "he",
        "ro" | "ron" | "rum" => "ro",
        "hu" | "hun" => "hu",
        "bg" | "bul" => "bg",
        "fil" | "tgl" => "fil",
        _ => return code.to_string(),
    };
    canonical.to_string()
}

/// Build the ffmpeg argv for converting `src` to the MP4 temp output
/// `dst_temp`, extracting text subtitles to sidecar temp files.
/// Stream-copy is used when streams already satisfy the profile.
pub fn build_plan(
    src: &Path,
    dst_temp: &Path,
    info: &MediaInfo,
    options: ConvertOptions<'_>,
    sidecar_temp: &dyn Fn(&str) -> PathBuf,
    sidecar_final: &dyn Fn(&str) -> PathBuf,
) -> ConvertPlan {
    let profile = options.profile;
    let crf = options.crf;
    let audio_language = options
        .audio_language
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let subtitle_language = options
        .subtitle_language
        .map(str::trim)
        .filter(|s| !s.is_empty());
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

    // Preferred audio language first (all tracks are kept).
    let mut audio_order: Vec<&super::probe::AudioStream> = info.audio.iter().collect();
    if let Some(lang) = audio_language {
        let (mut preferred, rest): (Vec<_>, Vec<_>) = info
            .audio
            .iter()
            .partition(|audio| language_matches(audio.language.as_deref(), lang));
        if preferred.is_empty() {
            warnings.push(format!(
                "no audio track matches language '{lang}'; kept original audio order"
            ));
        } else {
            preferred.extend(rest);
            audio_order = preferred;
        }
    }
    for audio in &audio_order {
        args.push("-map".into());
        args.push(format!("0:{}", audio.index));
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
    for (index, audio) in audio_order.iter().enumerate() {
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
        if let Some(lang) = audio.language.as_deref().filter(|l| !l.trim().is_empty()) {
            args.extend([
                format!("-metadata:s:a:{index}"),
                format!("language={}", lang.trim()),
            ]);
        }
    }
    if !audio_order.is_empty() {
        args.extend(["-disposition:a:0".into(), "default".into()]);
        for index in 1..audio_order.len() {
            args.extend([format!("-disposition:a:{index}"), "0".into()]);
        }
    }

    // Bitmap subtitles are always dropped with a warning.
    for sub in &info.subtitles {
        if !TEXT_SUBTITLE_CODECS.contains(&sub.codec.as_str()) {
            warnings.push(format!(
                "subtitle stream {} ({}) is bitmap/non-text and was dropped; OCR is not supported",
                sub.index, sub.codec
            ));
        }
    }
    let text_subs: Vec<&super::probe::SubtitleStream> = info
        .subtitles
        .iter()
        .filter(|sub| TEXT_SUBTITLE_CODECS.contains(&sub.codec.as_str()))
        .collect();
    let selected_subs: Vec<&super::probe::SubtitleStream> = match subtitle_language {
        Some(lang) => {
            let matched: Vec<_> = text_subs
                .iter()
                .copied()
                .filter(|sub| language_matches(sub.language.as_deref(), lang))
                .collect();
            if matched.is_empty() {
                if !text_subs.is_empty() {
                    warnings.push(format!(
                        "no text subtitle matches language '{lang}'; extracted all text subtitles"
                    ));
                }
                text_subs
            } else {
                matched
            }
        }
        None => text_subs,
    };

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
    for sub in selected_subs {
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
            ConvertOptions {
                profile: &profile,
                crf: 18,
                audio_language: None,
                subtitle_language: None,
            },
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
            ConvertOptions {
                profile: &profile,
                crf: 20,
                audio_language: None,
                subtitle_language: None,
            },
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
            ConvertOptions {
                profile: &profile,
                crf: 18,
                audio_language: None,
                subtitle_language: None,
            },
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
    fn text_subtitle_codecs_include_subrip_and_webvtt() {
        assert!(is_text_subtitle_codec("subrip"));
        assert!(is_text_subtitle_codec("srt"));
        assert!(is_text_subtitle_codec("webvtt"));
        assert!(!is_text_subtitle_codec("pgssub"));
    }

    #[test]
    fn language_matches_two_and_three_letter_codes() {
        assert!(language_matches(Some("eng"), "en"));
        assert!(language_matches(Some("en"), "eng"));
        assert!(language_matches(Some("VIE"), "vi"));
        assert!(language_matches(Some("fre"), "fr"));
        assert!(language_matches(Some("deu"), "ger"));
        assert!(!language_matches(Some("eng"), "vi"));
        assert!(!language_matches(None, "en"));
        assert!(!language_matches(Some("en"), ""));
    }

    fn language_stream(index: u64, lang: &str) -> AudioStream {
        AudioStream {
            index,
            codec: "aac".into(),
            channels: 2,
            channel_layout: None,
            language: Some(lang.into()),
        }
    }

    fn plan_with_languages(
        audio: Vec<AudioStream>,
        audio_language: Option<&str>,
        subtitle_language: Option<&str>,
    ) -> ConvertPlan {
        let profile = presets().into_iter().find(|p| p.id == "lg-safe").unwrap();
        let mut info = sample();
        info.audio = audio;
        build_plan(
            Path::new("/lib/movie.mkv"),
            Path::new("/lib/movie.partial.mp4"),
            &info,
            ConvertOptions {
                profile: &profile,
                crf: 18,
                audio_language,
                subtitle_language,
            },
            &|lang| PathBuf::from(format!("/lib/movie.{lang}.srt.partial")),
            &|lang| PathBuf::from(format!("/lib/movie.{lang}.srt")),
        )
    }

    #[test]
    fn audio_language_orders_default_and_preserves_metadata() {
        let plan = plan_with_languages(
            vec![language_stream(1, "fra"), language_stream(2, "eng")],
            Some("en"),
            None,
        );
        let joined = plan.args.join(" ");
        let en_pos = joined.find("-map 0:2").expect("en map");
        let fr_pos = joined.find("-map 0:1").expect("fr map");
        assert!(en_pos < fr_pos, "{joined}");
        assert!(joined.contains("-disposition:a:0 default"), "{joined}");
        assert!(joined.contains("-disposition:a:1 0"), "{joined}");
        assert!(joined.contains("-metadata:s:a:0 language=eng"), "{joined}");
        assert!(joined.contains("-metadata:s:a:1 language=fra"), "{joined}");
    }

    #[test]
    fn unmatched_audio_language_keeps_order_with_warning() {
        let plan = plan_with_languages(vec![language_stream(1, "eng")], Some("ja"), None);
        let joined = plan.args.join(" ");
        assert!(joined.contains("-map 0:1"), "{joined}");
        assert!(plan
            .warnings
            .iter()
            .any(|w| w.contains("no audio track matches language 'ja'")));
    }

    #[test]
    fn subtitle_language_filters_extracted_sidecars() {
        let plan = plan_with_languages(vec![], None, Some("en"));
        assert_eq!(plan.sidecars.len(), 1);
        assert_eq!(
            plan.sidecars[0].final_path,
            PathBuf::from("/lib/movie.eng.srt")
        );
        let joined = plan.args.join(" ");
        assert!(
            !joined.contains("-map 0:3"),
            "bitmap sub not extracted: {joined}"
        );

        // No matching text subtitle falls back to all text subtitles + warning.
        let fallback = plan_with_languages(vec![], None, Some("vi"));
        assert_eq!(fallback.sidecars.len(), 1);
        assert_eq!(
            fallback.sidecars[0].final_path,
            PathBuf::from("/lib/movie.eng.srt")
        );
        assert!(fallback
            .warnings
            .iter()
            .any(|w| w.contains("no text subtitle matches language 'vi'")));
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
