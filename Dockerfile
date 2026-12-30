# syntax=docker/dockerfile:1
FROM rust:1.90-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock* ./
COPY src ./src
COPY tests ./tests
RUN cargo build --release

FROM debian:bookworm-slim
RUN sed -i 's/^Components: main$/Components: main contrib non-free non-free-firmware/' /etc/apt/sources.list.d/debian.sources \
    && apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        p7zip-full \
        unrar \
        imagemagick \
        webp \
        libheif1 \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 1000 comiceater \
    && useradd --system --uid 1000 --gid comiceater --home-dir /home/comiceater --create-home --shell /usr/sbin/nologin comiceater

COPY --from=build /src/target/release/comiceater /usr/local/bin/comiceater

USER 1000:1000
WORKDIR /home/comiceater

ENTRYPOINT ["/usr/local/bin/comiceater"]
CMD ["--help"]
