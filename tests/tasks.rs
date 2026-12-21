mod fixtures;
mod utils;

use fixtures::{server, Error, TestServer};
use reqwest::StatusCode;
use rstest::rstest;
use serde_json::{json, Value};
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant, UNIX_EPOCH};

fn tasks_url(server: &TestServer) -> String {
    format!("{}__duck-media__/tasks", server.url())
}

fn create_task(
    server: &TestServer,
    action: &str,
    source: &str,
    destination: &str,
) -> Result<reqwest::blocking::Response, Error> {
    create_task_with_conflict(server, action, source, destination, None)
}

fn create_task_with_conflict(
    server: &TestServer,
    action: &str,
    source: &str,
    destination: &str,
    conflict: Option<&str>,
) -> Result<reqwest::blocking::Response, Error> {
    let mut payload = json!({
        "action": action,
        "source": source,
        "destination": destination,
    });
    if let Some(conflict) = conflict {
        payload["conflict"] = json!(conflict);
    }
    let body = serde_json::to_string(&payload)?;
    Ok(reqwest::blocking::Client::new()
        .post(tasks_url(server))
        .header("Content-Type", "application/json")
        .body(body)
        .send()?)
}

fn wait_task(server: &TestServer, id: u64) -> Result<Value, Error> {
    let url = format!("{}/{}", tasks_url(server), id);
    let start = Instant::now();
    loop {
        let text = reqwest::blocking::get(&url)?.text()?;
        let value: Value = serde_json::from_str(&text)?;
        let status = value["status"].as_str().unwrap_or_default();
        if matches!(status, "completed" | "failed" | "canceled") {
            return Ok(value);
        }
        if start.elapsed() > Duration::from_secs(10) {
            panic!("task {id} did not finish: {value}");
        }
        sleep(Duration::from_millis(50));
    }
}

fn create_and_wait(
    server: &TestServer,
    action: &str,
    source: &str,
    destination: &str,
) -> Result<Value, Error> {
    create_and_wait_with_conflict(server, action, source, destination, None)
}

fn create_and_wait_with_conflict(
    server: &TestServer,
    action: &str,
    source: &str,
    destination: &str,
    conflict: Option<&str>,
) -> Result<Value, Error> {
    let resp = create_task_with_conflict(server, action, source, destination, conflict)?;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let text = resp.text()?;
    let created: Value = serde_json::from_str(&text)?;
    let id = created["id"].as_u64().expect("task id");
    let finished = wait_task(server, id)?;
    if finished["status"] == "completed" {
        assert_eq!(finished["source"], source);
        assert_eq!(finished["destination"], destination);
        if finished["skipped"].as_u64().unwrap_or(0) == 0 {
            let engine = finished["engine"].as_str().unwrap_or_default();
            assert!(matches!(engine, "rsync" | "internal" | "rename"));
        }
    }
    Ok(finished)
}

#[rstest]
fn task_copy_file(#[with(&["-A"])] server: TestServer) -> Result<(), Error> {
    let finished = create_and_wait(&server, "copy", "/test.txt", "/copied.txt")?;
    assert_eq!(finished["status"], "completed");
    let text = reqwest::blocking::get(format!("{}copied.txt", server.url()))?.text()?;
    assert_eq!(text, "This is test.txt");
    assert!(server.path().join("test.txt").exists());
    Ok(())
}

#[cfg(unix)]
#[rstest]
fn task_copy_to_unwritable_destination_fails_fast(
    #[with(&["-A"])] server: TestServer,
) -> Result<(), Error> {
    use std::os::unix::fs::PermissionsExt;
    let readonly = server.path().join("readonly-dest");
    std::fs::create_dir(&readonly)?;
    std::fs::set_permissions(&readonly, std::fs::Permissions::from_mode(0o555))?;
    let resp = create_task(&server, "copy", "/test.txt", "/readonly-dest/copied.txt")?;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created: Value = serde_json::from_str(&resp.text()?)?;
    let finished = wait_task(&server, created["id"].as_u64().expect("task id"))?;
    std::fs::set_permissions(&readonly, std::fs::Permissions::from_mode(0o755))?;
    assert_eq!(finished["status"], "failed");
    let error = finished["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("not writable"),
        "unexpected error: {finished}"
    );
    assert!(!readonly.join("copied.txt").exists());
    Ok(())
}

#[rstest]
fn task_copy_dir(#[with(&["-A"])] server: TestServer) -> Result<(), Error> {
    let finished = create_and_wait(&server, "copy", "/dir1", "/dir1-copy")?;
    assert_eq!(finished["status"], "completed");
    assert!(server.path().join("dir1-copy/test.txt").exists());
    assert!(server.path().join("dir1-copy/index.html").exists());
    assert!(server.path().join("dir1/test.txt").exists());
    Ok(())
}

#[rstest]
fn task_move_file(#[with(&["-A"])] server: TestServer) -> Result<(), Error> {
    let finished = create_and_wait(&server, "move", "/test.txt", "/moved.txt")?;
    assert_eq!(finished["status"], "completed");
    assert!(!server.path().join("test.txt").exists());
    let text = reqwest::blocking::get(format!("{}moved.txt", server.url()))?.text()?;
    assert_eq!(text, "This is test.txt");
    Ok(())
}

#[rstest]
fn task_move_dir(#[with(&["-A"])] server: TestServer) -> Result<(), Error> {
    let finished = create_and_wait(&server, "move", "/dir1", "/dir1-moved")?;
    assert_eq!(finished["status"], "completed");
    assert!(!server.path().join("dir1").exists());
    assert!(server.path().join("dir1-moved/test.txt").exists());
    Ok(())
}

#[rstest]
fn task_move_creates_parent(#[with(&["-A"])] server: TestServer) -> Result<(), Error> {
    let finished = create_and_wait(&server, "move", "/test.txt", "/nested/dir/moved.txt")?;
    assert_eq!(finished["status"], "completed");
    assert!(!server.path().join("test.txt").exists());
    assert!(server.path().join("nested/dir/moved.txt").exists());
    Ok(())
}

#[rstest]
fn task_copy_overwrites_existing(#[with(&["-A"])] server: TestServer) -> Result<(), Error> {
    let finished = create_and_wait(&server, "copy", "/test.txt", "/index.html")?;
    assert_eq!(finished["status"], "completed");
    let text = reqwest::blocking::get(format!("{}index.html", server.url()))?.text()?;
    assert_eq!(text, "This is test.txt");
    Ok(())
}

fn set_mtime(path: &Path, seconds: u64) {
    let file = std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open file to set mtime");
    file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
        .expect("set mtime");
}

#[rstest]
fn task_copy_conflict_skip(#[with(&["-A"])] server: TestServer) -> Result<(), Error> {
    let dst = server.path().join("index.html");
    let finished =
        create_and_wait_with_conflict(&server, "copy", "/test.txt", "/index.html", Some("skip"))?;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["conflict"], "skip");
    assert_eq!(finished["skipped"], 1);
    assert_eq!(std::fs::read_to_string(&dst)?, "This is index.html");

    let finished = create_and_wait_with_conflict(
        &server,
        "copy",
        "/test.txt",
        "/copied-new.txt",
        Some("skip"),
    )?;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["skipped"], 0);
    assert_eq!(
        std::fs::read_to_string(server.path().join("copied-new.txt"))?,
        "This is test.txt"
    );
    Ok(())
}

#[rstest]
fn task_copy_conflict_skip_merges_directory(
    #[with(&["-A"])] server: TestServer,
) -> Result<(), Error> {
    std::fs::create_dir_all(server.path().join("src-tree"))?;
    std::fs::create_dir_all(server.path().join("dst-tree"))?;
    std::fs::write(server.path().join("src-tree/new.txt"), "new")?;
    std::fs::write(server.path().join("src-tree/existing.txt"), "source")?;
    std::fs::write(server.path().join("dst-tree/existing.txt"), "destination")?;
    std::fs::write(server.path().join("dst-tree/dest-only.txt"), "keep")?;

    let finished =
        create_and_wait_with_conflict(&server, "copy", "/src-tree", "/dst-tree", Some("skip"))?;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["skipped"], 1);
    assert_eq!(
        std::fs::read_to_string(server.path().join("dst-tree/new.txt"))?,
        "new"
    );
    assert_eq!(
        std::fs::read_to_string(server.path().join("dst-tree/existing.txt"))?,
        "destination"
    );
    assert_eq!(
        std::fs::read_to_string(server.path().join("dst-tree/dest-only.txt"))?,
        "keep"
    );
    Ok(())
}

#[rstest]
fn task_copy_conflict_newer(#[with(&["-A"])] server: TestServer) -> Result<(), Error> {
    std::fs::write(server.path().join("newer-src.txt"), "newer content")?;
    std::fs::write(server.path().join("newer-dst.txt"), "old")?;
    set_mtime(&server.path().join("newer-dst.txt"), 1_000);
    set_mtime(&server.path().join("newer-src.txt"), 2_000);

    let finished = create_and_wait_with_conflict(
        &server,
        "copy",
        "/newer-src.txt",
        "/newer-dst.txt",
        Some("newer"),
    )?;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["skipped"], 0);
    assert_eq!(
        std::fs::read_to_string(server.path().join("newer-dst.txt"))?,
        "newer content"
    );

    std::fs::write(server.path().join("older-src.txt"), "older content")?;
    std::fs::write(server.path().join("older-dst.txt"), "newer destination")?;
    set_mtime(&server.path().join("older-src.txt"), 1_000);
    set_mtime(&server.path().join("older-dst.txt"), 2_000);

    let finished = create_and_wait_with_conflict(
        &server,
        "copy",
        "/older-src.txt",
        "/older-dst.txt",
        Some("newer"),
    )?;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["skipped"], 1);
    assert_eq!(
        std::fs::read_to_string(server.path().join("older-dst.txt"))?,
        "newer destination"
    );
    Ok(())
}

#[rstest]
fn task_copy_conflict_different_size(#[with(&["-A"])] server: TestServer) -> Result<(), Error> {
    std::fs::write(server.path().join("same-src.txt"), "aaaa")?;
    std::fs::write(server.path().join("same-dst.txt"), "bbbb")?;
    std::fs::write(server.path().join("diff-src.txt"), "longer content")?;
    std::fs::write(server.path().join("diff-dst.txt"), "x")?;

    let finished = create_and_wait_with_conflict(
        &server,
        "copy",
        "/same-src.txt",
        "/same-dst.txt",
        Some("different-size"),
    )?;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["conflict"], "different-size");
    assert_eq!(finished["skipped"], 1);
    assert_eq!(
        std::fs::read_to_string(server.path().join("same-dst.txt"))?,
        "bbbb"
    );

    let finished = create_and_wait_with_conflict(
        &server,
        "copy",
        "/diff-src.txt",
        "/diff-dst.txt",
        Some("different-size"),
    )?;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["skipped"], 0);
    assert_eq!(
        std::fs::read_to_string(server.path().join("diff-dst.txt"))?,
        "longer content"
    );
    Ok(())
}

#[rstest]
fn task_copy_conflict_newer_or_different_size(
    #[with(&["-A"])] server: TestServer,
) -> Result<(), Error> {
    // Older source with a different size is overwritten.
    std::fs::write(server.path().join("smart-src.txt"), "different size")?;
    std::fs::write(server.path().join("smart-dst.txt"), "old")?;
    set_mtime(&server.path().join("smart-src.txt"), 1_000);
    set_mtime(&server.path().join("smart-dst.txt"), 2_000);
    let finished = create_and_wait_with_conflict(
        &server,
        "copy",
        "/smart-src.txt",
        "/smart-dst.txt",
        Some("newer-or-different-size"),
    )?;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["skipped"], 0);
    assert_eq!(
        std::fs::read_to_string(server.path().join("smart-dst.txt"))?,
        "different size"
    );

    // Newer source with the same size is overwritten.
    std::fs::write(server.path().join("smart2-src.txt"), "aaaa")?;
    std::fs::write(server.path().join("smart2-dst.txt"), "bbbb")?;
    set_mtime(&server.path().join("smart2-src.txt"), 2_000);
    set_mtime(&server.path().join("smart2-dst.txt"), 1_000);
    let finished = create_and_wait_with_conflict(
        &server,
        "copy",
        "/smart2-src.txt",
        "/smart2-dst.txt",
        Some("newer-or-different-size"),
    )?;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["skipped"], 0);
    assert_eq!(
        std::fs::read_to_string(server.path().join("smart2-dst.txt"))?,
        "aaaa"
    );

    // Same size and not newer is skipped.
    std::fs::write(server.path().join("smart3-src.txt"), "aaaa")?;
    std::fs::write(server.path().join("smart3-dst.txt"), "bbbb")?;
    set_mtime(&server.path().join("smart3-src.txt"), 1_000);
    set_mtime(&server.path().join("smart3-dst.txt"), 2_000);
    let finished = create_and_wait_with_conflict(
        &server,
        "copy",
        "/smart3-src.txt",
        "/smart3-dst.txt",
        Some("newer-or-different-size"),
    )?;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["skipped"], 1);
    assert_eq!(
        std::fs::read_to_string(server.path().join("smart3-dst.txt"))?,
        "bbbb"
    );
    Ok(())
}

#[rstest]
fn task_copy_conflict_smart_merges_directory(
    #[with(&["-A"])] server: TestServer,
) -> Result<(), Error> {
    std::fs::create_dir_all(server.path().join("cond-src/sub"))?;
    std::fs::create_dir_all(server.path().join("cond-dst"))?;
    std::fs::write(server.path().join("cond-src/new.txt"), "newer src")?;
    std::fs::write(server.path().join("cond-dst/new.txt"), "older dst")?;
    std::fs::write(server.path().join("cond-src/size.txt"), "longer src")?;
    std::fs::write(server.path().join("cond-dst/size.txt"), "x")?;
    std::fs::write(server.path().join("cond-src/old.txt"), "aaaa")?;
    std::fs::write(server.path().join("cond-dst/old.txt"), "bbbb")?;
    std::fs::write(server.path().join("cond-src/sub/nested.txt"), "nested")?;
    std::fs::write(server.path().join("cond-dst/extra.txt"), "keep")?;
    set_mtime(&server.path().join("cond-src/new.txt"), 2_000);
    set_mtime(&server.path().join("cond-dst/new.txt"), 1_000);
    set_mtime(&server.path().join("cond-src/size.txt"), 1_000);
    set_mtime(&server.path().join("cond-dst/size.txt"), 2_000);
    set_mtime(&server.path().join("cond-src/old.txt"), 1_000);
    set_mtime(&server.path().join("cond-dst/old.txt"), 2_000);

    let finished = create_and_wait_with_conflict(
        &server,
        "copy",
        "/cond-src",
        "/cond-dst",
        Some("newer-or-different-size"),
    )?;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["skipped"], 1);
    assert_eq!(
        std::fs::read_to_string(server.path().join("cond-dst/new.txt"))?,
        "newer src"
    );
    assert_eq!(
        std::fs::read_to_string(server.path().join("cond-dst/size.txt"))?,
        "longer src"
    );
    assert_eq!(
        std::fs::read_to_string(server.path().join("cond-dst/old.txt"))?,
        "bbbb"
    );
    assert_eq!(
        std::fs::read_to_string(server.path().join("cond-dst/sub/nested.txt"))?,
        "nested"
    );
    assert_eq!(
        std::fs::read_to_string(server.path().join("cond-dst/extra.txt"))?,
        "keep"
    );
    Ok(())
}

#[rstest]
fn task_info_folder(#[with(&["-A"])] server: TestServer) -> Result<(), Error> {
    let root = server.path();
    std::fs::create_dir_all(root.join("src/sub"))?;
    std::fs::write(root.join("src/a.txt"), "aaaa")?;
    std::fs::write(root.join("src/big.txt"), "0123456789")?;
    std::fs::write(root.join("src/sub/b.txt"), "bb")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink("a.txt", root.join("src/link.txt"))?;
    #[cfg(windows)]
    std::os::windows::fs::symlink_file("a.txt", root.join("src/link.txt"))?;
    set_mtime(&root.join("src/a.txt"), 1_000);
    set_mtime(&root.join("src/big.txt"), 3_000);
    set_mtime(&root.join("src/sub/b.txt"), 2_000);

    let finished = create_and_wait_with_conflict(&server, "info", "/src", "/src", None)?;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["action"], "info");
    assert_eq!(finished["skipped"], 0);
    let info = &finished["info"];
    assert_eq!(info["kind"], "dir");
    assert_eq!(info["total_size_bytes"], 16);
    assert_eq!(info["file_count"], 3);
    assert_eq!(info["dir_count"], 1);
    assert_eq!(info["symlink_count"], 1);
    assert_eq!(info["total_count"], 5);
    assert_eq!(info["direct_children"], 4);
    assert_eq!(info["max_depth"], 2);
    assert_eq!(info["largest_file"]["path"], "big.txt");
    assert_eq!(info["largest_file"]["size_bytes"], 10);
    assert_eq!(info["oldest_mtime_ms"], 1_000_000);
    assert!(info["newest_mtime_ms"].as_u64().unwrap_or(0) >= 3_000_000);
    #[cfg(unix)]
    assert!(info["mode_octal"]
        .as_u64()
        .is_some_and(|mode| mode & 0o777 == 0o755));

    let finished =
        create_and_wait_with_conflict(&server, "info", "/src/a.txt", "/src/a.txt", None)?;
    assert_eq!(finished["status"], "completed");
    let info = &finished["info"];
    assert_eq!(info["kind"], "file");
    assert_eq!(info["size_bytes"], 4);
    assert_eq!(info["total_size_bytes"], 4);
    assert_eq!(info["file_count"], 1);
    assert_eq!(info["mime"], "text/plain");
    assert_eq!(info["largest_file"]["path"], "a.txt");
    assert_eq!(info["largest_file"]["size_bytes"], 4);
    Ok(())
}

#[cfg(unix)]
#[rstest]
fn task_info_skips_unreadable_entries(
    #[with(&["-A", "-a", "alice:alice@/src:rw"])] server: TestServer,
) -> Result<(), Error> {
    let root = server.path();
    std::fs::create_dir_all(root.join("src"))?;
    std::fs::create_dir_all(root.join("shared/team"))?;
    std::fs::write(root.join("src/ok.txt"), "ok")?;
    std::fs::write(root.join("shared/team/secret.txt"), "secret")?;
    // Alice's grant covers /src only: the canonical target of this link
    // (shared/team) is outside it, so the entry must be skipped, not counted.
    std::os::unix::fs::symlink("../shared/team", root.join("src/team-link"))?;

    let body = serde_json::to_string(&json!({
        "action": "info",
        "source": "/src",
    }))?;
    let resp = reqwest::blocking::Client::new()
        .post(tasks_url(&server))
        .basic_auth("alice", Some("alice"))
        .header("Content-Type", "application/json")
        .body(body)
        .send()?;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created: Value = serde_json::from_str(&resp.text()?)?;
    let id = created["id"].as_u64().expect("task id");
    let finished = {
        let start = Instant::now();
        loop {
            let text = reqwest::blocking::Client::new()
                .get(format!("{tasks_url}/{id}", tasks_url = tasks_url(&server)))
                .basic_auth("alice", Some("alice"))
                .send()?
                .text()?;
            let value: Value = serde_json::from_str(&text)?;
            if matches!(
                value["status"].as_str().unwrap_or_default(),
                "completed" | "failed" | "canceled"
            ) {
                break value;
            }
            assert!(
                start.elapsed() <= Duration::from_secs(10),
                "task {id} timed out"
            );
            sleep(Duration::from_millis(50));
        }
    };
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["skipped"], 1);
    let info = &finished["info"];
    assert_eq!(info["file_count"], 1);
    assert_eq!(info["symlink_count"], 0);
    Ok(())
}

#[rstest]
fn task_move_conflict_newer(#[with(&["-A"])] server: TestServer) -> Result<(), Error> {
    std::fs::write(server.path().join("move-newer-src.txt"), "newer")?;
    std::fs::write(server.path().join("move-newer-dst.txt"), "older")?;
    set_mtime(&server.path().join("move-newer-src.txt"), 2_000);
    set_mtime(&server.path().join("move-newer-dst.txt"), 1_000);
    let finished = create_and_wait_with_conflict(
        &server,
        "move",
        "/move-newer-src.txt",
        "/move-newer-dst.txt",
        Some("newer"),
    )?;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["skipped"], 0);
    assert!(!server.path().join("move-newer-src.txt").exists());
    assert_eq!(
        std::fs::read_to_string(server.path().join("move-newer-dst.txt"))?,
        "newer"
    );

    std::fs::write(server.path().join("move-older-src.txt"), "older")?;
    std::fs::write(server.path().join("move-older-dst.txt"), "newer")?;
    set_mtime(&server.path().join("move-older-src.txt"), 1_000);
    set_mtime(&server.path().join("move-older-dst.txt"), 2_000);
    let finished = create_and_wait_with_conflict(
        &server,
        "move",
        "/move-older-src.txt",
        "/move-older-dst.txt",
        Some("newer"),
    )?;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["skipped"], 1);
    assert!(server.path().join("move-older-src.txt").exists());
    assert_eq!(
        std::fs::read_to_string(server.path().join("move-older-dst.txt"))?,
        "newer"
    );
    Ok(())
}

#[rstest]
fn task_move_conflict_skip(#[with(&["-A"])] server: TestServer) -> Result<(), Error> {
    let finished =
        create_and_wait_with_conflict(&server, "move", "/test.txt", "/index.html", Some("skip"))?;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["conflict"], "skip");
    assert_eq!(finished["skipped"], 1);
    assert!(server.path().join("test.txt").exists());
    assert_eq!(
        std::fs::read_to_string(server.path().join("index.html"))?,
        "This is index.html"
    );
    Ok(())
}

#[rstest]
fn task_copy_conflict_skip_allows_upload_only(
    #[with(&["--allow-upload"])] server: TestServer,
) -> Result<(), Error> {
    let finished =
        create_and_wait_with_conflict(&server, "copy", "/test.txt", "/index.html", Some("skip"))?;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["skipped"], 1);
    assert_eq!(
        std::fs::read_to_string(server.path().join("index.html"))?,
        "This is index.html"
    );
    Ok(())
}

#[rstest]
fn task_invalid_conflict_policy_rejected(#[with(&["-A"])] server: TestServer) -> Result<(), Error> {
    let resp =
        create_task_with_conflict(&server, "copy", "/test.txt", "/copied.txt", Some("bogus"))?;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        resp.headers().get("x-duck-media-error-code").unwrap(),
        "invalid-task"
    );
    Ok(())
}

#[rstest]
fn task_list_and_detail(
    #[with(&["--path-prefix", "xyz", "-A"])] server: TestServer,
) -> Result<(), Error> {
    let body = serde_json::to_string(&json!({
        "action": "copy",
        "source": "/test.txt",
        "destination": "/prefixed.txt",
    }))?;
    let resp = reqwest::blocking::Client::new()
        .post(format!("{}xyz/__duck-media__/tasks", server.url()))
        .header("Content-Type", "application/json")
        .body(body)
        .send()?;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created: Value = serde_json::from_str(&resp.text()?)?;
    let id = created["id"].as_u64().unwrap();
    let text =
        reqwest::blocking::get(format!("{}xyz/__duck-media__/tasks", server.url()))?.text()?;
    let tasks: Value = serde_json::from_str(&text)?;
    assert!(tasks.as_array().unwrap().iter().any(|v| v["id"] == id));
    let detail =
        reqwest::blocking::get(format!("{}xyz/__duck-media__/tasks/{id}", server.url()))?.text()?;
    let detail: Value = serde_json::from_str(&detail)?;
    assert_eq!(detail["id"], id);
    // Wait for the task before the server is stopped so file handles close.
    let mut status = detail["status"].as_str().unwrap_or_default().to_string();
    let start = Instant::now();
    while !matches!(status.as_str(), "completed" | "failed" | "canceled") {
        if start.elapsed() > Duration::from_secs(10) {
            panic!("task did not finish");
        }
        sleep(Duration::from_millis(50));
        let text =
            reqwest::blocking::get(format!("{}xyz/__duck-media__/tasks/{id}", server.url()))?
                .text()?;
        let detail: Value = serde_json::from_str(&text)?;
        status = detail["status"].as_str().unwrap_or_default().to_string();
    }
    assert_eq!(status, "completed");
    assert!(server.path().join("prefixed.txt").exists());
    Ok(())
}

#[rstest]
fn task_not_allowed(server: TestServer) -> Result<(), Error> {
    let resp = create_task(&server, "copy", "/test.txt", "/copied.txt")?;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        resp.headers().get("x-duck-media-error-code").unwrap(),
        "upload-disabled"
    );
    Ok(())
}

#[rstest]
fn task_move_requires_delete(#[with(&["--allow-upload"])] server: TestServer) -> Result<(), Error> {
    let resp = create_task(&server, "move", "/test.txt", "/moved.txt")?;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        resp.headers().get("x-duck-media-error-code").unwrap(),
        "delete-disabled"
    );
    Ok(())
}

#[rstest]
fn task_invalid_requests(#[with(&["-A"])] server: TestServer) -> Result<(), Error> {
    let resp = create_task(&server, "copy", "/test.txt", "/test.txt")?;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        resp.headers().get("x-duck-media-error-code").unwrap(),
        "invalid-task"
    );

    let resp = create_task(&server, "copy", "/dir1", "/dir1/nested")?;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        resp.headers().get("x-duck-media-error-code").unwrap(),
        "invalid-task"
    );

    let resp = create_task(&server, "copy", "/missing", "/dest")?;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let resp = create_task(&server, "copy", "/../escape", "/dest")?;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        resp.headers().get("x-duck-media-error-code").unwrap(),
        "invalid-path"
    );

    let resp = reqwest::blocking::Client::new()
        .post(tasks_url(&server))
        .header("Content-Type", "application/json")
        .body("{not json")
        .send()?;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        resp.headers().get("x-duck-media-error-code").unwrap(),
        "invalid-task"
    );

    let resp = reqwest::blocking::Client::new()
        .post(format!("{}/999/cancel", tasks_url(&server)))
        .send()?;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        resp.headers().get("x-duck-media-error-code").unwrap(),
        "task-not-found"
    );

    let resp = reqwest::blocking::get(format!("{}/999", tasks_url(&server)))?;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        resp.headers().get("x-duck-media-error-code").unwrap(),
        "task-not-found"
    );
    Ok(())
}

#[rstest]
fn task_auth(
    #[with(&["-A", "--auth", "user:pass@/dir1:rw"])] server: TestServer,
) -> Result<(), Error> {
    let resp = create_task(&server, "copy", "/dir1/test.txt", "/dir1/copied.txt")?;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let body = serde_json::to_string(&json!({
        "action": "copy",
        "source": "/dir1/test.txt",
        "destination": "/dir1/copied.txt",
    }))?;
    let client = reqwest::blocking::Client::new();
    let resp = client
        .post(tasks_url(&server))
        .basic_auth("user", Some("pass"))
        .header("Content-Type", "application/json")
        .body(body.clone())
        .send()?;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created: Value = serde_json::from_str(&resp.text()?)?;
    let id = created["id"].as_u64().unwrap();

    let resp = client
        .post(tasks_url(&server))
        .basic_auth("user", Some("pass"))
        .header("Content-Type", "application/json")
        .body(serde_json::to_string(&json!({
            "action": "copy",
            "source": "/test.txt",
            "destination": "/dir1/leak.txt",
        }))?)
        .send()?;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        resp.headers().get("x-duck-media-error-code").unwrap(),
        "forbidden"
    );

    let mut status = String::new();
    let start = Instant::now();
    while status != "completed" {
        if start.elapsed() > Duration::from_secs(10) {
            panic!("task did not finish");
        }
        sleep(Duration::from_millis(50));
        let text = client
            .get(format!("{}/{}", tasks_url(&server), id))
            .basic_auth("user", Some("pass"))
            .send()?
            .text()?;
        let value: Value = serde_json::from_str(&text)?;
        status = value["status"].as_str().unwrap_or_default().to_string();
    }
    assert!(server.path().join("dir1/copied.txt").exists());
    Ok(())
}

#[rstest]
fn task_owner_isolation(
    #[with(&[
        "-A",
        "--auth",
        "alice:pass1@/:rw",
        "--auth",
        "bob:pass2@/:rw"
    ])]
    server: TestServer,
) -> Result<(), Error> {
    let alice = reqwest::blocking::Client::new();
    let bob = reqwest::blocking::Client::new();
    let body = serde_json::to_string(&json!({
        "action": "copy",
        "source": "/test.txt",
        "destination": "/alice-copy.txt",
    }))?;
    let resp = alice
        .post(tasks_url(&server))
        .basic_auth("alice", Some("pass1"))
        .header("Content-Type", "application/json")
        .body(body)
        .send()?;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created: Value = serde_json::from_str(&resp.text()?)?;
    let id = created["id"].as_u64().unwrap();

    let bob_list: Value = serde_json::from_str(
        &bob.get(tasks_url(&server))
            .basic_auth("bob", Some("pass2"))
            .send()?
            .text()?,
    )?;
    assert!(bob_list.as_array().unwrap().iter().all(|v| v["id"] != id));

    let resp = bob
        .get(format!("{}/{id}", tasks_url(&server)))
        .basic_auth("bob", Some("pass2"))
        .send()?;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let resp = bob
        .post(format!("{}/{id}/cancel", tasks_url(&server)))
        .basic_auth("bob", Some("pass2"))
        .send()?;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let mut status = String::new();
    let start = Instant::now();
    while status != "completed" {
        if start.elapsed() > Duration::from_secs(10) {
            panic!("task did not finish");
        }
        sleep(Duration::from_millis(50));
        let text = alice
            .get(format!("{}/{id}", tasks_url(&server)))
            .basic_auth("alice", Some("pass1"))
            .send()?
            .text()?;
        let value: Value = serde_json::from_str(&text)?;
        status = value["status"].as_str().unwrap_or_default().to_string();
    }
    assert!(server.path().join("alice-copy.txt").exists());
    Ok(())
}

#[rstest]
fn task_copy_overwrite_requires_delete(
    #[with(&["--allow-upload"])] server: TestServer,
) -> Result<(), Error> {
    let resp = create_task(&server, "copy", "/test.txt", "/index.html")?;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        resp.headers().get("x-duck-media-error-code").unwrap(),
        "delete-disabled"
    );
    Ok(())
}
