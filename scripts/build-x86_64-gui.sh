#!/bin/sh
# Match build-cage.sh's Alpine runtime. Wayland and Vulkan need dynamic musl for dlopen.
set -eu

ROOT_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
OUT_DIR="${1:?output directory required}"
mkdir -p "${OUT_DIR}"
OUT_DIR="$(CDPATH='' cd -- "${OUT_DIR}" && pwd)"

docker run --rm --platform linux/amd64 -v "${ROOT_DIR}:/src:ro" -v "${OUT_DIR}:/out" \
  -e CARGO_BUILD_JOBS -w /src rust:alpine3.23 sh -ec '
    apk add --no-cache build-base wayland-dev libxkbcommon-dev libxkbcommon-x11 \
      fontconfig-dev freetype-dev libxcb-dev libxau-dev libxdmcp-dev pkgconf
    export RUSTFLAGS="-C target-feature=-crt-static"
    cargo build --release --locked --target-dir /build -p alpenglow-installer \
      --features gui --bin alpenglow-install-gui
    install -m 755 /build/release/alpenglow-install-gui /out/alpenglow-install-gui
  '
