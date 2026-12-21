use super::engine::canceled;
use super::*;

#[derive(Debug, Clone, Serialize)]
pub struct LargestFile {
    /// Path relative to the scanned root (just the name for a root file).
    pub path: String,
    pub size_bytes: u64,
}

/// Details computed by an `info` task. For folders the counts and sizes
/// describe the contents (the root folder itself is not counted); symlinks
/// are counted but never followed.
#[derive(Debug, Clone, Serialize)]
pub struct ItemInfo {
    /// `file`, `dir`, or `symlink`.
    pub kind: &'static str,
    /// Length of the entry itself (file or symlink); 0 for folders.
    pub size_bytes: u64,
    /// Sum of regular file sizes in the tree (the file itself for files).
    pub total_size_bytes: u64,
    pub file_count: u64,
    pub dir_count: u64,
    pub symlink_count: u64,
    /// Total counted entries below the root (1 for a lone file/symlink).
    pub total_count: u64,
    /// Direct children of a folder root; 0 otherwise.
    pub direct_children: u64,
    /// Deepest entry below the root (direct children are depth 1).
    pub max_depth: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub largest_file: Option<LargestFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newest_mtime_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_mtime_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symlink_target: Option<String>,
    /// Permission bits (`0o7777` mask) where the platform exposes them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode_octal: Option<u32>,
    pub readonly: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gid: Option<u32>,
}

pub(super) async fn compute_totals(src: &Path) -> Result<(u64, u64)> {
    let src = src.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut bytes = 0u64;
        let mut files = 0u64;
        for entry in WalkDir::new(&src).follow_links(false).into_iter().flatten() {
            let file_type = entry.file_type();
            if file_type.is_dir() {
                continue;
            }
            files += 1;
            if file_type.is_file() {
                if let Ok(meta) = entry.metadata() {
                    bytes = bytes.saturating_add(meta.len());
                }
            }
        }
        (bytes, files)
    })
    .await
    .context("failed to inspect source")
}

pub(super) fn time_ms(time: std::io::Result<SystemTime>) -> Option<u64> {
    time.ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
}

#[cfg(unix)]
pub(super) fn platform_meta(
    meta: &Metadata,
) -> (Option<u32>, Option<u64>, Option<u32>, Option<u32>) {
    use std::os::unix::fs::MetadataExt;
    (
        Some(meta.mode() & 0o7777),
        Some(meta.nlink()),
        Some(meta.uid()),
        Some(meta.gid()),
    )
}

#[cfg(not(unix))]
pub(super) fn platform_meta(
    _meta: &Metadata,
) -> (Option<u32>, Option<u64>, Option<u32>, Option<u32>) {
    (None, None, None, None)
}

pub(super) fn relative_slash(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Compute `ItemInfo` for `root`: instant metadata for the entry itself,
/// plus a recursive scan for folders. Symlinks are counted but never
/// followed; entries the task owner may not read, and entries that cannot
/// be inspected, are reported through the task's skipped count.
pub(super) async fn scan_info(task: &Task, root: &Path, root_meta: &Metadata) -> Result<ItemInfo> {
    let kind = if root_meta.is_dir() {
        "dir"
    } else if root_meta.is_symlink() {
        "symlink"
    } else {
        "file"
    };
    let (mode_octal, link_count, uid, gid) = platform_meta(root_meta);
    let symlink_target = if root_meta.is_symlink() {
        tokio::fs::read_link(root)
            .await
            .ok()
            .map(|target| target.to_string_lossy().into_owned())
    } else {
        None
    };
    let mime = if kind == "file" {
        Some(
            mime_guess::from_path(root)
                .first_or_octet_stream()
                .to_string(),
        )
    } else {
        None
    };
    let mut info = ItemInfo {
        kind,
        size_bytes: if root_meta.is_dir() {
            0
        } else {
            root_meta.len()
        },
        total_size_bytes: 0,
        file_count: 0,
        dir_count: 0,
        symlink_count: 0,
        total_count: 0,
        direct_children: 0,
        max_depth: 0,
        largest_file: None,
        modified_ms: time_ms(root_meta.modified()),
        created_ms: time_ms(root_meta.created()),
        newest_mtime_ms: None,
        oldest_mtime_ms: None,
        mime,
        symlink_target,
        mode_octal,
        readonly: root_meta.permissions().readonly(),
        link_count,
        uid,
        gid,
    };

    if !root_meta.is_dir() {
        info.total_count = 1;
        if kind == "file" {
            info.file_count = 1;
            info.total_size_bytes = root_meta.len();
            info.largest_file = Some(LargestFile {
                path: root
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                size_bytes: root_meta.len(),
            });
            task.add_bytes(root_meta.len());
        } else {
            info.symlink_count = 1;
        }
        task.add_files(1);
        return Ok(info);
    }

    let mut stack: Vec<(PathBuf, u64)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, dir_depth)) = stack.pop() {
        let mut entries = match tokio::fs::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(_) => {
                task.add_skipped(1, 0);
                continue;
            }
        };
        loop {
            if task.is_canceled() {
                return Err(canceled());
            }
            let entry = match entries.next_entry().await {
                Ok(Some(entry)) => entry,
                Ok(None) => break,
                Err(_) => {
                    task.add_skipped(1, 0);
                    break;
                }
            };
            let path = entry.path();
            let meta = match tokio::fs::symlink_metadata(&path).await {
                Ok(meta) => meta,
                Err(_) => {
                    task.add_skipped(1, 0);
                    continue;
                }
            };
            if task.auth.has_rules() {
                let rel = relative_slash(&task.serve_root, &path);
                let allowed = task
                    .auth
                    .can_access(task.owner.as_deref(), &rel, &Method::GET, &task.serve_root)
                    .await;
                if !allowed {
                    task.add_skipped(1, copied_entry_bytes(&meta));
                    continue;
                }
            }
            let depth = dir_depth + 1;
            if depth == 1 {
                info.direct_children += 1;
            }
            info.max_depth = info.max_depth.max(depth);
            info.total_count += 1;
            if let Some(ms) = time_ms(meta.modified()) {
                info.newest_mtime_ms = Some(info.newest_mtime_ms.map_or(ms, |v| v.max(ms)));
                info.oldest_mtime_ms = Some(info.oldest_mtime_ms.map_or(ms, |v| v.min(ms)));
            }
            let file_type = meta.file_type();
            if file_type.is_dir() {
                info.dir_count += 1;
                stack.push((path, depth));
            } else if file_type.is_symlink() {
                info.symlink_count += 1;
                task.add_files(1);
            } else {
                info.file_count += 1;
                task.add_files(1);
                if file_type.is_file() {
                    let len = meta.len();
                    info.total_size_bytes = info.total_size_bytes.saturating_add(len);
                    task.add_bytes(len);
                    let is_larger = info
                        .largest_file
                        .as_ref()
                        .is_none_or(|largest| len > largest.size_bytes);
                    if is_larger {
                        info.largest_file = Some(LargestFile {
                            path: relative_slash(root, &path),
                            size_bytes: len,
                        });
                    }
                }
            }
        }
    }
    Ok(info)
}
