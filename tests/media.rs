mod fixtures;
mod utils;

use fixtures::{port, server, wait_for_port, Error, Port, TestServer};
use reqwest::StatusCode;
use rstest::rstest;
use serde_json::Value;
use std::process::{Child, Command, Stdio};

fn ffprobe_available() -> bool {
    Command::new("ffprobe")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

struct MediaServer {
    child: Child,
    _tmpdir: assert_fs::TempDir,
    data: assert_fs::TempDir,
    port: Port,
}

impl MediaServer {
    fn url(&self) -> String {
        format!("http://localhost:{}/", self.port)
    }
}

impl Drop for MediaServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_media_server() -> Result<Option<MediaServer>, Error> {
    if !ffprobe_available() || !ffmpeg_available() {
        return Ok(None);
    }
    let tmpdir = assert_fs::TempDir::new()?;
    let data = assert_fs::TempDir::new()?;
    let port = port();
    let child = Command::new(assert_cmd::cargo::cargo_bin!())
        .arg(tmpdir.path())
        .arg("-p")
        .arg(port.to_string())
        .args(["-A", "--allow-media", "--data-dir"])
        .arg(data.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    wait_for_port(&port);
    Ok(Some(MediaServer {
        child,
        _tmpdir: tmpdir,
        data,
        port,
    }))
}

#[rstest]
fn media_disabled_without_allow_flag(server: TestServer) -> Result<(), Error> {
    let resp = reqwest::blocking::get(format!("{}__duck-media__/media/tools", server.url()))?;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        resp.headers().get("x-duck-media-error-code").unwrap(),
        "media-disabled"
    );
    Ok(())
}

#[rstest]
fn media_history_endpoints_empty_initially() -> Result<(), Error> {
    let Some(server) = start_media_server()? else {
        return Ok(());
    };
    assert!(server.data.path().join("duck-media.db").exists());
    let text = reqwest::blocking::get(format!(
        "{}__duck-media__/media/scans?path=clips",
        server.url()
    ))?
    .text()?;
    let scans: Value = serde_json::from_str(&text)?;
    assert_eq!(scans["scans"].as_array().unwrap().len(), 0);
    let text =
        reqwest::blocking::get(format!("{}__duck-media__/media/jobs", server.url()))?.text()?;
    let jobs: Value = serde_json::from_str(&text)?;
    assert_eq!(jobs["jobs"].as_array().unwrap().len(), 0);
    Ok(())
}

#[rstest]
fn media_profiles_endpoint_lists_presets() -> Result<(), Error> {
    let Some(server) = start_media_server()? else {
        return Ok(());
    };
    let text =
        reqwest::blocking::get(format!("{}__duck-media__/media/profiles", server.url()))?.text()?;
    let profiles: Value = serde_json::from_str(&text)?;
    assert_eq!(profiles["default"], "lg-safe");
    let ids: Vec<&str> = profiles["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert!(
        ids.contains(&"lg-safe") && ids.contains(&"lg-remux"),
        "{ids:?}"
    );
    Ok(())
}

#[rstest]
fn media_tools_endpoint_reports_system_tools() -> Result<(), Error> {
    let Some(server) = start_media_server()? else {
        return Ok(());
    };
    let text =
        reqwest::blocking::get(format!("{}__duck-media__/media/tools", server.url()))?.text()?;
    let tools: Value = serde_json::from_str(&text)?;
    assert_eq!(tools["ffmpeg"]["found"], true, "tools: {tools}");
    assert_eq!(tools["ffprobe"]["found"], true);
    let version = tools["ffmpeg"]["version"].as_str().unwrap_or_default();
    assert!(version.contains("ffmpeg version"), "{version}");
    Ok(())
}
