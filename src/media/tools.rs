//! Locating ffmpeg/ffprobe/mkvmerge and downloading pinned static builds.

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use uuid::Uuid;

use super::MediaConfig;

/// Pinned static ffmpeg builds (johnvansickle.com), SHA-256 of the tarball.
/// The "release" URLs float upstream; the checksum fails closed on drift.
const STATIC_X86_64: (&str, &str) = (
    "https://johnvansickle.com/ffmpeg/releases/ffmpeg-release-amd64-static.tar.xz",
    "abda8d77ce8309141f83ab8edf0596834087c52467f6badf376a6a2a4c87cf67",
);
const STATIC_AARCH64: (&str, &str) = (
    "https://johnvansickle.com/ffmpeg/releases/ffmpeg-release-arm64-static.tar.xz",
    "f4149bb2b0784e30e99bdda85471c9b5930d3402014e934a5098b41d0f7201b1",
);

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

    pub fn status_json(&self, tools_dir: &Path, install_enabled: bool) -> serde_json::Value {
        serde_json::json!({
            "ffmpeg": info(&self.ffmpeg),
            "ffprobe": info(&self.ffprobe),
            "mkvmerge": info(&self.mkvmerge),
            "tools_dir": tools_dir.display().to_string(),
            "install_enabled": install_enabled,
            "hint": if self.has_ffmpeg() { "" } else {
                "Install ffmpeg/ffprobe (e.g. apt install ffmpeg) or POST to /media/tools/install to download static builds"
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

/// Ensure ffmpeg+ffprobe are available, downloading static builds when
/// allowed. mkvmerge is detection-only (no official static Linux build).
pub async fn ensure_tools(config: &MediaConfig) -> Result<Toolchain> {
    let toolchain = config.detect();
    if toolchain.has_ffmpeg() {
        return Ok(toolchain);
    }
    anyhow::ensure!(
        config.install_missing_tools,
        "ffmpeg/ffprobe not found; install them (e.g. apt install ffmpeg) or start without --no-install-tools to download static builds"
    );
    let _guard = config.install_lock.lock().await;
    let toolchain = config.detect();
    if toolchain.has_ffmpeg() {
        return Ok(toolchain);
    }
    install_static_ffmpeg(&config.tools_dir, static_for_arch(std::env::consts::ARCH)?).await?;
    let toolchain = config.detect();
    anyhow::ensure!(
        toolchain.has_ffmpeg(),
        "static ffmpeg install did not produce working ffmpeg/ffprobe in {}",
        config.tools_dir.display()
    );
    Ok(toolchain)
}

pub fn static_for_arch(arch: &str) -> Result<(&'static str, &'static str)> {
    match arch {
        "x86_64" => Ok(STATIC_X86_64),
        "aarch64" => Ok(STATIC_AARCH64),
        other => bail!("no pinned static ffmpeg build for architecture '{other}'"),
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

async fn install_static_ffmpeg(
    tools_dir: &Path,
    (url, expected_sha256): (&str, &str),
) -> Result<()> {
    tokio::fs::create_dir_all(tools_dir)
        .await
        .with_context(|| format!("failed to create tools dir {}", tools_dir.display()))?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(600))
        .user_agent(concat!("duck-media/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("failed to create HTTP client")?;
    let bytes = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("failed to download {url}"))?
        .error_for_status()
        .with_context(|| format!("download failed for {url}"))?
        .bytes()
        .await
        .context("failed to read ffmpeg download")?;
    let actual = sha256_hex(&bytes);
    anyhow::ensure!(
        actual == expected_sha256,
        "ffmpeg download checksum mismatch (got {actual}, expected {expected_sha256}); refusing to install"
    );

    let stamp = Uuid::new_v4();
    let tmp_dir = tools_dir.join(format!(".install-{stamp}"));
    let archive = tools_dir.join(format!(".ffmpeg-{stamp}.tar.xz"));
    let result = async {
        tokio::fs::create_dir_all(&tmp_dir).await?;
        tokio::fs::write(&archive, &bytes).await?;
        let status = tokio::process::Command::new("tar")
            .arg("-xJf")
            .arg(&archive)
            .arg("-C")
            .arg(&tmp_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .context("failed to run tar; make sure tar is installed")?;
        anyhow::ensure!(status.success(), "tar exited with {status}");
        let ffmpeg = find_named(&tmp_dir, "ffmpeg")
            .ok_or_else(|| anyhow!("static archive did not contain ffmpeg"))?;
        let ffprobe = find_named(&tmp_dir, "ffprobe")
            .ok_or_else(|| anyhow!("static archive did not contain ffprobe"))?;
        let bin = tools_dir.join("bin");
        tokio::fs::create_dir_all(&bin).await?;
        for src in [ffmpeg, ffprobe] {
            let name = src.file_name().unwrap().to_owned();
            let dest = bin.join(name);
            tokio::fs::copy(&src, &dest).await?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                tokio::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755)).await?;
            }
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;
    let _ = tokio::fs::remove_file(&archive).await;
    let _ = tokio::fs::remove_dir_all(&tmp_dir).await;
    result
}

fn find_named(root: &Path, name: &str) -> Option<PathBuf> {
    for entry in walkdir::WalkDir::new(root)
        .max_depth(2)
        .into_iter()
        .flatten()
    {
        if entry.file_type().is_file() && entry.file_name() == name {
            return Some(entry.into_path());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn static_arch_mapping() {
        assert!(static_for_arch("x86_64").unwrap().0.contains("amd64"));
        assert!(static_for_arch("aarch64").unwrap().0.contains("arm64"));
        assert!(static_for_arch("riscv64").is_err());
    }

    #[test]
    fn detect_prefers_bundled_over_path() {
        let dir = assert_fs::TempDir::new().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("ffmpeg"), b"x").unwrap();
        let tc = detect(None, None, None, dir.path());
        assert_eq!(tc.ffmpeg, Some(bin.join("ffmpeg")));
    }

    /// Serve `bytes` once over a one-shot localhost HTTP server.
    fn serve_once(bytes: Vec<u8>) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/x-xz\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&bytes);
            }
        });
        format!("http://{addr}/ffmpeg.tar.xz")
    }

    fn fixture_archive() -> Option<Vec<u8>> {
        let dir = assert_fs::TempDir::new().ok()?;
        let src = dir.path().join("pkg");
        std::fs::create_dir_all(&src).ok()?;
        for name in ["ffmpeg", "ffprobe"] {
            let file = src.join(name);
            std::fs::write(&file, "#!/bin/sh\necho fake\n").ok()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).ok()?;
            }
        }
        let archive = dir.path().join("fixture.tar.xz");
        let status = std::process::Command::new("tar")
            .arg("-cJf")
            .arg(&archive)
            .arg("-C")
            .arg(&src)
            .arg("ffmpeg")
            .arg("ffprobe")
            .status()
            .ok()?;
        if !status.success() {
            return None;
        }
        std::fs::read(&archive).ok()
    }

    #[tokio::test]
    async fn install_verifies_checksum_and_extracts() {
        let Some(bytes) = fixture_archive() else {
            return;
        };
        let sha = sha256_hex(&bytes);
        let tools = assert_fs::TempDir::new().unwrap();

        // Wrong checksum: refused, nothing installed.
        let bad_url = serve_once(bytes.clone());
        let bad_sha = "0".repeat(64);
        assert!(install_static_ffmpeg(tools.path(), (&bad_url, &bad_sha))
            .await
            .is_err());
        assert!(!tools.path().join("bin/ffmpeg").exists());

        // Correct checksum: installed under bin/.
        let url = serve_once(bytes);
        install_static_ffmpeg(tools.path(), (&url, &sha))
            .await
            .unwrap();
        assert!(tools.path().join("bin/ffmpeg").is_file());
        assert!(tools.path().join("bin/ffprobe").is_file());
    }
}
