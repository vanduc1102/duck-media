//! OpenSubtitles.com API v1 client: hash/name search + download.

use anyhow::{anyhow, bail, Context, Result};
use std::io::Read;
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::Mutex;

use super::SubtitleCandidate;

pub const DEFAULT_BASE_URL: &str = "https://api.opensubtitles.com/api/v1";

pub struct OpenSubtitlesClient {
    pub base_url: String,
    api_key: String,
    username: Option<String>,
    password: Option<String>,
    http: reqwest::Client,
    token: Mutex<Option<String>>,
}

impl OpenSubtitlesClient {
    pub fn new(
        api_key: String,
        username: Option<String>,
        password: Option<String>,
    ) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("duck-media/", env!("CARGO_PKG_VERSION")))
            .build()
            .context("failed to create HTTP client")?;
        Ok(Self {
            base_url: DEFAULT_BASE_URL.to_string(),
            api_key,
            username,
            password,
            http,
            token: Mutex::new(None),
        })
    }

    /// Override endpoint/credentials from user-saved settings (#30).
    /// `None` components keep the constructor (config/env) values.
    pub fn apply_settings(
        &mut self,
        base_url: String,
        username: Option<String>,
        password: Option<String>,
    ) {
        self.base_url = base_url;
        if username.is_some() {
            self.username = username;
        }
        if password.is_some() {
            self.password = password;
        }
    }

    async fn login(&self) -> Result<Option<String>> {
        if let Some(token) = self.token.lock().await.clone() {
            return Ok(Some(token));
        }
        let (Some(user), Some(pass)) = (&self.username, &self.password) else {
            return Ok(None);
        };
        let resp = self
            .http
            .post(format!("{}/login", self.base_url))
            .header("Api-Key", &self.api_key)
            .json(&serde_json::json!({"username": user, "password": pass}))
            .send()
            .await
            .context("OpenSubtitles login request failed")?;
        let status = resp.status();
        let body: serde_json::Value = resp
            .json()
            .await
            .context("OpenSubtitles login returned invalid JSON")?;
        if !status.is_success() {
            bail!(
                "OpenSubtitles login failed ({status}): {}",
                api_message(&body)
            );
        }
        let token = body
            .get("token")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if let Some(token) = &token {
            *self.token.lock().await = Some(token.clone());
        }
        Ok(token)
    }

    pub async fn search(
        &self,
        moviehash: Option<&str>,
        moviebytesize: Option<u64>,
        languages: &[String],
        query: Option<&str>,
    ) -> Result<Vec<SubtitleCandidate>> {
        let mut params: Vec<(String, String)> = Vec::new();
        if let Some(hash) = moviehash {
            params.push(("moviehash".into(), hash.to_string()));
        }
        if let Some(size) = moviebytesize {
            params.push(("moviebytesize".into(), size.to_string()));
        }
        if let Some(q) = query {
            params.push(("query".into(), q.to_string()));
        }
        if !languages.is_empty() {
            params.push(("languages".into(), languages.join(",")));
        }
        let query_string = params
            .iter()
            .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let url = if query_string.is_empty() {
            format!("{}/subtitles", self.base_url)
        } else {
            format!("{}/subtitles?{query_string}", self.base_url)
        };
        let resp = self
            .http
            .get(&url)
            .header("Api-Key", &self.api_key)
            .send()
            .await
            .context("OpenSubtitles search request failed")?;
        let status = resp.status();
        let body: serde_json::Value = resp
            .json()
            .await
            .context("OpenSubtitles search returned invalid JSON")?;
        if !status.is_success() {
            bail!(
                "OpenSubtitles search failed ({status}): {}",
                api_message(&body)
            );
        }
        Ok(parse_candidates(&body))
    }

    /// Download a subtitle by file id; returns the extracted subtitle bytes.
    pub async fn download(&self, file_id: u64) -> Result<Vec<u8>> {
        let token = self.login().await?;
        let mut req = self
            .http
            .post(format!("{}/download", self.base_url))
            .header("Api-Key", &self.api_key)
            .json(&serde_json::json!({"file_id": file_id}));
        if let Some(token) = &token {
            req = req.header("Authorization", format!("Bearer {token}"));
        }
        let resp = req
            .send()
            .await
            .context("OpenSubtitles download request failed")?;
        let status = resp.status();
        let body: serde_json::Value = resp
            .json()
            .await
            .context("OpenSubtitles download returned invalid JSON")?;
        if !status.is_success() {
            bail!(
                "OpenSubtitles download failed ({status}): {}",
                api_message(&body)
            );
        }
        let link = body
            .get("link")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("OpenSubtitles download response has no link"))?
            .to_string();
        let bytes = self
            .http
            .get(&link)
            .send()
            .await
            .context("subtitle file download failed")?
            .error_for_status()
            .context("subtitle file download returned an error status")?
            .bytes()
            .await
            .context("failed to read subtitle file")?;
        extract_subtitle(&bytes)
            .with_context(|| "downloaded subtitle archive contained no subtitle file")
    }
}

fn api_message(body: &serde_json::Value) -> String {
    body.get("message")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown error")
        .to_string()
}

/// Pick the best candidate for a language: prefer non-hearing-impaired
/// results, then the highest download count (ties broken by id).
pub fn pick_best_candidate<'a>(
    candidates: &'a [SubtitleCandidate],
    language: &str,
) -> Option<&'a SubtitleCandidate> {
    let mut matching: Vec<&SubtitleCandidate> = candidates
        .iter()
        .filter(|c| c.language.eq_ignore_ascii_case(language))
        .collect();
    if matching.is_empty() {
        return None;
    }
    matching.sort_by(|a, b| {
        (a.hearing_impaired, std::cmp::Reverse(a.downloads), a.id).cmp(&(
            b.hearing_impaired,
            std::cmp::Reverse(b.downloads),
            b.id,
        ))
    });
    matching.first().copied()
}

pub fn parse_candidates(body: &serde_json::Value) -> Vec<SubtitleCandidate> {
    let mut out = Vec::new();
    let Some(data) = body.get("data").and_then(|d| d.as_array()) else {
        return out;
    };
    for item in data {
        let attrs = item.get("attributes").unwrap_or(item);
        let file = attrs
            .get("files")
            .and_then(|f| f.as_array())
            .and_then(|files| files.first());
        let Some(file_id) = file.and_then(|f| f.get("file_id")).and_then(|v| v.as_u64()) else {
            continue;
        };
        let file_name = file
            .and_then(|f| f.get("file_name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let format = file_name.rsplit('.').next().unwrap_or("srt").to_string();
        out.push(SubtitleCandidate {
            id: file_id,
            language: attrs
                .get("language")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            release: attrs
                .get("release")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            downloads: attrs
                .get("download_count")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            hearing_impaired: attrs
                .get("hearing_impaired")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            format,
        });
    }
    out
}

fn extract_subtitle(bytes: &[u8]) -> Result<Vec<u8>> {
    if bytes.len() >= 2 && &bytes[..2] == b"PK" {
        let mut archive =
            zip::ZipArchive::new(std::io::Cursor::new(bytes)).context("invalid subtitle zip")?;
        let mut fallback: Option<Vec<u8>> = None;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).context("invalid zip entry")?;
            let name = entry.name().unwrap_or_default().to_lowercase();
            if !entry.is_file() {
                continue;
            }
            let mut buf = Vec::new();
            entry
                .read_to_end(&mut buf)
                .context("failed to read zip entry")?;
            if name.ends_with(".srt") {
                return Ok(buf);
            }
            if fallback.is_none()
                && (name.ends_with(".ass")
                    || name.ends_with(".ssa")
                    || name.ends_with(".sub")
                    || name.ends_with(".vtt"))
            {
                fallback = Some(buf);
            }
        }
        return fallback.ok_or_else(|| anyhow!("no subtitle entry in zip"));
    }
    Ok(bytes.to_vec())
}

/// OpenSubtitles file hash: file size plus the little-endian u64 word sums
/// of the first and last 64 KiB blocks (wrapping arithmetic), hex-encoded.
pub async fn opensubtitles_hash(path: &Path) -> Result<String> {
    let size = tokio::fs::metadata(path)
        .await
        .with_context(|| format!("failed to stat {}", path.display()))?
        .len();
    let mut file = tokio::fs::File::open(path).await?;
    let block = 65536u64;
    async fn read_block(
        file: &mut tokio::fs::File,
        offset: u64,
        block: usize,
    ) -> std::io::Result<Vec<u8>> {
        let mut buf = vec![0u8; block];
        file.seek(std::io::SeekFrom::Start(offset)).await?;
        let mut filled = 0usize;
        while filled < buf.len() {
            let n = file.read(&mut buf[filled..]).await?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        buf.truncate(filled);
        Ok(buf)
    }
    let first = read_block(&mut file, 0, block as usize).await?;
    let last_offset = size.saturating_sub(block);
    let last = read_block(&mut file, last_offset, block as usize).await?;
    let mut hash = size;
    for chunk in first.chunks(8).chain(last.chunks(8)) {
        let mut word = [0u8; 8];
        word[..chunk.len()].copy_from_slice(chunk);
        hash = hash.wrapping_add(u64::from_le_bytes(word));
    }
    Ok(format!("{hash:016x}"))
}

/// Convert SubRip (.srt) text to WebVTT for browser `<track>` playback.
pub fn srt_to_vtt(input: &str) -> String {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let mut cues: Vec<String> = Vec::new();
    for block in normalized.split("\n\n") {
        let lines: Vec<&str> = block
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        let Some(ts_index) = lines.iter().position(|line| line.contains("-->")) else {
            continue;
        };
        let mut cue = lines[ts_index].replace(',', ".");
        for line in &lines[ts_index + 1..] {
            cue.push('\n');
            cue.push_str(line);
        }
        cues.push(cue);
    }
    let mut out = String::from("WEBVTT\n");
    for cue in cues {
        out.push('\n');
        out.push_str(&cue);
        out.push('\n');
    }
    if out.len() == "WEBVTT\n".len() {
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_candidates_fixture() {
        let body: serde_json::Value = serde_json::json!({
            "data": [{
                "id": "123",
                "attributes": {
                    "language": "vi",
                    "release": "Movie.2024.1080p",
                    "download_count": 42,
                    "hearing_impaired": true,
                    "files": [{"file_id": 777, "file_name": "movie.vi.srt"}]
                }
            }, {
                "attributes": {"language": "en", "files": []}
            }]
        });
        let got = parse_candidates(&body);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, 777);
        assert_eq!(got[0].language, "vi");
        assert_eq!(got[0].downloads, 42);
        assert!(got[0].hearing_impaired);
        assert_eq!(got[0].format, "srt");
    }

    #[test]
    fn pick_best_candidate_prefers_clean_then_downloads() {
        let cands = vec![
            SubtitleCandidate {
                id: 1,
                language: "en".into(),
                release: "a".into(),
                downloads: 500,
                hearing_impaired: true,
                format: "srt".into(),
            },
            SubtitleCandidate {
                id: 2,
                language: "en".into(),
                release: "b".into(),
                downloads: 100,
                hearing_impaired: false,
                format: "srt".into(),
            },
            SubtitleCandidate {
                id: 3,
                language: "en".into(),
                release: "c".into(),
                downloads: 300,
                hearing_impaired: false,
                format: "srt".into(),
            },
            SubtitleCandidate {
                id: 4,
                language: "vi".into(),
                release: "d".into(),
                downloads: 999,
                hearing_impaired: false,
                format: "srt".into(),
            },
        ];
        assert_eq!(pick_best_candidate(&cands, "en").unwrap().id, 3);
        assert_eq!(pick_best_candidate(&cands, "vi").unwrap().id, 4);
        assert!(pick_best_candidate(&cands, "fr").is_none());
        // Only hearing-impaired candidates still return one.
        let hi = vec![SubtitleCandidate {
            id: 9,
            language: "en".into(),
            release: "x".into(),
            downloads: 1,
            hearing_impaired: true,
            format: "srt".into(),
        }];
        assert_eq!(pick_best_candidate(&hi, "en").unwrap().id, 9);
    }

    #[test]
    fn srt_to_vtt_converts_bom_crlf_timestamps_and_html() {
        let srt = "\u{feff}1\r\n00:00:01,000 --> 00:00:02,500\r\n<i>Hello</i>\r\n\r\n2\r\n00:00:03,000 --> 00:00:04,000\r\nWorld\r\n";
        let vtt = srt_to_vtt(srt);
        assert!(vtt.starts_with("WEBVTT\n\n"), "{vtt}");
        assert!(vtt.contains("00:00:01.000 --> 00:00:02.500"), "{vtt}");
        assert!(vtt.contains("<i>Hello</i>"), "{vtt}");
        assert!(vtt.contains("00:00:03.000 --> 00:00:04.000"), "{vtt}");
        assert!(!vtt.contains('\u{feff}'));
        assert!(!vtt.contains("\n1\n"), "cue indices dropped: {vtt}");
        assert!(!vtt.contains("\n2\n"), "cue indices dropped: {vtt}");
        assert!(!vtt.contains(','));
    }

    #[test]
    fn srt_to_vtt_skips_malformed_blocks_and_empty_input() {
        let vtt = srt_to_vtt("garbage\n\n1\nno timestamp\n");
        assert_eq!(vtt, "WEBVTT\n\n");
        assert_eq!(srt_to_vtt(""), "WEBVTT\n\n");
    }

    #[tokio::test]
    async fn hash_of_zero_padded_block() {
        // 128 KiB of zeroes except first byte = 1: hash = size + 1.
        let dir = assert_fs::TempDir::new().unwrap();
        let path = dir.path().join("m.mkv");
        let mut data = vec![0u8; 131072];
        data[0] = 1;
        std::fs::write(&path, &data).unwrap();
        let hash = opensubtitles_hash(&path).await.unwrap();
        assert_eq!(hash, format!("{:016x}", 131072u64 + 1));
    }
}
