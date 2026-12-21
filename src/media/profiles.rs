//! LG TV compatibility profiles: presets + a custom YAML profile.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::probe::MediaInfo;
use super::Reason;
use crate::args::MediaArgs;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub containers: Vec<String>,
    pub video_codecs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height: Option<u64>,
    pub audio_codecs: Vec<String>,
    pub max_audio_channels: u64,
    /// Embedded text subtitles allowed (bitmap subs never are).
    #[serde(default)]
    pub allow_embedded_subtitles: bool,
}

impl Profile {
    #[allow(clippy::too_many_arguments)]
    fn new(
        id: &str,
        containers: &[&str],
        video: &[&str],
        max_w: Option<u64>,
        max_h: Option<u64>,
        audio: &[&str],
        max_ch: u64,
        embedded_subs: bool,
    ) -> Self {
        Self {
            id: id.to_string(),
            containers: containers.iter().map(|s| s.to_string()).collect(),
            video_codecs: video.iter().map(|s| s.to_string()).collect(),
            max_width: max_w,
            max_height: max_h,
            audio_codecs: audio.iter().map(|s| s.to_string()).collect(),
            max_audio_channels: max_ch,
            allow_embedded_subtitles: embedded_subs,
        }
    }
}

pub fn presets() -> Vec<Profile> {
    vec![
        Profile::new(
            "lg-safe",
            &["mp4", "mov"],
            &["h264", "hevc"],
            Some(3840),
            Some(2160),
            &["aac", "mp3"],
            6,
            false,
        ),
        Profile::new(
            "lg-1080p",
            &["mp4", "mov"],
            &["h264"],
            Some(1920),
            Some(1080),
            &["aac", "mp3"],
            2,
            false,
        ),
        Profile::new(
            "lg-hevc",
            &["mp4", "mov"],
            &["hevc"],
            Some(3840),
            Some(2160),
            &["aac", "ac3", "eac3"],
            6,
            false,
        ),
        Profile::new(
            "lg-remux",
            &["mp4", "mov", "matroska"],
            &["h264", "hevc", "vp9", "mpeg4"],
            None,
            None,
            &["aac", "mp3", "ac3", "eac3"],
            8,
            true,
        ),
    ]
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ProfileFile {
    id: Option<String>,
    containers: Vec<String>,
    video_codecs: Vec<String>,
    max_width: Option<u64>,
    max_height: Option<u64>,
    audio_codecs: Vec<String>,
    max_audio_channels: u64,
    allow_embedded_subtitles: bool,
}

#[derive(Debug, Clone)]
pub struct Profiles {
    pub default_id: String,
    pub list: Vec<Profile>,
}

impl Profiles {
    pub fn get(&self, id: &str) -> Option<&Profile> {
        self.list.iter().find(|p| p.id == id)
    }

    pub fn resolve<'a>(&'a self, id: Option<&str>) -> &'a Profile {
        id.and_then(|id| self.get(id))
            .or_else(|| self.get(&self.default_id))
            .expect("default profile must exist (validated at load)")
    }

    pub fn ids(&self) -> Vec<String> {
        self.list.iter().map(|p| p.id.clone()).collect()
    }
}

pub fn load_profiles(media: &MediaArgs) -> Result<Profiles> {
    let mut list = presets();
    if let Some(path) = &media.media_profile_file {
        let contents = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read media profile file {}", path.display()))?;
        let raw: ProfileFile = serde_saphyr::from_str(&contents)
            .with_context(|| format!("invalid media profile file {}", path.display()))?;
        let id = raw.id.clone().unwrap_or_else(|| "custom".to_string());
        if raw.containers.is_empty() || raw.video_codecs.is_empty() {
            bail!(
                "media profile file {} must set containers and video-codecs",
                path.display()
            );
        }
        list.retain(|p| p.id != id);
        list.push(Profile {
            id,
            containers: raw.containers,
            video_codecs: raw.video_codecs,
            max_width: raw.max_width,
            max_height: raw.max_height,
            audio_codecs: raw.audio_codecs,
            max_audio_channels: if raw.max_audio_channels == 0 {
                6
            } else {
                raw.max_audio_channels
            },
            allow_embedded_subtitles: raw.allow_embedded_subtitles,
        });
    }
    let profiles = Profiles {
        default_id: media.media_profile.clone(),
        list,
    };
    if profiles.get(&profiles.default_id).is_none() {
        bail!(
            "unknown media profile '{}' (valid: {})",
            profiles.default_id,
            profiles.ids().join(", ")
        );
    }
    Ok(profiles)
}

#[derive(Debug, Clone)]
pub struct CompatReport {
    pub compatible: bool,
    pub reasons: Vec<Reason>,
}

const BITMAP_SUBTITLE_CODECS: &[&str] = &[
    "pgssub",
    "hdmv_pgs_subtitle",
    "dvd_subtitle",
    "dvb_subtitle",
    "xsub",
    "vobsub",
];

pub fn evaluate(info: &MediaInfo, profile: &Profile) -> CompatReport {
    let mut reasons = Vec::new();

    let containers: Vec<&str> = info.container.split(',').map(str::trim).collect();
    if !containers
        .iter()
        .any(|c| profile.containers.contains(&c.to_string()))
    {
        reasons.push(Reason::new(
            "container_unsupported",
            format!(
                "Container '{}' is not allowed by profile '{}' (allowed: {})",
                containers.first().copied().unwrap_or("unknown"),
                profile.id,
                profile.containers.join(", ")
            ),
        ));
    }

    if info.video.is_empty() {
        reasons.push(Reason::new(
            "no_video_stream",
            "No video stream found".to_string(),
        ));
    }
    for video in &info.video {
        if !profile.video_codecs.contains(&video.codec) {
            reasons.push(Reason::new(
                "video_codec_unsupported",
                format!(
                    "Video codec '{}' is not supported by profile '{}'",
                    video.codec, profile.id
                ),
            ));
        }
        if let Some(max_h) = profile.max_height {
            if video.height > max_h {
                reasons.push(Reason::new(
                    "resolution_too_high",
                    format!(
                        "Video height {} exceeds profile maximum {}",
                        video.height, max_h
                    ),
                ));
            }
        }
        if let Some(max_w) = profile.max_width {
            if video.width > max_w {
                reasons.push(Reason::new(
                    "resolution_too_high",
                    format!(
                        "Video width {} exceeds profile maximum {}",
                        video.width, max_w
                    ),
                ));
            }
        }
    }

    for audio in &info.audio {
        if !profile.audio_codecs.contains(&audio.codec) {
            reasons.push(Reason::new(
                "audio_codec_unsupported",
                format!(
                    "Audio codec '{}' is not decoded by profile '{}' TVs",
                    audio.codec, profile.id
                ),
            ));
        }
        if audio.channels > profile.max_audio_channels {
            reasons.push(Reason::new(
                "audio_channels_too_many",
                format!(
                    "Audio has {} channels, profile '{}' allows at most {}",
                    audio.channels, profile.id, profile.max_audio_channels
                ),
            ));
        }
    }

    for sub in &info.subtitles {
        if BITMAP_SUBTITLE_CODECS.contains(&sub.codec.as_str()) {
            reasons.push(Reason::new(
                "subtitle_bitmap",
                format!(
                    "Bitmap subtitle '{}' cannot be displayed; extract/convert to .srt",
                    sub.codec
                ),
            ));
        } else if matches!(sub.codec.as_str(), "ass" | "ssa") {
            if !profile.allow_embedded_subtitles {
                reasons.push(Reason::new(
                    "subtitle_styled",
                    format!(
                        "Styled subtitle '{}' should be an external .srt sidecar",
                        sub.codec
                    ),
                ));
            }
        } else if !profile.allow_embedded_subtitles {
            reasons.push(Reason::new(
                "subtitle_embedded",
                format!(
                    "Embedded subtitle '{}' should be an external .srt sidecar",
                    sub.codec
                ),
            ));
        }
    }

    CompatReport {
        compatible: reasons.is_empty(),
        reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::probe::{AudioStream, MediaInfo, SubtitleStream, VideoStream};

    fn info(container: &str, video: &str, audio: &[&str], subs: &[&str]) -> MediaInfo {
        MediaInfo {
            container: container.to_string(),
            duration_secs: Some(60.0),
            size_bytes: 1000,
            video: vec![VideoStream {
                index: 0,
                codec: video.to_string(),
                width: 1920,
                height: 1080,
                ..VideoStream::default()
            }],
            audio: audio
                .iter()
                .map(|c| AudioStream {
                    index: 1,
                    codec: c.to_string(),
                    channels: 6,
                    ..AudioStream::default()
                })
                .collect(),
            subtitles: subs
                .iter()
                .map(|c| SubtitleStream {
                    index: 2,
                    codec: c.to_string(),
                    ..SubtitleStream::default()
                })
                .collect(),
        }
    }

    fn codes(report: &CompatReport) -> Vec<&str> {
        report.reasons.iter().map(|r| r.code.as_str()).collect()
    }

    #[test]
    fn presets_cover_compatible_and_incompatible() {
        let all = presets();
        let get = |id: &str| all.iter().find(|p| p.id == id).unwrap();

        // MP4 H.264 + AAC, no subs: compatible with lg-safe + lg-1080p (stereo>2ch violates 1080p)
        let clean = info("mov,mp4", "h264", &["aac"], &[]);
        assert!(evaluate(&clean, get("lg-safe")).compatible);
        let p1080 = evaluate(&info("mov,mp4", "h264", &["aac"], &[]), get("lg-1080p"));
        // channels=6 > 2 in fixture helper
        assert!(codes(&p1080).contains(&"audio_channels_too_many"));

        // MKV + DTS + PGS: three reasons under lg-safe
        let bad = info("matroska,webm", "hevc", &["dts"], &["pgssub"]);
        let report = evaluate(&bad, get("lg-safe"));
        assert!(!report.compatible);
        assert!(codes(&report).contains(&"container_unsupported"));
        assert!(codes(&report).contains(&"audio_codec_unsupported"));
        assert!(codes(&report).contains(&"subtitle_bitmap"));

        // remux profile tolerates matroska container but not DTS audio
        let report = evaluate(&bad, get("lg-remux"));
        assert!(!codes(&report).contains(&"container_unsupported"));
        assert!(codes(&report).contains(&"audio_codec_unsupported"));

        // 4K under lg-1080p
        let mut uhd = info("mov,mp4", "h264", &["aac"], &[]);
        uhd.video[0].height = 2160;
        uhd.video[0].width = 3840;
        assert!(codes(&evaluate(&uhd, get("lg-1080p"))).contains(&"resolution_too_high"));
    }

    #[test]
    fn unknown_default_profile_is_rejected() {
        let media = MediaArgs {
            media_profile: "nope".to_string(),
            ..MediaArgs::default()
        };
        assert!(load_profiles(&media).is_err());
    }
}
