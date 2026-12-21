# Architecture

## Request lifecycle

```
main.rs (bind listeners, TLS optional)
  └─ Server::call            (server/mod.rs; logging, CORS)
       └─ Server::handle
            ├─ __duck-media__/health          -> assets.rs (handle_internal)
            ├─ __duck-media__/version|upgrade -> api.rs (handle_update)
            ├─ __duck-media__/tasks[/<id>]    -> api.rs (handle_tasks, own auth)
            ├─ __duck-media__/media/...       -> api.rs (media endpoints)
            └─ everything else
                 ├─ auth.guard (auth.rs)      per-path rw/ro rules
                 ├─ GET dir/file              -> dirs.rs / files.rs
                 ├─ PUT/PATCH/DELETE/POST     -> files.rs, dirs.rs (cleanup)
                 ├─ COPY/MOVE/MKCOL/PROPFIND… -> webdav.rs
                 └─ background ops            -> tasks/mod.rs dispatch
```

`Server` holds `Args` (config), the `TaskManager`, and an upgrade flag.
Handlers are `async fn` methods on `Server` split across the
`server/` submodules (`files`, `dirs`, `webdav`, `api`, `assets`);
shared types and free helpers live in `server/mod.rs`.

## Background tasks

`POST __duck-media__/tasks` creates a task (`TaskManager::create`):
validated in `create_task` (paths contained under the serve root,
owner permissions, conflict policy), queued on a semaphore
(`MAX_CONCURRENT`), then run by `TaskManager::run` dispatch:

- `copy`/`move` → `tasks/engine.rs` (rename first, else rsync or internal copy)
- `info` → `tasks/info.rs` (recursive scan, auth-filtered)
- media actions → `src/media/` engines, results recorded in `src/store/`

Snapshots (`TaskSnapshot`) are owner-scoped, in-memory (max 200 kept),
pollable, and cancellable. Media snapshots carry an extra optional
`media` object (profile, compat entries, subtitle candidates).

## Persistence

- Library files themselves (serve path on disk) — the source of truth.
- Config/auth: YAML `--config` file and/or `DUCK_MEDIA_*` env, read at
  startup only (`src/args.rs`); never written back.
- SQLite (`src/store/`, `#13`): `<data-dir>/duck-media.db` holds the
  probe cache, scan history, and media job history. Generated/history
  data only — no users, and no secrets other than the OpenSubtitles
  password the user explicitly saves from the subtitle dialog (#30;
  write-only via the settings API). DB files are chmod 0600 and the
  data dir 0700 on unix (#35). If the DB cannot be opened the
  server warns and continues in-memory.

## Assets / UI

`assets/index.html|css|js` are embedded with `include_str!` and served
under `__duck-media_v<version>__/` (or from `--assets` dir when that
flag is given, with custom `index.html`/`404.html` support).
