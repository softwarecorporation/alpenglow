#!/bin/sh
# Link against the same Debian glibc as install-graphics-libs.sh. A host build
# on Ubuntu 26.04 requires GLIBC_2.43, which the live image does not provide.
set -eu

ROOT_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
OUT_DIR="${1:?output directory required}"
mkdir -p "${OUT_DIR}"
OUT_DIR="$(CDPATH='' cd -- "${OUT_DIR}" && pwd)"

docker run --rm --platform linux/amd64 -v "${ROOT_DIR}:/src:ro" -v "${OUT_DIR}:/out" \
  -w /src rust:latest sh -ec '
    apt-get update -qq
    apt-get install -y -qq libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev \
      libfontconfig1-dev libfreetype6-dev libxcb1-dev pkg-config
    cargo build --release --locked --target-dir /build -p alpenglow-installer \
      --features gui --bin alpenglow-install-gui
    install -m 755 /build/release/alpenglow-install-gui /out/alpenglow-install-gui
  '
