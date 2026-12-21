FROM --platform=linux/amd64 messense/rust-musl-cross:x86_64-musl AS amd64
COPY . .
RUN cargo install --path . --root /

FROM --platform=linux/amd64 messense/rust-musl-cross:aarch64-musl AS arm64
COPY . .
RUN cargo install --path . --root /

# Pinned static ffmpeg/ffprobe (same builds duck-media can auto-download;
# SHA-256 verified here so the image never carries an unverified binary).
FROM alpine AS ffmpeg-amd64
RUN wget -q https://johnvansickle.com/ffmpeg/releases/ffmpeg-release-amd64-static.tar.xz && \
    echo "abda8d77ce8309141f83ab8edf0596834087c52467f6badf376a6a2a4c87cf67  ffmpeg-release-amd64-static.tar.xz" | sha256sum -c - && \
    tar -xf ffmpeg-release-amd64-static.tar.xz && \
    mkdir /ffmpeg-bin && \
    cp ffmpeg-*-amd64-static/ffmpeg ffmpeg-*-amd64-static/ffprobe /ffmpeg-bin/

FROM alpine AS ffmpeg-arm64
RUN wget -q https://johnvansickle.com/ffmpeg/releases/ffmpeg-release-arm64-static.tar.xz && \
    echo "f4149bb2b0784e30e99bdda85471c9b5930d3402014e934a5098b41d0f7201b1  ffmpeg-release-arm64-static.tar.xz" | sha256sum -c - && \
    tar -xf ffmpeg-release-arm64-static.tar.xz && \
    mkdir /ffmpeg-bin && \
    cp ffmpeg-*-arm64-static/ffmpeg ffmpeg-*-arm64-static/ffprobe /ffmpeg-bin/

FROM ${TARGETARCH} AS builder
FROM ffmpeg-${TARGETARCH} AS ffmpeg-tools

FROM scratch
COPY --from=builder /bin/duck-media /bin/duck-media
COPY --from=ffmpeg-tools /ffmpeg-bin/ /usr/local/bin/
ENV PATH=/usr/local/bin
ENV DUCK_MEDIA_DATA_DIR=/data/.duck-media
STOPSIGNAL SIGINT
ENTRYPOINT ["/bin/duck-media"]
