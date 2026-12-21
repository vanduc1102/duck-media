# AGENTS.md — working on duck-media

duck-media is a Linux-only Rust media/file server (binary `duck-media`).
Read `docs/media-server-plan.md` for the media roadmap and `docs/architecture.md`
for request/task lifecycles. Branding/terminology: `docs/branding.md`.

## Commands

- Full gate (run before finishing any change): `scripts/check.sh`
  = `cargo fmt --all --check`, clippy `-D warnings`, `cargo test --locked --all --all-features`.
- Single test: `cargo test --test tasks task_copy_file`
- Build/run dev server: `cargo run -- <serve-path> -A -p 5000`
- Linux note: `src/main.rs` has a `compile_error!` for non-Linux targets.
  On a macOS/Windows host, verify with `cargo check` (ignore the Linux-only
  error) or run tests in a Linux Docker container.

## Development workflow (mandatory)

Every change — human or AI — follows this flow. No exceptions except the
one documented at the bottom.

1. **Duplicate check first.** Before writing any code, search existing
   issues and PRs for the work:
   `gh issue list --state all --search "<keywords>"` and the equivalent
   PR search (`gh pr list --state all --search "<keywords>"`).
   If a ticket already matches, reuse it — do not create a duplicate.
2. **Create a ticket if none exists.** `gh issue create`, following the
   templates in `.github/ISSUE_TEMPLATE/` (`bug_report.md`,
   `feature_requst.md`). The resulting issue number (e.g. `#42`) is the
   **ticket code** for everything that follows.
3. **Branch from up-to-date `main`.** `git checkout main && git pull`,
   then branch `feat/#<number>-<slug>` for features or
   `fix/#<number>-<slug>` for fixes.
4. **Implement on the branch.** Keep the change scoped to the ticket.
   `scripts/check.sh` must be green (fmt + clippy `-D warnings` + tests)
   before opening the PR.
5. **Commits carry the ticket code.** Every commit subject ends with the
   ticket reference, e.g. `feat(tasks): add compat-scan action (#42)`,
   `fix(auth): guard alias paths (#42)`.
6. **PR carries the ticket code + test report.** Title ends with
   `(#<number>)`; body includes `Closes #<number>` and a test report
   (commands run and their results). Merge only with CI green.
7. **Releases are batched, never per ticket.** Follow
   `docs/releasing.md`: `scripts/bump-version.sh <version>`, a
   `CHANGELOG.md` entry listing the included tickets, a
   `chore: release vX.Y.Z` commit, then tag and push. Individual tickets
   do not get their own release.

**Sole exception:** an explicit user request to commit/push directly to
`main` overrides this flow (e.g. "commit this directly to main").
Even then, reference the ticket code in the commit message if a ticket
exists, and still run `scripts/check.sh` first.

## Repo map

- `src/main.rs` — entry point, bind/listen, TLS, shutdown.
- `src/args.rs` — CLI (`build_cli`), `Args` struct, YAML config parsing.
  Every flag also has a `DUCK_MEDIA_*` env var and a kebab-case YAML key.
- `src/server/` — HTTP handling. `mod.rs` routing + `Server` struct;
  `api.rs` tasks/update/tokengen endpoints; `assets.rs` embedded assets +
  health; `files.rs` send/edit/hash/upload/delete; `dirs.rs` listing,
  search, zip, rendering, cleanup; `webdav.rs` PROPFIND/COPY/MOVE/etc.
- `src/tasks/` — background tasks. `mod.rs` types (`TaskAction`,
  `TaskSnapshot`, `TaskManager`) + dispatch; `engine.rs` copy/move/rsync;
  `info.rs` recursive info scan.
- `src/media/` — media features: `tools` (ffmpeg detection/download),
  `probe` (ffprobe), `profiles` (LG presets), `convert` (ffmpeg engine),
  `subtitles` (OpenSubtitles).
- `src/store/` — SQLite persistence (`rusqlite`, bundled): probe cache,
  scan history, media job history. See ticket #13.
- `src/auth.rs` — `AccessControl`: per-path rw/ro rules, digest/basic auth.
- `src/error.rs` — `DuckMediaErrorCode`: machine-readable API errors
  (also sent as `x-duck-media-error-code` header).
- `src/update.rs` — GitHub release check + self-upgrade (Linux only).
- `assets/` — web UI (plain HTML/CSS/JS, embedded via `include_str!`).
  `index.js` sections are banner-commented; keep new code in the matching section.
- `tests/` — black-box integration tests; they spawn the real binary
  (`tests/fixtures.rs`: `server()`, `tmpdir()`, `port()` fixtures).

## Recipes

1. **Add a CLI flag**: clap arg in `build_cli()` (with `.env("DUCK_MEDIA_…")`),
   field on `Args` (serde kebab-case key), wiring in `Args::parse`,
   row in README env table. Group related flags in a nested struct
   (e.g. `MediaArgs`) with `#[serde(flatten)]` so YAML keys stay flat.
2. **Add an endpoint**: route in `Server::handle`; reserved paths live under
   `__duck-media__/`. Always authenticate via `args.auth.guard` /
   `identify` like `handle_tasks` — never hand-roll auth. Add an error-code
   variant in `error.rs` instead of ad-hoc strings.
3. **Add a background task action**: variant on `TaskAction` (`src/tasks/mod.rs`,
   explicit serde rename if multi-word), fields on `TaskSpec`/`TaskSnapshot`
   with `#[serde(skip_serializing_if = "Option::is_none")]`, validation +
   permission checks in `create_task` (`server/api.rs`), engine in
   `tasks/engine.rs` or `src/media/`, progress via `task.set_*` helpers.
   Media actions also record a row in `store` (`media_jobs`).
4. **Add an error code**: `src/error.rs`, respond with
   `DuckMediaErrorCode::X.respond(res)` or `.respond_with(res, msg)`.
5. **Add a UI action**: context-menu item builders + modals in
   `assets/index.js`, styles in `assets/index.css`. Media labels must use
   `docs/branding.md` terminology exactly. Permission-aware disabled states
   come from the index payload (`IndexData` in `server/mod.rs`).
6. **Add a media feature**: new code in `src/media/<area>.rs`; probe with
   ffprobe, evaluate with `profiles::evaluate`; persist via `src/store/`;
   surface as a task (recipe 3) and UI action (recipe 5).

## Invariants — do not break

- Path containment: `guard_root_contained`, `join_path`/`join_within`,
  symlink-aware auth checks in `auth.rs`. A symlink must never grant more
  access than its target.
- Recursive delete/move is refused when a descendant has stricter (`:ro`)
  rules (`has_restricted_descendant`).
- Embedded assets: any file in `assets/` served by `server/assets.rs` must
  have a matching `include_str!/include_bytes!` const in `server/mod.rs`
  and a match arm — keep the three in sync.
- Task snapshots are owner-scoped (`is_owned_by`); share tokens must not
  mint new tokens (`tokengen` via-token check).
- Tests run offline: media integration tests generate tiny files with
  ffmpeg lavfi and skip cleanly when ffmpeg/ffprobe are absent.
- No `dbg!`/`todo!` (clippy denies them in `Cargo.toml` lints).
- Linux only: no `#[cfg(windows)]`/`target_os = "macos"` code. Windows/macOS
  *clients* (browsers, Microsoft WebDAV) are still supported clients.
