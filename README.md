# duck-media

[![CI](https://github.com/vanduc1102/duck-media/actions/workflows/ci.yaml/badge.svg)](https://github.com/vanduc1102/duck-media/actions/workflows/ci.yaml)
[![Crates](https://img.shields.io/crates/v/duck-media.svg)](https://crates.io/crates/duck-media)
[![Docker Pulls](https://img.shields.io/docker/pulls/vanduc1102/duck-media)](https://hub.docker.com/r/vanduc1102/duck-media)

duck-media is a Linux media server manager for your library and TV. It supports static serving, uploading, searching, accessing control, webdav...

## Screenshots

<table>
  <tr>
    <td align="center"><img src="docs/screenshots/main-view.jpg" width="280" alt="duck-media folder view with list layout and action icons"><br><sub>Folder view</sub></td>
    <td align="center"><img src="docs/screenshots/paste-conflicts.jpg" width="280" alt="duck-media paste conflict resolution dialog"><br><sub>Paste conflict resolution</sub></td>
  </tr>
  <tr>
    <td align="center"><img src="docs/screenshots/task-status-bar.jpg" width="280" alt="duck-media folder view with background task status bar"><br><sub>Background task status bar</sub></td>
    <td align="center"><img src="docs/screenshots/background-tasks-panel.jpg" width="280" alt="duck-media background tasks panel"><br><sub>Background tasks panel</sub></td>
  </tr>
</table>

## Features

- Serve static files
- Media library management: recursively check folders for LG TV compatibility, normalize files to a chosen TV profile, convert MKV to MP4, and download subtitles from OpenSubtitles (see [docs/media.md](docs/media.md))
- Download folder as zip file
- Upload files and folders (Drag & Drop)
- Create/Edit/Search files
- Resumable/partial uploads/downloads
- Access control
- Support https
- Support webdav
- Easy to use with curl

## Install

### Download binary from GitHub (Linux)

Install the prebuilt Linux binary directly from GitHub Releases:

```sh
curl -fsSL https://raw.githubusercontent.com/vanduc1102/duck-media/main/scripts/install-linux.sh | sudo bash
```

See the [Linux installation guide](docs/linux-install.md) for manual downloads, ARM targets, running duck-media as a systemd daemon, release publishing, and building from source.

### With cargo

```sh
cargo install duck-media
```

Install directly from the public GitHub repository:

```sh
cargo install --git https://github.com/vanduc1102/duck-media --locked --force
```

### With docker

```
docker run -v `pwd`:/data -p 5000:5000 --rm vanduc1102/duck-media /data -A --allow-media
```

The in-app (About → Upgrade) self-upgrade does not apply to containers — update by pulling a newer image tag. The Docker image bundles static `ffmpeg`/`ffprobe` (amd64/arm64; the arm/v7 image has none — mount your own binary with `--ffmpeg-path`), so media features work out of the box in the container. The SQLite database and downloaded tools live under the data dir (`DUCK_MEDIA_DATA_DIR`, default `/data/.duck-media` in the image); keeping `/data` on a persistent volume preserves scan/job history across container recreation.

Download the Linux binary from [Github Releases](https://github.com/vanduc1102/duck-media/releases), unzip and add duck-media to your $PATH.

## CLI

```
info: syncing channel updates for stable-aarch64-unknown-linux-gnu
info: latest update on 2026-11-27 for version 1.100.1 (20ddd0171 2026-11-25)
info: downloading 5 components
warn: the missing active toolchain `stable-aarch64-unknown-linux-gnu` has been auto-installed
warn: this might cause rustup commands to take longer time to finish than expected
info: you may opt out with `RUSTUP_AUTO_INSTALL=0` or `rustup set auto-install disable`
duck-media is a Linux media server manager for your library and TV -
https://github.com/vanduc1102/duck-media

Usage: duck-media [OPTIONS] [serve-path]

Arguments:
  [serve-path]  Specific path to serve [default: .]

Options:
  -c, --config <file>                  Specify configuration file
  -b, --bind <addrs>                   Specify bind address or unix socket
  -p, --port <port>                    Specify port to listen on [default: 5000]
      --path-prefix <path>             Specify a path prefix
      --hidden <value>                 Hide paths from directory listings, e.g. tmp,*.log,*.lock
  -a, --auth <rules>                   Add auth roles, e.g. user:pass@/dir1:rw,/dir2
  -A, --allow-all                      Allow all operations
      --allow-upload                   Allow upload files/folders
      --allow-delete                   Allow delete files/folders
      --allow-search                   Allow search files/folders
      --allow-symlink                  Allow symlink to files/folders outside root directory
      --allow-archive                  Allow download folders as archive file
      --allow-hash                     Allow ?hash query to get file sha256 hash
      --enable-cors                    Enable CORS, sets `Access-Control-Allow-Origin: *`
      --render-index                   Serve index.html when requesting a directory, returns 404 if
                                       not found index.html
      --render-try-index               Serve index.html when requesting a directory, returns
                                       directory listing if not found index.html
      --render-spa                     Serve SPA(Single Page Application)
      --assets <path>                  Set the path to the assets directory for overriding the
                                       built-in assets
      --log-format <format>            Customize http log format
      --log-file <file>                Specify the file to save logs to, other than stdout/stderr
      --compress <level>               Set zip compress level [default: low] [possible values: none,
                                       low, medium, high]
      --allow-media                    Allow media features (compatibility check, normalize,
                                       convert, subtitles)
      --media-profile <id>             Default LG TV compatibility profile [default: lg-safe]
      --media-profile-file <path>      YAML file defining a custom media profile
      --media-crf <n>                  x264 quality when transcoding video [default: 18]
      --media-concurrency <n>          ffmpeg jobs running at once [default: 1]
      --subtitle-languages <langs>     Default subtitle languages, comma-separated [default: vi,en]
      --opensubtitles-api-key <key>    OpenSubtitles.com API key
      --opensubtitles-username <user>  OpenSubtitles.com username (for subtitle downloads)
      --opensubtitles-password <pass>  OpenSubtitles.com password (for subtitle downloads)
      --data-dir <path>                Data directory for the SQLite database and media tools
      --tools-dir <path>               Directory holding downloaded media tools
      --ffmpeg-path <path>             Path to ffmpeg executable
      --ffprobe-path <path>            Path to ffprobe executable
      --no-install-tools               Never download missing media tools
      --mkvmerge-path <path>           Path to mkvmerge executable
      --upgrade                        Upgrade the installed binary to the latest release, then exit
      --completions <shell>            Print shell completion script for <shell> [possible values:
                                       bash, elvish, fish, powershell, zsh]
      --tls-cert <path>                Path to an SSL/TLS certificate to serve with HTTPS
      --tls-key <path>                 Path to the SSL/TLS certificate's private key
  -h, --help                           Print help
  -V, --version                        Print version
```

## Examples

Serve current working directory in read-only mode

```
duck-media
```

Allow all operations like upload/delete/search/create/edit...

```
duck-media -A
```

Only allow upload operation

```
duck-media --allow-upload
```

Serve a specific directory

```
duck-media Downloads
```

Serve a single file

```
duck-media linux-distro.iso
```

Serve a single-page application like react/vue

```
duck-media --render-spa
```

Serve a static website with index.html

```
duck-media --render-index
```

Require username/password

```
duck-media -a admin:123@/:rw
```

Listen on specific host:ip

```
duck-media -b 127.0.0.1 -p 80
```

Listen on unix socket

```
duck-media -b /tmp/duck-media.socket
```

Use https

```
duck-media --tls-cert my.crt --tls-key my.key
```

## API

Upload a file

```sh
curl -T path-to-file http://127.0.0.1:5000/new-path/path-to-file
```

Download a file

```sh
curl http://127.0.0.1:5000/path-to-file           # download the file
curl http://127.0.0.1:5000/path-to-file?hash      # retrieve the sha256 hash of the file
```

Download a folder as zip file

```sh
curl -o path-to-folder.zip http://127.0.0.1:5000/path-to-folder?zip
```

Delete a file/folder

```sh
curl -X DELETE http://127.0.0.1:5000/path-to-file-or-folder
```

Create a directory

```sh
curl -X MKCOL http://127.0.0.1:5000/path-to-folder
```

Move the file/folder to the new path

```sh
curl -X MOVE http://127.0.0.1:5000/path -H "Destination: http://127.0.0.1:5000/new-path"
```

List/search directory contents

```sh
curl http://127.0.0.1:5000?q=Dockerfile           # search for files, similar to `find -name Dockerfile`
curl http://127.0.0.1:5000?simple                 # output names only, similar to `ls -1`
curl http://127.0.0.1:5000?json                   # output paths in json format
```

With authorization (Both basic or digest auth works)

```sh
curl http://127.0.0.1:5000/file --user user:pass                 # basic auth
curl http://127.0.0.1:5000/file --user user:pass --digest        # digest auth
```

Resumable downloads

```sh
curl -C- -o file http://127.0.0.1:5000/file
```

Resumable uploads

```sh
upload_offset=$(curl -I -s http://127.0.0.1:5000/file | tr -d '\r' | sed -n 's/content-length: //p')
dd skip=$upload_offset if=file status=none ibs=1 | \
  curl -X PATCH -H "X-Update-Range: append" --data-binary @- http://127.0.0.1:5000/file
```

Health checks

```sh
curl http://127.0.0.1:5000/__duck-media__/health
```

<details>
<summary><h2>Advanced Topics</h2></summary>

### Access Control

duck-media supports account based access control. You can control who can do what on which path with `--auth`/`-a`.

```
duck-media -a admin:admin@/:rw -a guest:guest@/
duck-media -a user:pass@/:rw,/dir1 -a @/
```

1. Use `@` to separate the account and paths. No account means anonymous user.
2. Use `:` to separate the username and password of the account.
3. Use `,` to separate paths.
4. Use path suffix `:rw`/`:ro` set permissions: `read-write`/`read-only`. `:ro` can be omitted.

- `-a admin:admin@/:rw`: `admin` has complete permissions for all paths.
- `-a guest:guest@/`: `guest` has read-only permissions for all paths.
- `-a user:pass@/:rw,/dir1`: `user` has read-write permissions for `/*`, has read-only permissions for `/dir1/*`.
- `-a @/`: All paths is publicly accessible, everyone can view/download it.

Recursive operations respect nested rules: deleting or moving a directory is refused when its subtree contains a path with stricter permissions. An account with `:rw` on `/` can therefore not remove or relocate a child that is restricted to `:ro` through `DELETE /` or a directory `MOVE`. Such a refusal returns `403 Forbidden` with `X-Duck-Fs-Error-Code: readonly-descendant`; a plain permission denial returns `X-Duck-Fs-Error-Code: forbidden`.

**Auth permissions are restricted by duck-media global permissions.** If duck-media does not enable upload permissions via `--allow-upload`, then the account will not have upload permissions even if it is granted `read-write`(`:rw`) permissions.

Permissions are evaluated against both the request path and the canonical path it resolves to through symbolic links; a link cannot grant more access than its target. See [SECURITY.md](SECURITY.md) for the detailed rules.

#### Hashed Password

duck-media supports the use of sha-512 hashed password.

Create hashed password:

```sh
$ openssl passwd -6 123456 # or `mkpasswd -m sha-512 123456`
$6$tWMB51u6Kb2ui3wd$5gVHP92V9kZcMwQeKTjyTRgySsYJu471Jb1I6iHQ8iZ6s07GgCIO69KcPBRuwPE5tDq05xMAzye0NxVKuJdYs/
```

Use hashed password:

```sh
duck-media -a 'admin:$6$tWMB51u6Kb2ui3wd$5gVHP92V9kZcMwQeKTjyTRgySsYJu471Jb1I6iHQ8iZ6s07GgCIO69KcPBRuwPE5tDq05xMAzye0NxVKuJdYs/@/:rw'
```

> The hashed password contains `$6`, which can expand to a variable in some shells, so you have to use **single quotes** to wrap it.

Two important things for hashed passwords:

1. duck-media only supports sha-512 hashed passwords, so ensure that the password string always starts with `$6$`.
2. Digest authentication does not function properly with hashed passwords.

### Hide Paths

duck-media supports hiding paths from directory listings via option `--hidden <glob>,...`.

```
duck-media --hidden .git,.DS_Store,tmp
```

> The glob used in --hidden only matches file and directory names, not paths. So `--hidden dir1/file` is invalid.

```sh
duck-media --hidden '.*'                          # hidden dotfiles
duck-media --hidden '*/'                          # hidden all folders
duck-media --hidden '*.log,*.lock'                # hidden by exts
duck-media --hidden '*.log' --hidden '*.lock'
```

### Log Format

duck-media supports customize http log format with option `--log-format`.

The log format can use following variables.

| variable     | description                                                               |
| ------------ | ------------------------------------------------------------------------- |
| $remote_addr | client address                                                            |
| $remote_user | user name supplied with authentication                                    |
| $request     | full original request line                                                |
| $status      | response status                                                           |
| $http_       | arbitrary request header field. examples: $http_user_agent, $http_referer |

The default log format is `'$time_iso8601 $log_level - $remote_addr "$request" $status`.

```
2022-08-06T06:59:31+08:00 INFO - 127.0.0.1 "GET /" 200
```

A json log format is also supported.

```
duck-media --log-format '{"time":"$time_local","addr":"$remote_addr","uri":"$request_uri", "method":"$request_method","status":$status}'

{"time":"2022-08-06T06:59:31+08:00","addr":"127.0.0.1","uri":"/", "method":"GET","status":200}
```

Disable http log

```
duck-media --log-format=''
```

Log user-agent

```
duck-media --log-format '$remote_addr "$request" $status $http_user_agent'
```

```
2022-08-06T06:53:55+08:00 INFO - 127.0.0.1 "GET /" 200 Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/104.0.0.0 Safari/537.36
```

Log remote-user

```
duck-media --log-format '$remote_addr $remote_user "$request" $status' -a /@admin:admin -a /folder1@user1:pass1
```

```
2022-08-06T07:04:37+08:00 INFO - 127.0.0.1 admin "GET /" 200
```

## Environment variables

All options can be set using environment variables prefixed with `DUCK_MEDIA_`.

```
[serve-path]                DUCK_MEDIA_SERVE_PATH="."
    --config <file>         DUCK_MEDIA_CONFIG=config.yaml
-b, --bind <addrs>          DUCK_MEDIA_BIND=0.0.0.0
-p, --port <port>           DUCK_MEDIA_PORT=5000
    --path-prefix <path>    DUCK_MEDIA_PATH_PREFIX=/duck-media
    --hidden <value>        DUCK_MEDIA_HIDDEN=tmp,*.log,*.lock
-a, --auth <rules>          DUCK_MEDIA_AUTH="admin:admin@/:rw|@/"
-A, --allow-all             DUCK_MEDIA_ALLOW_ALL=true
    --allow-upload          DUCK_MEDIA_ALLOW_UPLOAD=true
    --allow-delete          DUCK_MEDIA_ALLOW_DELETE=true
    --allow-search          DUCK_MEDIA_ALLOW_SEARCH=true
    --allow-symlink         DUCK_MEDIA_ALLOW_SYMLINK=true
    --allow-archive         DUCK_MEDIA_ALLOW_ARCHIVE=true
    --allow-hash            DUCK_MEDIA_ALLOW_HASH=true
    --enable-cors           DUCK_MEDIA_ENABLE_CORS=true
    --render-index          DUCK_MEDIA_RENDER_INDEX=true
    --render-try-index      DUCK_MEDIA_RENDER_TRY_INDEX=true
    --render-spa            DUCK_MEDIA_RENDER_SPA=true
    --assets <path>         DUCK_MEDIA_ASSETS=./assets
    --log-format <format>   DUCK_MEDIA_LOG_FORMAT=""
    --log-file <file>       DUCK_MEDIA_LOG_FILE=./duck-media.log
    --compress <compress>   DUCK_MEDIA_COMPRESS=low
    --tls-cert <path>       DUCK_MEDIA_TLS_CERT=cert.pem
    --tls-key <path>        DUCK_MEDIA_TLS_KEY=key.pem
    --allow-media           DUCK_MEDIA_ALLOW_MEDIA=true
    --media-profile <id>    DUCK_MEDIA_MEDIA_PROFILE=lg-safe
    --media-profile-file    DUCK_MEDIA_MEDIA_PROFILE_FILE=profile.yaml
    --media-crf <n>         DUCK_MEDIA_MEDIA_CRF=18
    --media-concurrency <n> DUCK_MEDIA_MEDIA_CONCURRENCY=1
    --data-dir <path>       DUCK_MEDIA_DATA_DIR=~/.local/share/duck-media
    --tools-dir <path>      DUCK_MEDIA_TOOLS_DIR=~/.local/share/duck-media/tools
    --ffmpeg-path <path>    DUCK_MEDIA_FFMPEG_PATH=/usr/bin/ffmpeg
    --ffprobe-path <path>   DUCK_MEDIA_FFPROBE_PATH=/usr/bin/ffprobe
    --mkvmerge-path <path>  DUCK_MEDIA_MKVMERGE_PATH=/usr/bin/mkvmerge
    --no-install-tools      DUCK_MEDIA_NO_INSTALL_TOOLS=true
    --subtitle-languages    DUCK_MEDIA_SUBTITLE_LANGUAGES=vi,en
    --opensubtitles-api-key DUCK_MEDIA_OPENSUBTITLES_API_KEY=…
    --opensubtitles-username DUCK_MEDIA_OPENSUBTITLES_USERNAME=user
    --opensubtitles-password DUCK_MEDIA_OPENSUBTITLES_PASSWORD=pass
```

## Configuration File

You can specify and use the configuration file by selecting the option `--config <path-to-config.yaml>`.

The following are the configuration items:

```yaml
serve-path: "."
bind: 0.0.0.0
port: 5000
path-prefix: /duck-media
hidden:
  - tmp
  - "*.log"
  - "*.lock"
auth:
  - admin:admin@/:rw
  - user:pass@/src:rw,/share
  - "@/" # According to the YAML spec, quoting is required.
allow-all: false
allow-upload: true
allow-delete: true
allow-search: true
allow-symlink: true
allow-archive: true
allow-hash: true
enable-cors: true
render-index: true
render-try-index: true
render-spa: true
assets: ./assets/
log-format: '$remote_addr "$request" $status $http_user_agent'
log-file: ./duck-media.log
compress: low
tls-cert: tests/data/cert.pem
tls-key: tests/data/key_pkcs1.pem
allow-media: true
media-profile: lg-safe
media-crf: 18
media-concurrency: 1
subtitle-languages: "vi,en"
# data-dir: ~/.local/share/duck-media
# tools-dir: ~/.local/share/duck-media/tools
# opensubtitles-api-key: "" # prefer DUCK_MEDIA_OPENSUBTITLES_API_KEY env instead
```

### Customize UI

duck-media allows users to customize the UI with your own assets.

```
duck-media --assets my-assets-dir/
```

> If you only need to make slight adjustments to the current UI, you copy duck-media's [assets](https://github.com/vanduc1102/duck-media/tree/main/assets) directory and modify it accordingly. The current UI doesn't use any frameworks, just plain HTML/JS/CSS. As long as you have some basic knowledge of web development, it shouldn't be difficult to modify.

Your assets folder must contains a `index.html` file.

`index.html` can use the following placeholder variables to retrieve internal data.

- `__INDEX_DATA__`: directory listing data
- `__ASSETS_PREFIX__`: assets url prefix
- `__PATH_PREFIX__`: path prefix

> A customized 404.html page is also supported.

Here are some Third-party customize UI project:

- https://github.com/TransparentLC/dufs-material-assets
- https://github.com/cercky/dufs_web
- https://github.com/52funny/dufs-tabler-web
- https://github.com/mikigo/dufs-shadcn-assets

</details>

## Development

Install Rust components and run all local quality checks:

```sh
rustup component add rustfmt clippy
scripts/check.sh
```

`scripts/check.sh` runs:

- `cargo fmt --all --check`
- `cargo clippy --locked --all --all-targets --all-features -- -D warnings`
- `cargo test --locked --all --all-features`

Formatting and lint configuration lives in `rustfmt.toml`, `clippy.toml`, `.editorconfig`, and the `[lints]` section of `Cargo.toml`. CI runs the same checks on Linux. duck-media supports Linux only.

## License

Copyright (c) 2022-2024 duck-media-developers.

duck-media is made available under the terms of either the MIT License or the Apache License 2.0, at your option.

See the LICENSE-APACHE and LICENSE-MIT files for license details.
