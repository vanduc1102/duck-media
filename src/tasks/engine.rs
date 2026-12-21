use super::info::compute_totals;
use super::*;

/// Whether this rsync understands `--info=progress2` (rsync 3+).
pub(super) fn detect_rsync() -> bool {
    let output = std::process::Command::new("rsync")
        .arg("--info=progress2")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output();
    output.map(|out| out.status.success()).unwrap_or_default()
}

/// Verify the effective destination directory accepts new entries by
/// creating and removing a temporary subdirectory containing a file. This
/// mirrors what a transfer needs (create directories, create temp files)
/// and fails fast on unwritable destinations.
pub(super) async fn ensure_destination_writable(dir: &Path) -> Result<()> {
    let unique = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default()
    );
    let probe_dir = dir.join(format!(".duckfs-probe-{unique}"));
    let probe_file = probe_dir.join("probe");
    let result = match tokio::fs::create_dir(&probe_dir).await {
        Ok(()) => tokio::fs::File::create(&probe_file)
            .await
            .map(|_| ())
            .map_err(anyhow::Error::from),
        Err(err) => Err(err.into()),
    };
    let _ = tokio::fs::remove_file(&probe_file).await;
    let _ = tokio::fs::remove_dir(&probe_dir).await;
    result.with_context(|| format!("destination directory {} is not writable", dir.display()))
}

pub(super) async fn run_rsync(task: &Task, src: &Path, dst: &Path, is_dir: bool) -> Result<()> {
    let mut command = Command::new("rsync");
    // Transfer contents and symlinks only. Preserving owner/group,
    // permissions, and times fails with EPERM on filesystems that present a
    // mapped owner different from this process (for example SMB/NFS
    // mounts), and umask-stripped directory modes can lock the receiver out
    // of directories it just created. The internal engine already treats
    // metadata updates as best-effort.
    command
        .arg("-rlt")
        .arg("--no-owner")
        .arg("--no-group")
        .arg("--no-perms")
        .arg("--omit-dir-times")
        .arg("--info=progress2")
        .arg("--no-inc-recursive")
        .arg("--");
    if is_dir {
        command.arg(dir_arg(src)).arg(dir_arg(dst));
    } else {
        command.arg(src).arg(dst);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().context("failed to start rsync")?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("missing rsync stdout"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("missing rsync stderr"))?;
    let stderr_task = tokio::spawn(async move {
        let mut output = String::new();
        let _ = stderr.read_to_string(&mut output).await;
        output
    });

    let mut buf = vec![0u8; 8192];
    let mut pending = String::new();
    let mut killed = false;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(CANCEL_POLL) => {
                if task.is_canceled() && !killed {
                    killed = true;
                    let _ = child.kill().await;
                }
            }
            read = stdout.read(&mut buf) => {
                let count = read.context("failed to read rsync output")?;
                if count == 0 {
                    break;
                }
                pending.push_str(&String::from_utf8_lossy(&buf[..count]));
                while let Some(index) = pending.find(['\r', '\n']) {
                    let line: String = pending.drain(..=index).collect();
                    parse_progress(&line, task);
                }
            }
        }
    }
    parse_progress(&pending, task);
    let status = child.wait().await.context("failed to wait for rsync")?;
    let stderr = stderr_task.await.unwrap_or_default();
    if !status.success() {
        let message = stderr
            .lines()
            .filter(|line| !line.trim().is_empty())
            .take(4)
            .collect::<Vec<_>>()
            .join("; ");
        if message.is_empty() {
            return Err(anyhow!("rsync exited with {status}"));
        }
        return Err(anyhow!("{message}"));
    }
    Ok(())
}

pub(super) fn dir_arg(path: &Path) -> OsString {
    let mut arg = path.as_os_str().to_owned();
    arg.push("/");
    arg
}

/// Parse one `--info=progress2` record, e.g.
/// `  1.05M  45%   12.34MB/s    0:00:01 (xfr#3, to-chk=12/20)`.
pub(super) fn parse_progress(line: &str, task: &Task) {
    let line = line.trim_matches(['\r', '\n']);
    if line.is_empty() {
        return;
    }
    for token in line.split_whitespace() {
        if let Some(raw) = token.strip_suffix('%') {
            if let Ok(percent) = raw.parse::<u8>() {
                task.set_percent(percent);
                break;
            }
        }
    }
    if let Some(index) = line.find("to-chk=") {
        let rest = &line[index + "to-chk=".len()..];
        if let Some((remain, total)) = rest.split_once('/') {
            let remain = leading_u64(remain);
            let total = leading_u64(total);
            if let (Some(remain), Some(total)) = (remain, total) {
                task.set_files(total.saturating_sub(remain), total);
            }
        }
    }
}

pub(super) fn leading_u64(value: &str) -> Option<u64> {
    let digits: String = value.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

pub(super) fn is_unsupported_option(err: &anyhow::Error) -> bool {
    let message = err.to_string();
    message.contains("unrecognized option") || message.contains("unknown option")
}

pub(super) async fn run_internal(task: &Task, src: &Path, dst: &Path, is_dir: bool) -> Result<()> {
    if !is_dir {
        let size = tokio::fs::metadata(src)
            .await
            .map(|meta| meta.len())
            .unwrap_or_default();
        task.set_totals(size, 1);
        copy_entry(task, src, dst).await?;
        return Ok(());
    }
    let (bytes, files) = compute_totals(src).await.unwrap_or_default();
    task.set_totals(bytes, files);
    copy_dir(task, src, dst).await
}

pub(super) type CopyFuture<'a> = Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>>;
/// `true` when the source entry was fully moved and no longer exists.
pub(super) type MoveFuture<'a> =
    Pin<Box<dyn std::future::Future<Output = Result<bool>> + Send + 'a>>;

pub(super) fn copy_entry<'a>(task: &'a Task, src: &'a Path, dst: &'a Path) -> CopyFuture<'a> {
    Box::pin(async move {
        if task.is_canceled() {
            return Err(canceled());
        }
        let meta = tokio::fs::symlink_metadata(src).await?;
        if meta.is_dir() {
            if let Ok(dest_meta) = tokio::fs::symlink_metadata(dst).await {
                if !dest_meta.is_dir() {
                    if task.conflict == ConflictPolicy::Overwrite {
                        return Err(anyhow!("destination is not a directory"));
                    }
                    task.add_skipped(1, 0);
                    return Ok(());
                }
            }
            copy_dir(task, src, dst).await
        } else {
            if let Ok(dest_meta) = tokio::fs::symlink_metadata(dst).await {
                if dest_meta.is_dir() {
                    if task.conflict == ConflictPolicy::Overwrite {
                        return Err(anyhow!("destination is a directory"));
                    }
                    task.add_skipped(1, copied_entry_bytes(&meta));
                    return Ok(());
                }
                if !conflict_allows_overwrite(task, &meta, &dest_meta) {
                    task.add_skipped(1, copied_entry_bytes(&meta));
                    return Ok(());
                }
            }
            if meta.is_symlink() {
                copy_symlink(task, src, dst).await
            } else {
                copy_file(task, src, dst).await
            }
        }
    })
}

pub(super) fn copied_entry_bytes(meta: &Metadata) -> u64 {
    if meta.is_file() {
        meta.len()
    } else {
        0
    }
}

pub(super) fn conflict_allows_overwrite(
    task: &Task,
    src_meta: &Metadata,
    dst_meta: &Metadata,
) -> bool {
    match task.conflict {
        ConflictPolicy::Overwrite => true,
        ConflictPolicy::Skip => false,
        ConflictPolicy::Newer => {
            same_entry_kind(src_meta, dst_meta) && is_source_newer(src_meta, dst_meta)
        }
        ConflictPolicy::DifferentSize => {
            same_entry_kind(src_meta, dst_meta) && source_size_differs(src_meta, dst_meta)
        }
        ConflictPolicy::NewerOrDifferentSize => {
            same_entry_kind(src_meta, dst_meta)
                && (is_source_newer(src_meta, dst_meta) || source_size_differs(src_meta, dst_meta))
        }
    }
}

pub(super) fn same_entry_kind(src_meta: &Metadata, dst_meta: &Metadata) -> bool {
    src_meta.is_dir() == dst_meta.is_dir()
}

pub(super) fn is_source_newer(src_meta: &Metadata, dst_meta: &Metadata) -> bool {
    let src_time = src_meta.modified().ok().or_else(|| src_meta.created().ok());
    let dst_time = dst_meta.modified().ok().or_else(|| dst_meta.created().ok());
    matches!((src_time, dst_time), (Some(src), Some(dst)) if src > dst)
}

pub(super) fn source_size_differs(src_meta: &Metadata, dst_meta: &Metadata) -> bool {
    !src_meta.is_dir() && !dst_meta.is_dir() && src_meta.len() != dst_meta.len()
}

pub(super) fn copy_dir<'a>(task: &'a Task, src: &'a Path, dst: &'a Path) -> CopyFuture<'a> {
    Box::pin(async move {
        tokio::fs::create_dir_all(dst).await?;
        let mut entries = tokio::fs::read_dir(src).await?;
        while let Some(entry) = entries.next_entry().await? {
            if task.is_canceled() {
                return Err(canceled());
            }
            copy_entry(task, &entry.path(), &dst.join(entry.file_name())).await?;
        }
        Ok(())
    })
}

/// Move one entry onto `dst`, recursing into directories that already exist
/// on both sides so the conflict policy is applied per entry instead of to
/// the whole subtree. Returns `true` when nothing of the source entry
/// remains (moved or merged away), `false` when it was skipped and stays.
pub(super) fn move_entry<'a>(task: &'a Task, src: &'a Path, dst: &'a Path) -> MoveFuture<'a> {
    Box::pin(async move {
        if task.is_canceled() {
            return Err(canceled());
        }
        let meta = tokio::fs::symlink_metadata(src).await?;
        if meta.is_dir() {
            if let Ok(dest_meta) = tokio::fs::symlink_metadata(dst).await {
                if !dest_meta.is_dir() {
                    if task.conflict == ConflictPolicy::Overwrite {
                        return Err(anyhow!("destination is not a directory"));
                    }
                    task.add_skipped(1, 0);
                    return Ok(false);
                }
            }
            tokio::fs::create_dir_all(dst).await?;
            // Collect first: entries move out of `src` (and emptied
            // subdirectories are removed) while iterating.
            let mut paths = Vec::new();
            {
                let mut entries = tokio::fs::read_dir(src).await?;
                while let Some(entry) = entries.next_entry().await? {
                    paths.push(entry.path());
                }
            }
            let mut remaining = false;
            for path in paths {
                if task.is_canceled() {
                    return Err(canceled());
                }
                let Some(file_name) = path.file_name() else {
                    continue;
                };
                if !move_entry(task, &path, &dst.join(file_name)).await? {
                    remaining = true;
                }
            }
            if remaining {
                return Ok(false);
            }
            tokio::fs::remove_dir(src).await?;
            Ok(true)
        } else {
            if let Ok(dest_meta) = tokio::fs::symlink_metadata(dst).await {
                if dest_meta.is_dir() {
                    if task.conflict == ConflictPolicy::Overwrite {
                        return Err(anyhow!("destination is a directory"));
                    }
                    task.add_skipped(1, copied_entry_bytes(&meta));
                    return Ok(false);
                }
                if !conflict_allows_overwrite(task, &meta, &dest_meta) {
                    task.add_skipped(1, copied_entry_bytes(&meta));
                    return Ok(false);
                }
            }
            match tokio::fs::rename(src, dst).await {
                Ok(()) => {
                    task.add_bytes(copied_entry_bytes(&meta));
                    task.add_files(1);
                    Ok(true)
                }
                Err(err) if is_cross_device(&err) => {
                    if meta.is_symlink() {
                        copy_symlink(task, src, dst).await?;
                    } else {
                        copy_file(task, src, dst).await?;
                    }
                    tokio::fs::remove_file(src).await?;
                    Ok(true)
                }
                Err(err) => Err(err.into()),
            }
        }
    })
}

pub(super) async fn copy_file(task: &Task, src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut reader = tokio::fs::File::open(src).await?;
    let mut writer = tokio::fs::File::create(dst).await?;
    let mut buf = vec![0u8; BUF_SIZE];
    loop {
        if task.is_canceled() {
            return Err(canceled());
        }
        let count = reader.read(&mut buf).await?;
        if count == 0 {
            break;
        }
        writer.write_all(&buf[..count]).await?;
        task.add_bytes(count as u64);
    }
    writer.flush().await?;
    let std_file = writer.into_std().await;
    if let Ok(meta) = tokio::fs::metadata(src).await {
        let _ = tokio::fs::set_permissions(dst, meta.permissions()).await;
        if let Ok(modified) = meta.modified() {
            let _ = std_file.set_modified(modified);
        }
    }
    task.add_files(1);
    Ok(())
}

pub(super) async fn copy_symlink(task: &Task, src: &Path, dst: &Path) -> Result<()> {
    let target = tokio::fs::read_link(src).await?;
    if let Some(parent) = dst.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let _ = tokio::fs::remove_file(dst).await;

    #[cfg(unix)]
    {
        let dst = dst.to_path_buf();
        tokio::task::spawn_blocking(move || std::os::unix::fs::symlink(&target, &dst))
            .await
            .context("failed to copy symlink")??;
    }
    task.add_files(1);
    Ok(())
}

pub(super) async fn remove_path(path: &Path) -> Result<()> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(meta) if meta.is_dir() => tokio::fs::remove_dir_all(path).await.map_err(Into::into),
        Ok(_) => tokio::fs::remove_file(path).await.map_err(Into::into),
        Err(_) => Ok(()),
    }
}

pub(super) fn percent_of(done: u64, total: u64) -> Option<u8> {
    done.min(total)
        .saturating_mul(100)
        .checked_div(total)
        .map(|value| value as u8)
}

pub(super) fn is_cross_device(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(18) // EXDEV
}

pub(super) fn canceled() -> anyhow::Error {
    anyhow!("canceled")
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}
