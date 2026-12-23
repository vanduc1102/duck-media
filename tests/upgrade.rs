mod fixtures;

use fixtures::Error;

use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;

/// Marker content of the "new release" binary in the mock archive.
const MARKER: &str = "#!/bin/sh\necho duck-media-upgraded-marker\n";

/// Serve one HTTP request per connection from a tiny scripted mock server:
/// requests for `release_path` return the release JSON, `archive_path`
/// returns the tarball, anything else 404s.
fn start_mock_release(archive: Vec<u8>) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]);
            let path = request
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            let (status, body): (&str, Vec<u8>) = if path.starts_with("/releases/latest") {
                let target = match (std::env::consts::OS, std::env::consts::ARCH) {
                    ("macos", "aarch64") => "aarch64-apple-darwin",
                    ("linux", "aarch64") => "aarch64-unknown-linux-musl",
                    ("linux", "arm") => "armv7-unknown-linux-musleabihf",
                    _ => "x86_64-unknown-linux-musl",
                };
                let json = format!(
                    r#"{{"tag_name":"v9.9.9","html_url":"http://{addr}/releases/v9.9.9","assets":[{{"name":"duck-media-v9.9.9-{target}.tar.gz","browser_download_url":"http://{addr}/archive.tar.gz"}}]}}"#
                );
                ("200 OK", json.into_bytes())
            } else if path == "/archive.tar.gz" {
                ("200 OK", archive.clone())
            } else if path.starts_with("/releases/tag/v0.0.1") {
                ("200 OK", br#"{"tag_name":"v0.0.1","assets":[]}"#.to_vec())
            } else {
                ("404 Not Found", b"".to_vec())
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(&body);
        }
    });
    format!("http://{addr}")
}

fn make_archive(dir: &Path) -> Result<Vec<u8>, Error> {
    let pkg = dir.join("pkg");
    std::fs::create_dir_all(&pkg)?;
    let binary = pkg.join("duck-media");
    std::fs::write(&binary, MARKER)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))?;
    }
    let archive = dir.join("release.tar.gz");
    let status = Command::new("tar")
        .arg("-czf")
        .arg(&archive)
        .arg("-C")
        .arg(&pkg)
        .arg("duck-media")
        .status()?;
    assert!(status.success());
    Ok(std::fs::read(&archive)?)
}

fn copy_binary(dir: &Path) -> Result<std::path::PathBuf, Error> {
    let dest = dir.join("duck-media");
    std::fs::copy(assert_cmd::cargo::cargo_bin!(), &dest)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(dest)
}

#[test]
fn upgrade_cli_replaces_binary_from_mock_release() -> Result<(), Error> {
    let work = assert_fs::TempDir::new()?;
    let archive = make_archive(work.path())?;
    let base = start_mock_release(archive);
    let binary = copy_binary(work.path())?;

    let output = Command::new(&binary)
        .arg("--upgrade")
        .env(
            "DUCK_MEDIA_RELEASE_API_URL",
            format!("{base}/releases/latest"),
        )
        .output()?;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Upgraded"), "{stdout}");
    assert!(stdout.contains("9.9.9"), "{stdout}");
    assert!(stdout.contains("Restart"), "{stdout}");
    // The on-disk binary was replaced by the mock release binary.
    let replaced = std::fs::read_to_string(&binary)?;
    assert!(
        replaced.contains("duck-media-upgraded-marker"),
        "{replaced}"
    );
    Ok(())
}

#[test]
fn upgrade_cli_reports_up_to_date() -> Result<(), Error> {
    let work = assert_fs::TempDir::new()?;
    let archive = make_archive(work.path())?;
    let base = start_mock_release(archive);
    let binary = copy_binary(work.path())?;

    let output = Command::new(&binary)
        .arg("--upgrade")
        .env(
            "DUCK_MEDIA_RELEASE_API_URL",
            format!("{base}/releases/tag/v0.0.1"),
        )
        .output()?;
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Already up to date"), "{stdout}");
    // Binary untouched.
    let content = std::fs::read(&binary)?;
    assert!(!String::from_utf8_lossy(&content).contains("upgraded-marker"));
    Ok(())
}
