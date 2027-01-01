# syntax=docker/dockerfile:1
FROM rust:1.90-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/src/target cargo build --release --locked && cp target/release/comiceater /comiceater

FROM debian:bookworm-slim AS runtime
ENV LANG=C.UTF-8 LC_ALL=C.UTF-8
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

COPY --from=build /comiceater /usr/local/bin/comiceater

USER 1000:1000
WORKDIR /home/comiceater

ENTRYPOINT ["/usr/local/bin/comiceater"]
CMD ["--help"]

# Opt-in Linux x86-64 image with the original neural upscaler and its models.
FROM runtime AS waifu2x
USER root
ADD --checksum=sha256:848e0fba55657d34da90b775b8139e9806dc754798b029f95e106ba8850a731f https://github.com/nihui/waifu2x-ncnn-vulkan/releases/download/20250915/waifu2x-ncnn-vulkan-20250915-linux.zip /opt/waifu2x.zip
RUN apt-get update && apt-get install -y --no-install-recommends libvulkan1 mesa-vulkan-drivers \
    && rm -rf /var/lib/apt/lists/* \
    && 7z x -o/opt /opt/waifu2x.zip && rm /opt/waifu2x.zip \
    && mv /opt/waifu2x-ncnn-vulkan-20250915-linux /opt/waifu2x \
    && chmod -R a+rX /opt/waifu2x && chmod 755 /opt/waifu2x/waifu2x-ncnn-vulkan
ENV CE_WAIFU2X=/opt/waifu2x/waifu2x-ncnn-vulkan
USER 1000:1000

FROM runtime AS standard
