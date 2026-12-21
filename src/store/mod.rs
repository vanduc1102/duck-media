#![allow(dead_code)]
//! SQLite persistence (`duck-media.db`): probe cache, scan history,
//! media job history, and user-saved settings. The one deliberate
//! exception to "no secrets in the DB" is the OpenSubtitles password
//! the user explicitly saves from the subtitle dialog (#30): it is
//! stored locally in this file and never returned by any API.
//! Failures degrade to `None` at call sites via the `Option`-returning
//! helpers; `open` itself returns `Err` so the caller can warn and continue.

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::media::probe::MediaInfo;
use crate::media::CompatEntry;

const SCHEMA_VERSION: i64 = 3;

const SETTINGS_TABLE_SQL: &str = "CREATE TABLE IF NOT EXISTS settings (
     key TEXT PRIMARY KEY,
     value TEXT NOT NULL,
     updated_at INTEGER NOT NULL
 );";

const NORMALIZED_TABLE_SQL: &str = "CREATE TABLE IF NOT EXISTS normalized_files (
     source_rel TEXT PRIMARY KEY,
     output_rel TEXT NOT NULL,
     profile TEXT NOT NULL,
     source_size INTEGER NOT NULL,
     source_mtime_ms INTEGER NOT NULL,
     output_size INTEGER NOT NULL,
     output_mtime_ms INTEGER NOT NULL,
     normalized_at INTEGER NOT NULL
 );";

pub struct Store {
    conn: Mutex<Connection>,
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let created = !parent.exists();
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create data dir {}", parent.display()))?;
            if created {
                restrict_dir_permissions(parent)?;
            }
        }
        let conn = Connection::open(path)
            .with_context(|| format!("failed to open database {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            bail!(
                "database {} schema version {version} is newer than this binary supports ({SCHEMA_VERSION})",
                path.display()
            );
        }
        let mut version = version;
        if version == 0 {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS probe_cache (
                     path TEXT NOT NULL,
                     size_bytes INTEGER NOT NULL,
                     mtime_ms INTEGER NOT NULL,
                     media_info_json TEXT NOT NULL,
                     probed_at INTEGER NOT NULL,
                     PRIMARY KEY (path, size_bytes, mtime_ms)
                 );
                 CREATE TABLE IF NOT EXISTS scan_runs (
                     id INTEGER PRIMARY KEY,
                     root_rel TEXT NOT NULL,
                     profile TEXT NOT NULL,
                     status TEXT NOT NULL,
                     started_at INTEGER NOT NULL,
                     finished_at INTEGER,
                     scanned INTEGER NOT NULL DEFAULT 0,
                     incompatible INTEGER NOT NULL DEFAULT 0,
                     skipped INTEGER NOT NULL DEFAULT 0,
                     error TEXT
                 );
                 CREATE TABLE IF NOT EXISTS scan_entries (
                     run_id INTEGER NOT NULL REFERENCES scan_runs(id) ON DELETE CASCADE,
                     rel_path TEXT NOT NULL,
                     compatible INTEGER NOT NULL,
                     reasons_json TEXT NOT NULL,
                     suggested_action TEXT NOT NULL DEFAULT '',
                     probe_json TEXT NOT NULL DEFAULT '{}'
                 );
                 CREATE INDEX IF NOT EXISTS idx_scan_entries_run ON scan_entries(run_id);
                 CREATE TABLE IF NOT EXISTS media_jobs (
                     id INTEGER PRIMARY KEY,
                     action TEXT NOT NULL,
                     source_rel TEXT NOT NULL,
                     destination_rel TEXT,
                     profile TEXT,
                     language TEXT,
                     status TEXT NOT NULL,
                     started_at INTEGER NOT NULL,
                     finished_at INTEGER,
                     error TEXT
                 );",
            )?;
            version = 1;
        }
        if version == 1 {
            conn.execute_batch(SETTINGS_TABLE_SQL)?;
            version = 2;
        }
        if version == 2 {
            conn.execute_batch(NORMALIZED_TABLE_SQL)?;
            version = 3;
        }
        conn.pragma_update(None, "user_version", version)?;
        let store = Self {
            conn: Mutex::new(conn),
        };
        restrict_db_permissions(path)?;
        Ok(store)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Mark jobs left `running` by a previous process as failed/interrupted.
    pub fn mark_interrupted_jobs(&self) {
        let conn = self.lock();
        let _ = conn.execute(
            "UPDATE media_jobs SET status = 'failed', finished_at = ?1, \
             error = COALESCE(error, 'interrupted by server restart') \
             WHERE status = 'running'",
            params![now_ms()],
        );
    }

    /// Recent scan runs across all roots (newest first).
    pub fn list_recent_scans(&self, limit: usize) -> Vec<Value> {
        let conn = self.lock();
        let mut stmt = match conn.prepare(
            "SELECT id, root_rel, profile, status, started_at, finished_at, scanned, incompatible, skipped, error \
             FROM scan_runs ORDER BY id DESC LIMIT ?1",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "root": r.get::<_, String>(1)?,
                    "profile": r.get::<_, String>(2)?,
                    "status": r.get::<_, String>(3)?,
                    "started_at": r.get::<_, i64>(4)?,
                    "finished_at": r.get::<_, Option<i64>>(5)?,
                    "scanned": r.get::<_, i64>(6)?,
                    "incompatible": r.get::<_, i64>(7)?,
                    "skipped": r.get::<_, i64>(8)?,
                    "error": r.get::<_, Option<String>>(9)?,
                }))
            })
            .ok();
        rows.map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    /// Startup pruning: stale probe rows (files gone), scan runs beyond
    /// `keep_runs` per root, media jobs older than 90 days.
    pub fn prune(&self, keep_runs: usize) {
        let conn = self.lock();
        let _ = conn.execute(
            "DELETE FROM media_jobs WHERE finished_at IS NOT NULL AND finished_at < ?1",
            params![now_ms() - 90 * 24 * 60 * 60 * 1000],
        );
        let mut stmt = match conn.prepare("SELECT DISTINCT root_rel FROM scan_runs") {
            Ok(s) => s,
            Err(_) => return,
        };
        let roots: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default();
        drop(stmt);
        for root in roots {
            let _ = conn.execute(
                "DELETE FROM scan_runs WHERE root_rel = ?1 AND id NOT IN \
                 (SELECT id FROM scan_runs WHERE root_rel = ?1 ORDER BY id DESC LIMIT ?2)",
                params![root, keep_runs as i64],
            );
        }
        let mut stmt = match conn.prepare("SELECT path FROM probe_cache") {
            Ok(s) => s,
            Err(_) => return,
        };
        let paths: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default();
        drop(stmt);
        for path in paths {
            if !Path::new(&path).exists() {
                let _ = conn.execute("DELETE FROM probe_cache WHERE path = ?1", params![path]);
            }
        }
    }

    pub fn get_probe(&self, path: &str, size_bytes: u64, mtime_ms: i64) -> Option<MediaInfo> {
        let conn = self.lock();
        let json: String = conn
            .query_row(
                "SELECT media_info_json FROM probe_cache \
                 WHERE path = ?1 AND size_bytes = ?2 AND mtime_ms = ?3",
                params![path, size_bytes as i64, mtime_ms],
                |r| r.get(0),
            )
            .ok()?;
        serde_json::from_str(&json).ok()
    }

    pub fn put_probe(&self, path: &str, size_bytes: u64, mtime_ms: i64, info: &MediaInfo) {
        if let Ok(json) = serde_json::to_string(info) {
            let conn = self.lock();
            let _ = conn.execute(
                "INSERT OR REPLACE INTO probe_cache (path, size_bytes, mtime_ms, media_info_json, probed_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![path, size_bytes as i64, mtime_ms, json, now_ms()],
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_scan(
        &self,
        root_rel: &str,
        profile: &str,
        status: &str,
        started_at: i64,
        finished_at: i64,
        scanned: u64,
        incompatible: u64,
        skipped: u64,
        error: Option<&str>,
        entries: &[CompatEntry],
    ) -> Option<i64> {
        let mut conn = self.lock();
        let tx = conn.transaction().ok()?;
        tx.execute(
            "INSERT INTO scan_runs (root_rel, profile, status, started_at, finished_at, scanned, incompatible, skipped, error) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                root_rel,
                profile,
                status,
                started_at,
                finished_at,
                scanned as i64,
                incompatible as i64,
                skipped as i64,
                error
            ],
        )
        .ok()?;
        let run_id = tx.last_insert_rowid();
        for entry in entries {
            let reasons = serde_json::to_string(&entry.reasons).unwrap_or_else(|_| "[]".into());
            let probe = serde_json::to_string(&entry.probe).unwrap_or_else(|_| "{}".into());
            tx.execute(
                "INSERT INTO scan_entries (run_id, rel_path, compatible, reasons_json, suggested_action, probe_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    run_id,
                    entry.path,
                    entry.compatible as i64,
                    reasons,
                    entry.suggested_action,
                    probe
                ],
            )
            .ok()?;
        }
        tx.commit().ok()?;
        Some(run_id)
    }

    pub fn list_scans(&self, root_rel: &str) -> Vec<Value> {
        let conn = self.lock();
        let mut stmt = match conn.prepare(
            "SELECT id, root_rel, profile, status, started_at, finished_at, scanned, incompatible, skipped, error \
             FROM scan_runs WHERE root_rel = ?1 ORDER BY id DESC LIMIT 50",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let rows = stmt
            .query_map(params![root_rel], |r| {
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "root": r.get::<_, String>(1)?,
                    "profile": r.get::<_, String>(2)?,
                    "status": r.get::<_, String>(3)?,
                    "started_at": r.get::<_, i64>(4)?,
                    "finished_at": r.get::<_, Option<i64>>(5)?,
                    "scanned": r.get::<_, i64>(6)?,
                    "incompatible": r.get::<_, i64>(7)?,
                    "skipped": r.get::<_, i64>(8)?,
                    "error": r.get::<_, Option<String>>(9)?,
                }))
            })
            .ok();
        rows.map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    pub fn get_scan(&self, id: i64) -> Option<Value> {
        let conn = self.lock();
        let run = conn
            .query_row(
                "SELECT id, root_rel, profile, status, scanned, incompatible, skipped FROM scan_runs WHERE id = ?1",
                params![id],
                |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "root": r.get::<_, String>(1)?,
                        "profile": r.get::<_, String>(2)?,
                        "status": r.get::<_, String>(3)?,
                        "scanned": r.get::<_, i64>(4)?,
                        "incompatible": r.get::<_, i64>(5)?,
                        "skipped": r.get::<_, i64>(6)?,
                    }))
                },
            )
            .ok()?;
        let mut stmt = conn
            .prepare(
                "SELECT rel_path, compatible, reasons_json, suggested_action, probe_json \
                 FROM scan_entries WHERE run_id = ?1 ORDER BY rel_path",
            )
            .ok()?;
        let entries: Vec<Value> = stmt
            .query_map(params![id], |r| {
                let reasons_raw: String = r.get(2)?;
                let probe_raw: String = r.get(4)?;
                Ok(json!({
                    "path": r.get::<_, String>(0)?,
                    "compatible": r.get::<_, i64>(1)? != 0,
                    "reasons": serde_json::from_str::<Value>(&reasons_raw).unwrap_or(json!([])),
                    "suggested_action": r.get::<_, String>(3)?,
                    "probe": serde_json::from_str::<Value>(&probe_raw).unwrap_or(json!({})),
                }))
            })
            .ok()?
            .flatten()
            .collect();
        let mut run = run;
        run["entries"] = json!(entries);
        Some(run)
    }

    pub fn start_job(
        &self,
        action: &str,
        source_rel: &str,
        destination_rel: Option<&str>,
        profile: Option<&str>,
        language: Option<&str>,
    ) -> Option<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO media_jobs (action, source_rel, destination_rel, profile, language, status, started_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, 'running', ?6)",
            params![action, source_rel, destination_rel, profile, language, now_ms()],
        )
        .ok()?;
        Some(conn.last_insert_rowid())
    }

    pub fn finish_job(&self, id: i64, status: &str, error: Option<&str>) {
        let conn = self.lock();
        let _ = conn.execute(
            "UPDATE media_jobs SET status = ?2, finished_at = ?3, error = ?4 WHERE id = ?1",
            params![id, status, now_ms(), error],
        );
    }

    pub fn list_jobs(&self, limit: usize) -> Vec<Value> {
        let conn = self.lock();
        let mut stmt = match conn.prepare(
            "SELECT id, action, source_rel, destination_rel, profile, language, status, started_at, finished_at, error \
             FROM media_jobs ORDER BY id DESC LIMIT ?1",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "action": r.get::<_, String>(1)?,
                    "source": r.get::<_, String>(2)?,
                    "destination": r.get::<_, Option<String>>(3)?,
                    "profile": r.get::<_, Option<String>>(4)?,
                    "language": r.get::<_, Option<String>>(5)?,
                    "status": r.get::<_, String>(6)?,
                    "started_at": r.get::<_, i64>(7)?,
                    "finished_at": r.get::<_, Option<i64>>(8)?,
                    "error": r.get::<_, Option<String>>(9)?,
                }))
            })
            .ok();
        rows.map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    pub fn get_setting(&self, key: &str) -> Option<String> {
        self.lock()
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .ok()
    }

    /// `None`/empty deletes the row; otherwise replaces the value.
    pub fn set_setting(&self, key: &str, value: Option<&str>) {
        let conn = self.lock();
        match value {
            Some(v) if !v.is_empty() => {
                let _ = conn.execute(
                    "INSERT OR REPLACE INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)",
                    params![key, v, now_ms()],
                );
            }
            _ => {
                let _ = conn.execute("DELETE FROM settings WHERE key = ?1", params![key]);
            }
        }
    }

    /// Saved OpenSubtitles connection settings with defaults applied.
    /// `base_url` is Some("")-cleared back to the public default constant.
    pub fn opensubtitles_settings(&self) -> OpensubtitlesSettings {
        OpensubtitlesSettings {
            base_url: self
                .get_setting(KEY_OS_BASE_URL)
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| crate::media::subtitles::DEFAULT_BASE_URL.to_string()),
            username: self.get_setting(KEY_OS_USERNAME).filter(|v| !v.is_empty()),
            password: self.get_setting(KEY_OS_PASSWORD).filter(|v| !v.is_empty()),
            api_key: self.get_setting(KEY_OS_API_KEY).filter(|v| !v.is_empty()),
        }
    }

    /// Save settings from the subtitle dialog. `Some("")` for base_url
    /// resets to the default; `Some("")`/None for password and api_key
    /// keeps the existing saved value; empty username clears it.
    pub fn save_opensubtitles_settings(
        &self,
        base_url: Option<&str>,
        username: Option<&str>,
        password: Option<&str>,
        api_key: Option<&str>,
    ) {
        if let Some(v) = base_url {
            self.set_setting(KEY_OS_BASE_URL, Some(v.trim().trim_end_matches('/')));
        }
        if let Some(v) = username {
            self.set_setting(KEY_OS_USERNAME, Some(v.trim()));
        }
        if let Some(v) = password {
            if !v.is_empty() {
                self.set_setting(KEY_OS_PASSWORD, Some(v));
            }
        }
        if let Some(v) = api_key {
            if !v.is_empty() {
                self.set_setting(KEY_OS_API_KEY, Some(v.trim()));
            }
        }
    }

    /// Last successful normalization/conversion record for a source path.
    pub fn get_normalization(&self, source_rel: &str) -> Option<NormalizedRecord> {
        self.lock()
            .query_row(
                "SELECT source_rel, output_rel, profile, source_size, source_mtime_ms, \
                 output_size, output_mtime_ms, normalized_at FROM normalized_files \
                 WHERE source_rel = ?1",
                params![source_rel],
                |r| {
                    Ok(NormalizedRecord {
                        source_rel: r.get(0)?,
                        output_rel: r.get(1)?,
                        profile: r.get(2)?,
                        source_size: r.get::<_, i64>(3)? as u64,
                        source_mtime_ms: r.get(4)?,
                        output_size: r.get::<_, i64>(5)? as u64,
                        output_mtime_ms: r.get(6)?,
                        normalized_at: r.get(7)?,
                    })
                },
            )
            .ok()
    }

    /// Insert or update a normalization record (keyed by source path).
    pub fn save_normalization(&self, record: &NormalizedRecord) {
        let conn = self.lock();
        let _ = conn.execute(
            "INSERT OR REPLACE INTO normalized_files \
             (source_rel, output_rel, profile, source_size, source_mtime_ms, \
              output_size, output_mtime_ms, normalized_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                record.source_rel,
                record.output_rel,
                record.profile,
                record.source_size as i64,
                record.source_mtime_ms,
                record.output_size as i64,
                record.output_mtime_ms,
                record.normalized_at
            ],
        );
    }
}

/// The DB stores user-saved OpenSubtitles secrets, so keep it (and its
/// WAL/SHM siblings) owner-only.
fn restrict_db_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut candidates = vec![path.to_path_buf()];
        for suffix in ["-wal", "-shm"] {
            let mut sibling = path.as_os_str().to_os_string();
            sibling.push(suffix);
            candidates.push(PathBuf::from(sibling));
        }
        for candidate in candidates {
            if candidate.exists() {
                std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o600))
                    .with_context(|| {
                        format!("failed to restrict permissions on {}", candidate.display())
                    })?;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn restrict_dir_permissions(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("failed to restrict permissions on {}", dir.display()))?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

const KEY_OS_BASE_URL: &str = "opensubtitles_base_url";
const KEY_OS_USERNAME: &str = "opensubtitles_username";
const KEY_OS_PASSWORD: &str = "opensubtitles_password";
const KEY_OS_API_KEY: &str = "opensubtitles_api_key";

/// Record of a file that was normalized/converted (#49).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedRecord {
    pub source_rel: String,
    pub output_rel: String,
    pub profile: String,
    pub source_size: u64,
    pub source_mtime_ms: i64,
    pub output_size: u64,
    pub output_mtime_ms: i64,
    pub normalized_at: i64,
}

/// OpenSubtitles connection settings as saved by the user (#30, #32).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OpensubtitlesSettings {
    pub base_url: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub api_key: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::ProbeSummary;

    fn temp_store() -> (assert_fs::TempDir, Store) {
        let dir = assert_fs::TempDir::new().unwrap();
        let store = Store::open(&dir.path().join("t.db")).unwrap();
        (dir, store)
    }

    #[test]
    fn open_is_idempotent_and_probe_roundtrip() {
        let (dir, store) = temp_store();
        let path = dir.path().join("duck-media.db");
        drop(store);
        let store = Store::open(&path).unwrap();
        let info = MediaInfo {
            container: "matroska,webm".into(),
            duration_secs: Some(1.0),
            size_bytes: 42,
            ..MediaInfo::default()
        };
        store.put_probe("/lib/a.mkv", 42, 7, &info);
        assert_eq!(store.get_probe("/lib/a.mkv", 42, 7), Some(info));
        assert_eq!(store.get_probe("/lib/a.mkv", 43, 7), None);
        assert_eq!(store.get_probe("/lib/a.mkv", 42, 8), None);
    }

    #[test]
    fn scan_and_job_roundtrip() {
        let (_dir, store) = temp_store();
        let entry = CompatEntry {
            path: "/a.mkv".into(),
            compatible: false,
            reasons: vec![crate::media::Reason::new("x", "why".into())],
            suggested_action: "normalize".into(),
            probe: ProbeSummary {
                container: "matroska".into(),
                video: vec!["h264".into()],
                audio: vec!["dts".into()],
                subtitles: vec![],
            },
        };
        let id = store
            .save_scan(
                "/Movies",
                "lg-safe",
                "completed",
                1,
                2,
                1,
                1,
                0,
                None,
                &[entry],
            )
            .unwrap();
        let scans = store.list_scans("/Movies");
        assert_eq!(scans.len(), 1);
        assert_eq!(scans[0]["id"], id);
        let got = store.get_scan(id).unwrap();
        assert_eq!(got["entries"][0]["path"], "/a.mkv");
        assert_eq!(got["entries"][0]["compatible"], false);

        let job = store
            .start_job("normalize", "/a.mkv", Some("/a.mp4"), Some("lg-safe"), None)
            .unwrap();
        store.finish_job(job, "completed", None);
        let jobs = store.list_jobs(10);
        assert_eq!(jobs[0]["status"], "completed");
    }

    #[test]
    fn opensubtitles_settings_roundtrip_and_defaults() {
        let (_dir, store) = temp_store();
        let initial = store.opensubtitles_settings();
        assert_eq!(initial.base_url, crate::media::subtitles::DEFAULT_BASE_URL);
        assert_eq!(initial.username, None);
        assert_eq!(initial.password, None);
        assert_eq!(initial.api_key, None);

        store.save_opensubtitles_settings(
            Some("http://127.0.0.1:9999/api/v1/"),
            Some("alice"),
            Some("secret1"),
            Some("k"),
        );
        let saved = store.opensubtitles_settings();
        assert_eq!(saved.base_url, "http://127.0.0.1:9999/api/v1");
        assert_eq!(saved.username.as_deref(), Some("alice"));
        assert_eq!(saved.password.as_deref(), Some("secret1"));
        assert_eq!(saved.api_key.as_deref(), Some("k"));

        // Blank password/api key keeps the saved ones; empty username clears it.
        store.save_opensubtitles_settings(None, Some(""), Some(""), None);
        let kept = store.opensubtitles_settings();
        assert_eq!(kept.password.as_deref(), Some("secret1"));
        assert_eq!(kept.username, None);
        assert_eq!(kept.api_key.as_deref(), Some("k"));

        // API key round-trip, kept on blank, overridden on new value.
        store.save_opensubtitles_settings(None, None, None, Some("key1"));
        assert_eq!(
            store.opensubtitles_settings().api_key.as_deref(),
            Some("key1")
        );
        store.save_opensubtitles_settings(None, None, None, Some(""));
        assert_eq!(
            store.opensubtitles_settings().api_key.as_deref(),
            Some("key1")
        );
        store.save_opensubtitles_settings(None, None, None, Some("key2"));
        assert_eq!(
            store.opensubtitles_settings().api_key.as_deref(),
            Some("key2")
        );

        // Empty base_url resets to the default.
        store.save_opensubtitles_settings(Some(""), None, None, None);
        assert_eq!(
            store.opensubtitles_settings().base_url,
            crate::media::subtitles::DEFAULT_BASE_URL
        );
    }

    #[test]
    fn marks_running_jobs_interrupted_on_recovery() {
        let (_dir, store) = temp_store();
        let running = store
            .start_job("normalize", "/a.mkv", Some("/a.mp4"), Some("lg-safe"), None)
            .unwrap();
        let done = store
            .start_job("convert", "/b.mkv", Some("/b.mp4"), Some("lg-safe"), None)
            .unwrap();
        store.finish_job(done, "completed", None);
        store.mark_interrupted_jobs();
        let jobs = store.list_jobs(10);
        let running_job = jobs.iter().find(|j| j["id"] == running).unwrap();
        assert_eq!(running_job["status"], "failed");
        assert!(running_job["finished_at"].is_i64());
        assert!(running_job["error"]
            .as_str()
            .unwrap_or_default()
            .contains("interrupted"));
        let done_job = jobs.iter().find(|j| j["id"] == done).unwrap();
        assert_eq!(done_job["status"], "completed");
    }

    #[test]
    fn recent_scans_list_across_roots() {
        let (_dir, store) = temp_store();
        store
            .save_scan("/a", "lg-safe", "completed", 1, 2, 1, 0, 0, None, &[])
            .unwrap();
        store
            .save_scan("/b", "lg-safe", "completed", 3, 4, 2, 1, 0, None, &[])
            .unwrap();
        assert_eq!(store.list_scans("/a").len(), 1);
        let recent = store.list_recent_scans(10);
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0]["root"], "/b");
        assert_eq!(recent[1]["root"], "/a");
    }

    #[cfg(unix)]
    #[test]
    fn database_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = assert_fs::TempDir::new().unwrap();
        let data_dir = dir.path().join("data");
        let db = data_dir.join("duck-media.db");
        let store = Store::open(&db).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&db), 0o600);
        assert_eq!(mode(&data_dir), 0o700);
        // Force WAL/SHM creation and re-open after loosening permissions.
        let info = MediaInfo::default();
        store.put_probe("/x.mkv", 1, 1, &info);
        let wal = data_dir.join("duck-media.db-wal");
        let shm = data_dir.join("duck-media.db-shm");
        for p in [&wal, &shm] {
            if p.exists() {
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o644)).unwrap();
            }
        }
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();
        drop(store);
        let _store = Store::open(&db).unwrap();
        assert_eq!(mode(&db), 0o600);
        for p in [&wal, &shm] {
            if p.exists() {
                assert_eq!(mode(p), 0o600, "{} not restricted", p.display());
            }
        }
    }

    #[test]
    fn migrates_v1_database_to_v2() {
        let dir = assert_fs::TempDir::new().unwrap();
        let path = dir.path().join("t.db");
        {
            let store = Store::open(&path).unwrap();
            store.set_setting("k", Some("v"));
        }
        // Pretend this is a v1 database without the settings table.
        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
            conn.execute_batch("DROP TABLE settings").unwrap();
        }
        let store = Store::open(&path).unwrap();
        let version: i64 = store
            .lock()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 3);
        store.set_setting("k2", Some("v2"));
        assert_eq!(store.get_setting("k2").as_deref(), Some("v2"));
    }

    #[test]
    fn migrates_v2_database_to_v3_and_keeps_normalizations() {
        let dir = assert_fs::TempDir::new().unwrap();
        let path = dir.path().join("t.db");
        {
            let store = Store::open(&path).unwrap();
            store.save_normalization(&NormalizedRecord {
                source_rel: "clips/a.mkv".into(),
                output_rel: "clips/a.mp4".into(),
                profile: "lg-safe".into(),
                source_size: 10,
                source_mtime_ms: 100,
                output_size: 8,
                output_mtime_ms: 200,
                normalized_at: 300,
            });
        }
        // Pretend this is a v2 database without the normalized_files table.
        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "user_version", 2).unwrap();
            conn.execute_batch("DROP TABLE normalized_files").unwrap();
        }
        let store = Store::open(&path).unwrap();
        let version: i64 = store
            .lock()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 3);
        // Table recreated after migration; saving works again.
        store.save_normalization(&NormalizedRecord {
            source_rel: "clips/a.mkv".into(),
            output_rel: "clips/a.mp4".into(),
            profile: "lg-safe".into(),
            source_size: 10,
            source_mtime_ms: 100,
            output_size: 8,
            output_mtime_ms: 200,
            normalized_at: 300,
        });
        assert!(store.get_normalization("clips/a.mkv").is_some());
    }

    #[test]
    fn normalization_record_roundtrip_and_upsert() {
        let dir = assert_fs::TempDir::new().unwrap();
        let db = dir.path().join("t.db");
        let record = NormalizedRecord {
            source_rel: "clips/a.mkv".into(),
            output_rel: "clips/a.mp4".into(),
            profile: "lg-safe".into(),
            source_size: 10,
            source_mtime_ms: 100,
            output_size: 8,
            output_mtime_ms: 200,
            normalized_at: 300,
        };
        {
            let store = Store::open(&db).unwrap();
            assert_eq!(store.get_normalization("clips/a.mkv"), None);
            store.save_normalization(&record);
        }
        let store = Store::open(&db).unwrap();
        assert_eq!(store.get_normalization("clips/a.mkv"), Some(record.clone()));
        let mut updated = record;
        updated.profile = "lg-1080p".into();
        updated.output_rel = "clips/a2.mp4".into();
        store.save_normalization(&updated);
        let got = store.get_normalization("clips/a.mkv").unwrap();
        assert_eq!(got.profile, "lg-1080p");
        assert_eq!(got.output_rel, "clips/a2.mp4");
    }
}
