mod fixtures;
mod utils;

use fixtures::{server, Error, TestServer};
use reqwest::StatusCode;
use rstest::rstest;
use serde_json::Value;
use std::fs;

fn write_file(path: &std::path::Path) -> Result<(), Error> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, b"temp")?;
    Ok(())
}

fn cleanup(server: &TestServer, kinds: &str) -> Result<reqwest::blocking::Response, Error> {
    Ok(reqwest::blocking::Client::new()
        .post(format!("{}?cleanup={kinds}", server.url()))
        .send()?)
}

#[rstest]
fn cleanup_selected_temp_kinds(#[with(&["-A"])] server: TestServer) -> Result<(), Error> {
    let root = server.path();
    write_file(&root.join(".DS_Store"))?;
    write_file(&root.join("nested/._resource"))?;
    write_file(&root.join("archive/__MACOSX/sub/junk"))?;
    write_file(&root.join("nested/Thumbs.db"))?;
    write_file(&root.join("nested/file.tmp"))?;
    write_file(&root.join("nested/swap.swp"))?;
    write_file(&root.join("notes~"))?;
    write_file(&root.join("nested/.Trash-1000/item"))?;
    write_file(&root.join("nested/keep.txt"))?;
    write_file(&root.join("nested/important.tmp.txt"))?;
    write_file(&root.join("backup~file"))?;

    let resp = cleanup(&server, "macos")?;
    assert_eq!(resp.status(), StatusCode::OK);
    let result: Value = serde_json::from_str(&resp.text()?)?;
    assert_eq!(result["deleted"], 3);
    assert_eq!(result["skipped"], 0);
    assert_eq!(result["failed"], 0);
    assert!(!root.join(".DS_Store").exists());
    assert!(!root.join("nested/._resource").exists());
    assert!(!root.join("archive/__MACOSX").exists());
    assert!(root.join("nested/Thumbs.db").exists());
    assert!(root.join("notes~").exists());

    let resp = cleanup(&server, "windows,linux")?;
    assert_eq!(resp.status(), StatusCode::OK);
    let result: Value = serde_json::from_str(&resp.text()?)?;
    assert_eq!(result["deleted"], 5);
    assert_eq!(result["skipped"], 0);
    assert_eq!(result["failed"], 0);
    assert!(!root.join("nested/Thumbs.db").exists());
    assert!(!root.join("nested/file.tmp").exists());
    assert!(!root.join("nested/swap.swp").exists());
    assert!(!root.join("notes~").exists());
    assert!(!root.join("nested/.Trash-1000").exists());
    assert!(root.join("nested/keep.txt").exists());
    assert!(root.join("nested/important.tmp.txt").exists());
    assert!(root.join("backup~file").exists());
    Ok(())
}

#[rstest]
fn cleanup_requires_allow_delete(server: TestServer) -> Result<(), Error> {
    write_file(&server.path().join(".DS_Store"))?;
    let resp = cleanup(&server, "macos")?;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        resp.headers()
            .get("x-duck-media-error-code")
            .and_then(|v| v.to_str().ok()),
        Some("delete-disabled")
    );
    assert!(server.path().join(".DS_Store").exists());
    Ok(())
}

#[rstest]
fn cleanup_rejects_invalid_kinds(#[with(&["-A"])] server: TestServer) -> Result<(), Error> {
    let resp = cleanup(&server, "plan9")?;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        resp.headers()
            .get("x-duck-media-error-code")
            .and_then(|v| v.to_str().ok()),
        Some("invalid-cleanup")
    );

    let resp = cleanup(&server, "")?;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    Ok(())
}

#[rstest]
fn cleanup_skips_readonly_entries(
    #[with(&["-A", "-a", "user:pass@/:rw,/protected:ro"])] server: TestServer,
) -> Result<(), Error> {
    let root = server.path();
    write_file(&root.join(".DS_Store"))?;
    write_file(&root.join("protected/.DS_Store"))?;

    let resp = reqwest::blocking::Client::new()
        .post(format!("{}?cleanup=macos", server.url()))
        .basic_auth("user", Some("pass"))
        .send()?;
    assert_eq!(resp.status(), StatusCode::OK);
    let result: Value = serde_json::from_str(&resp.text()?)?;
    assert_eq!(result["deleted"], 1);
    assert_eq!(result["skipped"], 1);
    assert_eq!(result["failed"], 0);
    assert!(!root.join(".DS_Store").exists());
    assert!(root.join("protected/.DS_Store").exists());
    Ok(())
}
