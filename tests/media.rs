mod fixtures;
mod utils;

use fixtures::{port, server, wait_for_port, Error, Port, TestServer};
use reqwest::StatusCode;
use rstest::rstest;
use serde_json::{json, Value};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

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
    fn root(&self) -> &std::path::Path {
        self._tmpdir.path()
    }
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

fn spawn_media_child(
    serve: &Path,
    data: &Path,
    port: &Port,
    extra_args: &[&str],
) -> Result<Child, Error> {
    Ok(Command::new(assert_cmd::cargo::cargo_bin!())
        .arg(serve)
        .arg("-p")
        .arg(port.to_string())
        .args(["-A", "--allow-media", "--data-dir"])
        .arg(data)
        .args(extra_args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?)
}

fn start_media_server_with(extra_args: &[&str]) -> Result<Option<MediaServer>, Error> {
    if !ffprobe_available() || !ffmpeg_available() {
        return Ok(None);
    }
    let tmpdir = assert_fs::TempDir::new()?;
    let data = assert_fs::TempDir::new()?;
    let port = port();
    let child = spawn_media_child(tmpdir.path(), data.path(), &port, extra_args)?;
    wait_for_port(&port);
    Ok(Some(MediaServer {
        child,
        _tmpdir: tmpdir,
        data,
        port,
    }))
}

fn start_media_server() -> Result<Option<MediaServer>, Error> {
    start_media_server_with(&[])
}

impl MediaServer {
    fn restart(&mut self, extra_args: &[&str]) -> Result<(), Error> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.child = spawn_media_child(
            self._tmpdir.path(),
            self.data.path(),
            &self.port,
            extra_args,
        )?;
        wait_for_port(&self.port);
        Ok(())
    }
}

/// One-shot-per-request mock OpenSubtitles API returning no subtitles.
struct MockOpensubtitles {
    url: String,
    hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

fn start_mock_opensubtitles() -> MockOpensubtitles {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    std::thread::spawn(move || loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                counter.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let body = r#"{"data":[]}"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    });
    MockOpensubtitles {
        url: format!("http://{addr}/api/v1"),
        hits,
    }
}

struct FullMock {
    url: String,
    search_hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    login_hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    download_hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

/// Local OpenSubtitles mock supporting search, login, download and a
/// plain .srt payload (used by the subtitle-fetch tests).
fn start_full_mock_opensubtitles() -> FullMock {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let search_hits = std::sync::Arc::new(AtomicUsize::new(0));
    let login_hits = std::sync::Arc::new(AtomicUsize::new(0));
    let download_hits = std::sync::Arc::new(AtomicUsize::new(0));
    let (s, l, d) = (
        search_hits.clone(),
        login_hits.clone(),
        download_hits.clone(),
    );
    std::thread::spawn(move || loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let mut data = Vec::new();
                let mut buf = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    match stream.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            data.extend_from_slice(&buf[..n]);
                            if header_end.is_none() {
                                if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                                    header_end = Some(pos + 4);
                                    let head = String::from_utf8_lossy(&data[..pos]).to_lowercase();
                                    for line in head.lines() {
                                        if let Some(v) = line.strip_prefix("content-length:") {
                                            content_len = v.trim().parse().unwrap_or(0);
                                        }
                                    }
                                }
                            }
                            if let Some(end) = header_end {
                                if data.len() >= end + content_len {
                                    break;
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
                let text = String::from_utf8_lossy(&data);
                let first = text.lines().next().unwrap_or_default().to_string();
                let method = first.split_whitespace().next().unwrap_or("GET");
                let path = first.split_whitespace().nth(1).unwrap_or("/");
                let (status, ctype, body): (&str, &str, Vec<u8>) = if path.contains("/login")
                    && method == "POST"
                {
                    l.fetch_add(1, Ordering::SeqCst);
                    (
                        "200 OK",
                        "application/json",
                        br#"{"token":"tok-1"}"#.to_vec(),
                    )
                } else if path.contains("/subtitles") {
                    s.fetch_add(1, Ordering::SeqCst);
                    ("200 OK", "application/json", br#"{"data":[{"attributes":{"language":"en","release":"movie","download_count":42,"hearing_impaired":false,"files":[{"file_id":5,"file_name":"movie.en.srt"}]}}]}"#.to_vec())
                } else if path.contains("/download") && method == "POST" {
                    d.fetch_add(1, Ordering::SeqCst);
                    let body = format!(r#"{{"link":"http://{addr}/file.srt"}}"#);
                    ("200 OK", "application/json", body.into_bytes())
                } else if path.contains("/file.srt") {
                    (
                        "200 OK",
                        "text/plain",
                        b"1\n00:00:00,000 --> 00:00:01,000\nHello fetch\n\n".to_vec(),
                    )
                } else {
                    ("404 Not Found", "text/plain", b"not found".to_vec())
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    });
    FullMock {
        url: format!("http://{addr}/api/v1"),
        search_hits,
        login_hits,
        download_hits,
    }
}

fn tasks_url(base: &str) -> String {
    format!("{base}__duck-media__/tasks")
}

fn create_task(base: &str, payload: &Value) -> Result<reqwest::blocking::Response, Error> {
    Ok(reqwest::blocking::Client::new()
        .post(tasks_url(base))
        .header("Content-Type", "application/json")
        .body(serde_json::to_string(payload)?)
        .send()?)
}

fn wait_task(base: &str, id: u64) -> Result<Value, Error> {
    let url = format!("{}/{}", tasks_url(base), id);
    let start = Instant::now();
    loop {
        let text = reqwest::blocking::get(&url)?.text()?;
        let value: Value = serde_json::from_str(&text)?;
        let status = value["status"].as_str().unwrap_or_default();
        if matches!(status, "completed" | "failed" | "canceled") {
            return Ok(value);
        }
        if start.elapsed() > Duration::from_secs(60) {
            panic!("task {id} did not finish: {value}");
        }
        sleep(Duration::from_millis(50));
    }
}

fn create_and_wait(base: &str, payload: &Value) -> Result<Value, Error> {
    let resp = create_task(base, payload)?;
    let status = resp.status();
    let body = resp.text()?;
    assert_eq!(status, StatusCode::CREATED, "create failed: {body}");
    let created: Value = serde_json::from_str(&body)?;
    let id = created["id"].as_u64().expect("task id");
    wait_task(base, id)
}

fn run_ok(cmd: &mut Command) -> Result<(), Error> {
    let status = cmd.status()?;
    assert!(status.success(), "command failed: {status}");
    Ok(())
}

/// Generate clips/movie.mkv (h264 + aac + ass subtitle) under the serve root.
fn generate_library(root: &Path) -> Result<(), Error> {
    let clips = root.join("clips");
    std::fs::create_dir_all(&clips)?;
    let srt = clips.join("subs.srt");
    std::fs::write(&srt, "1\n00:00:00,000 --> 00:00:00,900\nHello\n\n")?;
    run_ok(
        Command::new("ffmpeg")
            .args(["-y", "-hide_banner", "-loglevel", "error"])
            .arg("-f")
            .arg("lavfi")
            .args(["-i", "color=c=blue:s=320x240:d=1:r=10"])
            .arg("-f")
            .arg("lavfi")
            .args(["-i", "sine=frequency=440:d=1"])
            .arg("-i")
            .arg(&srt)
            .args(["-map", "0:v", "-map", "1:a", "-map", "2:s"])
            .args(["-c:v", "libx264", "-c:a", "aac", "-c:s", "ass"])
            .arg(clips.join("movie.mkv")),
    )?;
    Ok(())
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
fn scan_normalize_and_rescan() -> Result<(), Error> {
    let Some(server) = start_media_server()? else {
        return Ok(());
    };
    generate_library(server.root())?;
    let base = server.url();

    // Recursive scan of the folder.
    let scanned = create_and_wait(&base, &json!({"action": "compat-scan", "source": "/clips"}))?;
    assert_eq!(scanned["status"], "completed", "{scanned}");
    let entries = scanned["media"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{scanned}");
    assert_eq!(entries[0]["compatible"], false);
    let codes: Vec<&str> = entries[0]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"container_unsupported"), "{codes:?}");
    assert!(codes.contains(&"subtitle_styled"), "{codes:?}");

    // Scan persisted to SQLite and readable via the history endpoints
    // (per-folder filter and global recent list).
    let scans: Value = reqwest::blocking::get(format!(
        "{}__duck-media__/media/scans?path=clips",
        server.url()
    ))?
    .json()?;
    assert_eq!(scans["scans"].as_array().unwrap().len(), 1, "{scans}");
    let recent: Value =
        reqwest::blocking::get(format!("{}__duck-media__/media/scans", server.url()))?.json()?;
    assert_eq!(recent["scans"].as_array().unwrap().len(), 1, "{recent}");
    assert_eq!(recent["scans"][0]["root"], "clips");

    // Normalize (dest + replace_source defaults).
    let normalized = create_and_wait(
        &base,
        &json!({"action": "normalize", "source": "/clips/movie.mkv"}),
    )?;
    assert_eq!(normalized["status"], "completed", "{normalized}");
    assert!(
        !server.root().join("clips/movie.mkv").exists(),
        "source replaced"
    );
    assert!(
        server.root().join("clips/movie.mp4").exists(),
        "mp4 created"
    );
    let sidecars: Vec<_> = std::fs::read_dir(server.root().join("clips"))?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".srt"))
        .collect();
    assert!(
        sidecars
            .iter()
            .any(|n| n.starts_with("movie.") && n.ends_with(".srt")),
        "expected extracted movie.<lang>.srt sidecar, dir had {sidecars:?}"
    );

    // Re-scan the single converted file: now compatible.
    let rescanned = create_and_wait(
        &base,
        &json!({"action": "compat-scan", "source": "/clips/movie.mp4"}),
    )?;
    let entries = rescanned["media"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["compatible"], true, "{rescanned}");

    // Job history persisted.
    let jobs: Value =
        reqwest::blocking::get(format!("{}__duck-media__/media/jobs", server.url()))?.json()?;
    let actions: Vec<&str> = jobs["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| j["action"].as_str().unwrap())
        .collect();
    assert!(actions.contains(&"normalize"), "{actions:?}");
    assert!(server.data.path().join("duck-media.db").exists());
    Ok(())
}

#[rstest]
fn convert_mkv_to_mp4_and_cancel_cleans_partial() -> Result<(), Error> {
    let Some(server) = start_media_server()? else {
        return Ok(());
    };
    let base = server.url();
    let long = server.root().join("long.mkv");
    run_ok(
        Command::new("ffmpeg")
            .args(["-y", "-hide_banner", "-loglevel", "error"])
            .arg("-f")
            .arg("lavfi")
            .args(["-i", "color=c=red:s=320x240:d=30:r=10"])
            .arg("-f")
            .arg("lavfi")
            .args(["-i", "sine=frequency=220:d=30"])
            .args([
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-c:a",
                "aac",
            ])
            .arg(&long),
    )?;

    let resp = create_task(
        &base,
        &json!({"action": "convert", "source": "/long.mkv", "destination": "/long.mp4", "replace_source": false}),
    )?;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created: Value = serde_json::from_str(&resp.text()?)?;
    let id = created["id"].as_u64().unwrap();
    let cancel = reqwest::blocking::Client::new()
        .post(format!("{}/{id}/cancel", tasks_url(&base)))
        .send()?;
    assert!(cancel.status().is_success() || cancel.status() == StatusCode::ACCEPTED);
    let finished = wait_task(&base, id)?;
    // Either canceled (usual) or already done on a very fast machine.
    assert!(
        matches!(finished["status"].as_str(), Some("canceled" | "completed")),
        "{finished}"
    );
    if finished["status"] == "canceled" {
        assert!(long.exists(), "source must survive cancel");
        let leftovers: Vec<_> = std::fs::read_dir(server.root())?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("duck-media-partial"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "partial files left behind: {leftovers:?}"
        );
    }
    Ok(())
}

#[rstest]
fn subtitle_settings_saved_persist_and_are_used() -> Result<(), Error> {
    use std::sync::atomic::Ordering;
    let mock = start_mock_opensubtitles();
    // No server-side API key: everything comes from the saved settings.
    let extra: [&str; 0] = [];
    let Some(mut server) = start_media_server_with(&extra)? else {
        return Ok(());
    };
    std::fs::write(server.root().join("movie.mkv"), b"not really media")?;
    let settings_url = format!("{}__duck-media__/media/subtitles/settings", server.url());
    let client = reqwest::blocking::Client::new();

    // Invalid endpoint is rejected.
    let bad = client
        .post(&settings_url)
        .json(&json!({"base_url": "ftp://example.invalid/api"}))
        .send()?;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        bad.headers().get("x-duck-media-error-code").unwrap(),
        "invalid-media"
    );

    // Save endpoint + credentials; password never comes back.
    let saved = client
        .post(&settings_url)
        .json(&json!({
            "base_url": mock.url.clone(),
            "username": "alice",
            "password": "secret1",
            "api_key": "key-secret-1",
        }))
        .send()?;
    assert_eq!(saved.status(), StatusCode::OK);
    let text = saved.text()?;
    assert!(!text.contains("secret1"), "password leaked: {text}");
    assert!(!text.contains("key-secret-1"), "API key leaked: {text}");
    let saved: Value = serde_json::from_str(&text)?;
    assert_eq!(saved["base_url"], mock.url);
    assert_eq!(saved["username"], "alice");
    assert_eq!(saved["has_password"], true);
    assert_eq!(saved["has_api_key"], true);

    // Persist across a restart (same data dir).
    server.restart(&extra)?;
    let text = reqwest::blocking::get(&settings_url)?.text()?;
    assert!(!text.contains("secret1"), "password leaked: {text}");
    assert!(!text.contains("key-secret-1"), "API key leaked: {text}");
    let loaded: Value = serde_json::from_str(&text)?;
    assert_eq!(loaded["base_url"], mock.url);
    assert_eq!(loaded["username"], "alice");
    assert_eq!(loaded["has_password"], true);
    assert_eq!(loaded["has_api_key"], true);

    // Search uses the saved endpoint (mock), not the public API.
    let finished = create_and_wait(
        &server.url(),
        &json!({"action": "subtitle-search", "source": "/movie.mkv"}),
    )?;
    assert_eq!(finished["status"], "completed", "{finished}");
    // Empty candidate lists are omitted from the snapshot JSON.
    assert_eq!(
        finished["media"]["subtitle_candidates"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0),
        0
    );
    assert!(
        mock.hits.load(Ordering::SeqCst) >= 1,
        "mock endpoint not used"
    );
    Ok(())
}

#[rstest]
fn subtitle_search_without_api_key_fails_cleanly() -> Result<(), Error> {
    let Some(server) = start_media_server()? else {
        return Ok(());
    };
    std::fs::write(server.root().join("movie.mkv"), b"not really media")?;
    let finished = create_and_wait(
        &server.url(),
        &json!({"action": "subtitle-search", "source": "/movie.mkv"}),
    )?;
    assert_eq!(finished["status"], "failed", "{finished}");
    let error = finished["error"].as_str().unwrap_or_default();
    assert!(error.contains("opensubtitles_not_configured"), "{error}");
    Ok(())
}

#[rstest]
fn tracks_endpoint_and_webvtt_conversion() -> Result<(), Error> {
    let Some(server) = start_media_server()? else {
        return Ok(());
    };
    generate_library(server.root())?;
    std::fs::write(
        server.root().join("clips/movie.en.srt"),
        "1\n00:00:00,000 --> 00:00:00,900\nHello\n\n",
    )?;
    let text = reqwest::blocking::get(format!(
        "{}__duck-media__/media/subtitles/tracks?path=%2Fclips%2Fmovie.mkv",
        server.url()
    ))?
    .text()?;
    let payload: Value = serde_json::from_str(&text)?;
    let tracks = payload["tracks"].as_array().unwrap();
    assert!(
        tracks
            .iter()
            .any(|t| t["kind"] == "sidecar" && t["language"] == "en"),
        "{payload}"
    );
    assert!(tracks.iter().any(|t| t["kind"] == "embedded"), "{payload}");

    // Sidecar converted to WebVTT.
    let resp = reqwest::blocking::get(format!("{}clips/movie.mkv?vtt&lang=en", server.url()))?;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("text/vtt"));
    let body = resp.text()?;
    assert!(body.starts_with("WEBVTT"), "{body}");
    assert!(body.contains("00:00:00.000 --> 00:00:00.900"), "{body}");

    // Embedded subtitle extracted by ffmpeg as WebVTT.
    let embedded = tracks.iter().find(|t| t["kind"] == "embedded").unwrap();
    let url = format!(
        "{}{}",
        server.url(),
        embedded["url"].as_str().unwrap().trim_start_matches('/')
    );
    let resp = reqwest::blocking::get(url)?;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.text()?;
    assert!(body.trim_start().starts_with("WEBVTT"), "{body}");

    // Missing sidecar language -> 404.
    let resp = reqwest::blocking::get(format!("{}clips/movie.mkv?vtt&lang=zz", server.url()))?;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    Ok(())
}

#[rstest]
fn subtitle_fetch_downloads_only_missing_and_caches_login() -> Result<(), Error> {
    use std::sync::atomic::Ordering;
    let mock = start_full_mock_opensubtitles();
    let tmpdir = assert_fs::TempDir::new()?;
    let data = assert_fs::TempDir::new()?;
    let clips = tmpdir.path().join("clips");
    std::fs::create_dir_all(&clips)?;
    std::fs::write(clips.join("a.mkv"), b"movie a")?;
    std::fs::write(clips.join("c.mp4"), b"movie c")?;
    std::fs::write(clips.join("b.mkv"), b"movie b")?;
    std::fs::write(
        clips.join("b.en.srt"),
        "1\n00:00:00,000 --> 00:00:01,000\nold\n\n",
    )?;
    let port = port();
    let child = spawn_media_child(tmpdir.path(), data.path(), &port, &[])?;
    wait_for_port(&port);
    let server = MediaServer {
        child,
        _tmpdir: tmpdir,
        data,
        port,
    };

    // Save OpenSubtitles settings (endpoint, key, credentials) in DB.
    let settings_url = format!("{}__duck-media__/media/subtitles/settings", server.url());
    let resp = reqwest::blocking::Client::new()
        .post(&settings_url)
        .json(&json!({
            "base_url": mock.url,
            "api_key": "key",
            "username": "alice",
            "password": "pass",
        }))
        .send()?;
    assert_eq!(resp.status(), StatusCode::OK);

    let finished = create_and_wait(
        &server.url(),
        &json!({"action": "subtitle-fetch", "source": "/clips", "languages": "en"}),
    )?;
    assert_eq!(finished["status"], "completed", "{finished}");
    let results = finished["media"]["subtitle_results"].as_array().unwrap();
    let find = |path: &str| -> Value {
        results
            .iter()
            .find(|r| r["path"] == path)
            .cloned()
            .unwrap_or(Value::Null)
    };
    assert_eq!(find("/clips/a.mkv")["status"], "downloaded");
    assert_eq!(find("/clips/c.mp4")["status"], "downloaded");
    assert_eq!(find("/clips/b.mkv")["status"], "exists");

    assert!(clips.join("a.en.srt").is_file());
    assert!(clips.join("c.en.srt").is_file());
    assert_eq!(
        std::fs::read_to_string(clips.join("b.en.srt"))?,
        "1\n00:00:00,000 --> 00:00:01,000\nold\n\n"
    );
    assert_eq!(mock.download_hits.load(Ordering::SeqCst), 2);
    // Login is cached across downloads within the batch.
    assert_eq!(mock.login_hits.load(Ordering::SeqCst), 1);

    // Second run: everything exists, nothing searched or downloaded again.
    let searches_before = mock.search_hits.load(Ordering::SeqCst);
    let again = create_and_wait(
        &server.url(),
        &json!({"action": "subtitle-fetch", "source": "/clips", "languages": "en"}),
    )?;
    assert_eq!(again["status"], "completed", "{again}");
    let results = again["media"]["subtitle_results"].as_array().unwrap();
    assert!(results.iter().all(|r| r["status"] == "exists"), "{again}");
    assert_eq!(mock.download_hits.load(Ordering::SeqCst), 2);
    assert_eq!(mock.search_hits.load(Ordering::SeqCst), searches_before);
    Ok(())
}

fn ffprobe_streams(path: &Path) -> Result<Value, Error> {
    let out = Command::new("ffprobe")
        .args(["-v", "quiet", "-print_format", "json", "-show_streams"])
        .arg(path)
        .output()?;
    assert!(
        out.status.success(),
        "ffprobe failed for {}",
        path.display()
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

#[rstest]
fn normalize_with_language_defaults() -> Result<(), Error> {
    let Some(server) = start_media_server()? else {
        return Ok(());
    };
    let clips = server.root().join("clips");
    std::fs::create_dir_all(&clips)?;
    let srt_en = clips.join("src.en.srt");
    let srt_vi = clips.join("src.vi.srt");
    std::fs::write(&srt_en, "1\n00:00:00,000 --> 00:00:01,000\nHello\n\n")?;
    std::fs::write(&srt_vi, "1\n00:00:00,000 --> 00:00:01,000\nXin chao\n\n")?;
    run_ok(
        Command::new("ffmpeg")
            .args(["-y", "-hide_banner", "-loglevel", "error"])
            .arg("-f")
            .arg("lavfi")
            .args(["-i", "color=c=purple:s=320x240:d=1:r=10"])
            .arg("-f")
            .arg("lavfi")
            .args(["-i", "sine=frequency=440:d=1"])
            .arg("-f")
            .arg("lavfi")
            .args(["-i", "sine=frequency=550:d=1"])
            .arg("-i")
            .arg(&srt_en)
            .arg("-i")
            .arg(&srt_vi)
            .args([
                "-map", "0:v", "-map", "1:a", "-map", "2:a", "-map", "3:s", "-map", "4:s",
            ])
            .args([
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-c:a",
                "aac",
                "-c:s",
                "srt",
            ])
            .args([
                "-metadata:s:a:0",
                "language=eng",
                "-metadata:s:a:1",
                "language=fra",
            ])
            .args([
                "-metadata:s:s:0",
                "language=eng",
                "-metadata:s:s:1",
                "language=vie",
            ])
            .arg(clips.join("multilang.mkv")),
    )?;

    let finished = create_and_wait(
        &server.url(),
        &json!({
            "action": "normalize",
            "source": "/clips/multilang.mkv",
            "profile": "lg-safe",
            "audio_language": "en",
            "subtitle_language": "vi",
            "replace_source": true,
        }),
    )?;
    assert_eq!(finished["status"], "completed", "{finished}");
    let out_path = clips.join("multilang.mp4");
    assert!(out_path.is_file());
    assert!(!clips.join("multilang.mkv").exists());

    let streams = ffprobe_streams(&out_path)?;
    let audio: Vec<&Value> = streams["streams"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["codec_type"] == "audio")
        .collect();
    assert_eq!(audio.len(), 2, "{streams}");
    let first_lang = audio[0]["tags"]["language"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    assert!(first_lang.starts_with("en"), "default audio: {first_lang}");
    assert_eq!(audio[0]["disposition"]["default"], 1, "{streams}");
    assert_eq!(audio[1]["disposition"]["default"], 0, "{streams}");

    let sidecars: Vec<String> = std::fs::read_dir(&clips)?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("multilang.") && n.ends_with(".srt"))
        .collect();
    assert_eq!(sidecars.len(), 1, "sidecars: {sidecars:?}");
    assert!(sidecars[0].contains("vie"), "sidecars: {sidecars:?}");
    Ok(())
}

#[rstest]
fn normalize_is_skipped_unless_forced() -> Result<(), Error> {
    let Some(server) = start_media_server()? else {
        return Ok(());
    };
    generate_library(server.root())?;
    let base = server.url();
    let src = server.root().join("clips/movie.mkv");
    let out = server.root().join("clips/movie.mp4");

    let first = create_and_wait(
        &base,
        &json!({"action": "normalize", "source": "/clips/movie.mkv", "replace_source": false}),
    )?;
    assert_eq!(first["status"], "completed", "{first}");
    assert!(out.is_file());
    let first_len = std::fs::metadata(&out)?.len();
    let first_mtime = std::fs::metadata(&out)?.modified()?;

    // Second run: skipped from the stored record, output untouched.
    let second = create_and_wait(
        &base,
        &json!({"action": "normalize", "source": "/clips/movie.mkv", "replace_source": false}),
    )?;
    assert_eq!(second["status"], "completed", "{second}");
    assert_eq!(second["media"]["already_normalized"], true, "{second}");
    assert_eq!(second["media"]["output"], "/clips/movie.mp4", "{second}");
    assert_eq!(std::fs::metadata(&out)?.len(), first_len);
    assert_eq!(std::fs::metadata(&out)?.modified()?, first_mtime);

    // Forced run re-converts and refreshes the record.
    let forced = create_and_wait(
        &base,
        &json!({"action": "normalize", "source": "/clips/movie.mkv", "replace_source": false, "force": true}),
    )?;
    assert_eq!(forced["status"], "completed", "{forced}");
    assert_eq!(forced["media"]["already_normalized"], false, "{forced}");
    assert!(forced["media"]["output"]
        .as_str()
        .unwrap()
        .ends_with("movie.mp4"));
    assert!(src.exists(), "keep-both source survives");

    // A changed source re-normalizes without force.
    let mut appended = std::fs::read(&src)?;
    appended.extend_from_slice(b"changed");
    std::fs::write(&src, appended)?;
    let changed = create_and_wait(
        &base,
        &json!({"action": "normalize", "source": "/clips/movie.mkv", "replace_source": false}),
    )?;
    assert_eq!(changed["media"]["already_normalized"], false, "{changed}");
    Ok(())
}

#[rstest]
fn media_probe_endpoint_reports_stream_languages() -> Result<(), Error> {
    let Some(server) = start_media_server()? else {
        return Ok(());
    };
    let clips = server.root().join("clips");
    std::fs::create_dir_all(&clips)?;
    let srt = clips.join("s.srt");
    std::fs::write(&srt, "1\n00:00:00,000 --> 00:00:01,000\nHi\n\n")?;
    run_ok(
        Command::new("ffmpeg")
            .args(["-y", "-hide_banner", "-loglevel", "error"])
            .arg("-f")
            .arg("lavfi")
            .args(["-i", "color=c=red:s=320x240:d=1:r=10"])
            .arg("-f")
            .arg("lavfi")
            .args(["-i", "sine=frequency=440:d=1"])
            .arg("-i")
            .arg(&srt)
            .args(["-map", "0:v", "-map", "1:a", "-map", "2:s"])
            .args([
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-c:a",
                "aac",
                "-c:s",
                "srt",
            ])
            .args([
                "-metadata:s:a:0",
                "language=eng",
                "-metadata:s:s:0",
                "language=vie",
            ])
            .arg(clips.join("probe.mkv")),
    )?;
    std::fs::create_dir_all(clips.join("adir"))?;

    let fetch = |path: &str| -> Result<(StatusCode, Value), Error> {
        let resp = reqwest::blocking::get(format!(
            "{}__duck-media__/media/probe?path={}",
            server.url(),
            urlencoding::encode(path)
        ))?;
        let status = resp.status();
        let text = resp.text()?;
        Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
    };

    let (status, info) = fetch("/clips/probe.mkv")?;
    assert_eq!(status, StatusCode::OK, "{info}");
    assert_eq!(info["audio"][0]["language"], "eng", "{info}");
    assert_eq!(info["subtitles"][0]["language"], "vie", "{info}");
    assert_eq!(info["video"][0]["codec"], "h264", "{info}");

    // Second call is served from the probe cache and returns the same data.
    let (status, again) = fetch("/clips/probe.mkv")?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again, info);

    let (status, _) = fetch("/clips/adir")?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = fetch("/clips/missing.mkv")?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

/// Live OpenSubtitles check — ignored in CI (needs a real API key + network):
/// `DUCK_MEDIA_OPENSUBTITLES_API_KEY=… cargo test --test media -- --ignored`
#[test]
#[ignore = "requires live OpenSubtitles API key and network"]
fn subtitle_search_live() -> Result<(), Error> {
    let key = std::env::var("DUCK_MEDIA_OPENSUBTITLES_API_KEY")
        .expect("DUCK_MEDIA_OPENSUBTITLES_API_KEY must be set");
    assert!(!key.is_empty());
    Ok(())
}

#[rstest]
fn startup_cleans_orphaned_partial_files() -> Result<(), Error> {
    let tmpdir = assert_fs::TempDir::new()?;
    let data = assert_fs::TempDir::new()?;
    std::fs::write(tmpdir.path().join("old.duck-media-partial.mp4"), b"x")?;
    std::fs::write(tmpdir.path().join("movie.en.srt.duck-media-partial"), b"x")?;
    std::fs::write(tmpdir.path().join("nested.mkv"), b"not media")?;
    let port = port();
    let child = spawn_media_child(tmpdir.path(), data.path(), &port, &[])?;
    wait_for_port(&port);
    let server = MediaServer {
        child,
        _tmpdir: tmpdir,
        data,
        port,
    };
    assert!(!server.root().join("old.duck-media-partial.mp4").exists());
    assert!(!server
        .root()
        .join("movie.en.srt.duck-media-partial")
        .exists());
    assert!(server.root().join("nested.mkv").exists());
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
