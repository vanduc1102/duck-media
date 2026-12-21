# Linux Installation Guide

Duck-fs can be installed on Linux either from a prebuilt GitHub release binary or by compiling directly from the public GitHub repository.

## Check your architecture

```sh
uname -m
```

Prebuilt targets:

| `uname -m`          | Release target                   |
| ------------------- | -------------------------------- |
| `aarch64` / `arm64` | `aarch64-unknown-linux-musl`     |
| `armv7l` / `armv7*` | `armv7-unknown-linux-musleabihf` |
| `armv6l` / `armv6*` | `arm-unknown-linux-musleabihf`   |
| `x86_64` / `amd64`  | `x86_64-unknown-linux-musl`      |

ARM64 (`aarch64`) is verified for this project.

## Option 1: Download the prebuilt binary from GitHub

Prebuilt binaries are attached to GitHub Releases by the release workflow.

### Automated installer

The installer detects your Linux architecture, downloads the latest release, and installs it to `/usr/local/bin`:

```sh
curl -fsSL https://raw.githubusercontent.com/vanduc1102/duck-media/main/scripts/install-linux.sh | sudo bash
```

Install a specific release or directory:

```sh
curl -fsSL https://raw.githubusercontent.com/vanduc1102/duck-media/main/scripts/install-linux.sh \
  | sudo bash -s -- --version v1.0.3
```

```sh
curl -fsSL https://raw.githubusercontent.com/vanduc1102/duck-media/main/scripts/install-linux.sh \
  | bash -s -- --dir "$HOME/.local/bin"
```

Or download and inspect the script first:

```sh
curl -fsSL -o install-linux.sh \
  https://raw.githubusercontent.com/vanduc1102/duck-media/main/scripts/install-linux.sh
chmod +x install-linux.sh
./install-linux.sh
```

### Manual download

Choose the target matching your architecture. This example is for ARM64:

```sh
VERSION=v1.0.3
TARGET=aarch64-unknown-linux-musl

curl -fLO "https://github.com/vanduc1102/duck-media/releases/download/${VERSION}/duck-media-${VERSION}-${TARGET}.tar.gz"
tar -xzf "duck-media-${VERSION}-${TARGET}.tar.gz"
sudo install -m 0755 duck-media /usr/local/bin/duck-media
duck-media --version
```

The release assets are named:

```text
duck-media-<version>-<target>.tar.gz
```

> If no release has been published yet, the release download will fail. Use Option 2 below, or as a maintainer publish a version tag to trigger the GitHub release workflow:
>
> ```sh
> git tag v1.0.3
> git push origin v1.0.3
> ```

## Option 2: Build and install directly from GitHub

This works without a published crate or release binary. The server needs Rust and a C compiler (used by the TLS dependency).

### Debian / Ubuntu

```sh
sudo apt update
sudo apt install -y build-essential git curl

# Optional: faster background copy/move with progress
sudo apt install -y rsync

curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"

cargo install \
  --git https://github.com/vanduc1102/duck-media \
  --locked \
  --force

export PATH="$HOME/.cargo/bin:$PATH"
duck-media --version
```

### Alpine Linux

```sh
sudo apk add --no-cache build-base git cargo rust
cargo install \
  --git https://github.com/vanduc1102/duck-media \
  --locked \
  --force
```

### Build from a downloaded source archive

If `git` is unavailable on the server:

```sh
curl -fL https://github.com/vanduc1102/duck-media/archive/refs/heads/main.tar.gz | tar -xz
cd duck-media-main
cargo install --path . --locked --force
```

## Verify and run

```sh
duck-media --version
duck-media -A -b 0.0.0.0 -p 8083 /path/to/share
```

Add `~/.cargo/bin` to your shell profile if `duck-media` is not found after a fresh login:

```sh
echo 'export PATH="$HOME/.cargo/bin:$PATH"' >> ~/.bashrc
source ~/.bashrc
```

## Run as a daemon (systemd)

On a Linux server with systemd, run duck-media as a dedicated unprivileged service so it starts at boot and restarts automatically after failures.

### 1. Create the service user and data directory

```sh
sudo useradd --system --user-group --no-create-home --shell /usr/sbin/nologin duck-media
sudo mkdir -p /etc/duck-media /srv/duck-media /opt/duck-media /var/lib/duck-media
sudo chown duck-media:duck-media /srv/duck-media /opt/duck-media /var/lib/duck-media
```

Place the files you want to serve in `/srv/duck-media`, or change `serve-path` and `ReadWritePaths` below to match your own directory. `/opt/duck-media` holds the binary (so the in-app upgrade can replace it), and `/var/lib/duck-media` holds the database and downloaded media tools.

### 2. Create the configuration file

```sh
sudo tee /etc/duck-media/config.yaml >/dev/null <<'EOF'
serve-path: /srv/duck-media
bind: 0.0.0.0
port: 8083
auth:
  - "admin:change-this-password@/:rw"
allow-upload: true
allow-delete: true
allow-search: true
EOF
sudo chown root:duck-media /etc/duck-media/config.yaml
sudo chmod 0640 /etc/duck-media/config.yaml
```

Replace `change-this-password` before exposing the server. Use `-A` / `allow-all: true` only if you really want unauthenticated read-write access. See the [configuration file](../README.md#configuration-file) docs for all options.

### 3. Install the binary under /opt/duck-media

The service user must own the directory containing the binary, otherwise the
upgrade from the web UI cannot replace it (the unit below runs under
`ProtectSystem=strict`):

```sh
sudo install -m 0755 /usr/local/bin/duck-media /opt/duck-media/duck-media
sudo chown duck-media:duck-media /opt/duck-media/duck-media
sudo ln -sfn /opt/duck-media/duck-media /usr/local/bin/duck-media
```

### 4. Create the systemd service

```sh
sudo tee /etc/systemd/system/duck-media.service >/dev/null <<'EOF'
[Unit]
Description=duck-media file server
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=duck-media
Group=duck-media
WorkingDirectory=/srv/duck-media
ExecStart=/opt/duck-media/duck-media --config /etc/duck-media/config.yaml
Restart=on-failure
RestartSec=5
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
Environment=DUCK_MEDIA_DATA_DIR=/var/lib/duck-media
ReadWritePaths=/srv/duck-media /opt/duck-media /var/lib/duck-media

[Install]
WantedBy=multi-user.target
EOF
```

A copy of this unit file is also available at [`scripts/duck-media.service`](../scripts/duck-media.service). If you serve a different directory, update both `serve-path` in the config and `ReadWritePaths` in the unit file, and set `WorkingDirectory` if needed. The data dir (`DUCK_MEDIA_DATA_DIR`, default `/var/lib/duck-media` in the unit) holds the SQLite database and any downloaded media tools, so it must stay writable and persistent; `ProtectSystem=strict` makes the unit fail to write there unless it is listed in `ReadWritePaths`.

### 5. Start and enable the service

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now duck-media
sudo systemctl status duck-media
```

Check the health endpoint and follow logs:

```sh
curl http://127.0.0.1:8083/__duck-media__/health
journalctl -u duck-media -f
```

To expose the port, allow it in your firewall, for example:

```sh
sudo ufw allow 8083/tcp
# or
sudo firewall-cmd --permanent --add-port=8083/tcp && sudo firewall-cmd --reload
```

### Manage the service

```sh
sudo systemctl restart duck-media   # restart after config or binary changes
sudo systemctl stop duck-media      # stop
sudo systemctl disable duck-media   # disable at boot
```

To update the binary, reinstall it with the installer or `cargo install`, then run `sudo systemctl restart duck-media`.

### Serving a mounted shared folder

If duck-media should serve a shared folder mounted at, for example, `/mnt/shared`, update the config and unit file to use that mount point:

1. Set `serve-path: /mnt/shared` in `/etc/duck-media/config.yaml`.
2. Make sure the share is mounted at boot with `_netdev` in `/etc/fstab`. For example:

```text
# SMB/CIFS
//server/share /mnt/shared cifs credentials=/etc/duck-media/smb.credentials,uid=duck-media,gid=duck-media,file_mode=0660,dir_mode=0770,_netdev,nofail 0 0

# NFS
server:/export/share /mnt/shared nfs4 _netdev,nofail 0 0
```

Keep `/etc/duck-media/smb.credentials` owned by root with mode `0600`. Prefer mounting under `/mnt` or `/srv`; `ProtectHome=true` blocks paths under `/home`, `/root`, and `/run/user`.

3. Update the systemd unit so it waits for the mount and allows writes to that path:

```ini
[Unit]
Description=duck-media file server
After=network-online.target remote-fs.target
Wants=network-online.target remote-fs.target
RequiresMountsFor=/mnt/shared

[Service]
Type=simple
User=duck-media
Group=duck-media
WorkingDirectory=/mnt/shared
ExecStart=/opt/duck-media/duck-media --config /etc/duck-media/config.yaml
Restart=on-failure
RestartSec=5
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/mnt/shared /opt/duck-media /var/lib/duck-media
# Optional: grant access through a local supplementary group.
# SupplementaryGroups=shared

[Install]
WantedBy=multi-user.target
```

`ReadWritePaths` must contain the actual share mount point; under `ProtectSystem=strict`, duck-media cannot write anywhere else. If the share should be read-only, use `ReadOnlyPaths=/mnt/shared` instead and disable uploads/deletes in the config.

4. Grant the `duck-media` user access to the share. On a local filesystem or SMB/CIFS mount this can be done with the `uid=`/`gid=` mount options above. For a group-based share, add the service user to the group and make sure the share is readable/writable by that group:

```sh
sudo usermod -aG shared duck-media
sudo chgrp shared /mnt/shared
sudo chmod 2775 /mnt/shared
```

For NFS, UID/GID mapping must also allow `duck-media` to access the exported files (matching UID/GID or server-side identity mapping).

5. Verify the mount before starting the service, then restart it:

```sh
findmnt /mnt/shared
sudo systemctl daemon-reload
sudo systemctl restart duck-media
```

`RequiresMountsFor=/mnt/shared` makes systemd wait for the mount and bind the service to it, avoiding the service serving an empty directory before the network share is mounted.

## Upgrade

Upgrade from any of these paths, then restart the server:

### From the command line

```sh
duck-media --upgrade     # downloads the latest release and replaces the binary
```

Prints the old and new versions and exits. Requires write access to the binary's
directory (it falls back to passwordless `sudo -n` or `pkexec`).

### From the web UI

Open the **About** modal (info icon in the topbar) and click **Upgrade to vX.Y.Z**.
This downloads the latest platform release, replaces the binary on disk, and asks
you to restart duck-media. The upgrade endpoint requires an authenticated
**read-write** account (your `admin@/:rw` user, or `-A` / `allow-all: true`).

For this to work under systemd, the service user must be able to replace the
running binary — see [Enable upgrades from the web UI](#enable-upgrades-from-the-web-ui-systemd)
below. Docker containers cannot use this path (no `tar` in the image, and the
container filesystem is replaced on recreation) — pull a newer image instead.

### Binary installer (verified download)

```sh
curl -fsSL https://raw.githubusercontent.com/vanduc1102/duck-media/main/scripts/install-linux.sh | sudo bash
```

The installer prints the version being replaced, verifies the release archive
against the published SHA-256 checksum, and installs the new binary. Re-run it
any time to upgrade or reinstall.

After any binary upgrade, restart the service so the new version runs:

```sh
sudo systemctl restart duck-media   # systemd
# or: docker stop duck-media && docker start duck-media
```

### Docker

```sh
docker pull vanduc1102/duck-media:latest
docker rm -f duck-media
docker run -d --name duck-media -p 5000:5000 \
  -v /srv/media:/data vanduc1102/duck-media:latest /data -A --allow-media
```

### Check the version

```sh
duck-media --version
curl -s http://127.0.0.1:5000/__duck-media__/version | head -c 200
```

### Cargo

```sh
cargo install \
  --git https://github.com/vanduc1102/duck-media \
  --locked \
  --force
```

### Enable upgrades from the web UI (systemd)

The quick-start above is already upgrade-ready: the binary lives in
`/opt/duck-media`, owned by the service user, and the unit lists it in
`ReadWritePaths`, so the About-modal upgrade can replace it (the running
process keeps the old version until restarted).

If you installed earlier with the binary in `/usr/local/bin`, migrate it:

```sh
sudo systemctl stop duck-media
sudo mkdir -p /opt/duck-media
sudo chown duck-media:duck-media /opt/duck-media
sudo install -m 0755 /usr/local/bin/duck-media /opt/duck-media/duck-media
sudo chown duck-media:duck-media /opt/duck-media/duck-media
sudo ln -sfn /opt/duck-media/duck-media /usr/local/bin/duck-media
```

Update the unit (`sudo systemctl edit --force duck-media` or edit
`/etc/systemd/system/duck-media.service`):

```ini
[Service]
ExecStart=/opt/duck-media/duck-media --config /etc/duck-media/config.yaml
ReadWritePaths=/opt/duck-media /srv/duck-media /var/lib/duck-media
```

Then reload and restart:

```sh
sudo systemctl daemon-reload
sudo systemctl restart duck-media
```

Now **About → Upgrade to vX.Y.Z** replaces `/opt/duck-media/duck-media`
(the running process keeps the old version until restarted):

```sh
sudo systemctl restart duck-media
duck-media --version                          # same as the About modal's Current version
curl -s http://127.0.0.1:8083/__duck-media__/version   # { "current_version": "..." }
```

Behind a mirror or air-gapped? Point the version check and upgrade at your own
release host with `Environment=DUCK_MEDIA_RELEASE_API_URL=https://mirror.example/…/releases/latest`
in the unit — it must serve the same GitHub-release JSON shape.

Inside a Docker container the binary upgrade is not the right path (no `tar`
in the image, and the container filesystem is replaced on recreation) —
pull a newer image tag instead, as shown under Upgrade above.
