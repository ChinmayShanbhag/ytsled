# syntax=docker/dockerfile:1
FROM rust:1.100.1-slim-trixie AS build
ARG TARGETARCH
WORKDIR /src
RUN apt-get update && apt-get install -y --no-install-recommends gcc libc6-dev \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked --bin ytsled \
    && install -Ds target/release/ytsled "/$TARGETARCH/ytsled"

FROM debian:trixie-slim
ARG TARGETARCH
LABEL org.opencontainers.image.source="https://github.com/ChinmayShanbhag/ytsled" \
      io.modelcontextprotocol.server.name="io.github.ChinmayShanbhag/ytsled"
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates ffmpeg python3 \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -o 10001 -g 10001 /data
ADD --chmod=755 --checksum=sha256:72dc239eb5d7706361f166198753981d5353ef2d44672d0a5034a57ce595b26d \
    https://github.com/yt-dlp/yt-dlp/releases/download/2026.12.06/yt-dlp /usr/local/bin/yt-dlp
COPY --chmod=755 --from=build /${TARGETARCH}/ytsled /usr/local/bin/ytsled
COPY LICENSE /usr/share/doc/ytsled/LICENSE

ENV HOME=/data
WORKDIR /data
VOLUME ["/data"]
USER 10001:10001
ENTRYPOINT ["ytsled"]
CMD ["--help"]
