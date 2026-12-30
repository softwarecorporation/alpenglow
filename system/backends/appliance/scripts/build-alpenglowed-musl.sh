#!/bin/sh
# Build alpenglowed and the optional greeter against Cage's Alpine runtime.
# GPUI uses dlopen() for Wayland/Vulkan libs, which requires dynamic linking.
#
# Usage: build-alpenglowed-musl.sh <out-dir> [path-to-alpenglowed-repo] [potato|desktop|compositor]
# Output: $OUT_DIR/alpenglowed-musl/usr/bin/alpenglowed
# potato writes alpenglowed-lite (--no-default-features). desktop is cargo --release (full, no compositor).
# compositor is experimental only and is not the image path.
set -eu

OUT_DIR="${1:-/build/out}"
[ -d "${OUT_DIR}" ] || mkdir -p "${OUT_DIR}"
OUT_DIR="$(CDPATH='' cd -- "${OUT_DIR}" && pwd)"
ALPENGLOWED_SRC="${2:-}"
SKU="${3:-${ALPENGLOW_SKU:-desktop}}"
case "${SKU}" in
  potato|potatoes|desktop|compositor) ;;
  *) SKU=desktop ;;
esac

# Auto-detect alpenglowed source
if [ -z "${ALPENGLOWED_SRC}" ]; then
  SCRIPT_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)"
  ROOT_DIR="$(CDPATH='' cd -- "${SCRIPT_DIR}/../../.." && pwd)"
  for candidate in \
    "${ROOT_DIR}/../alpenglowed" \
    "${ROOT_DIR}/../../alpenglowed"; do
    [ -d "${candidate}/src" ] && { ALPENGLOWED_SRC="${candidate}"; break; }
  done
fi

if [ -z "${ALPENGLOWED_SRC}" ] || [ ! -d "${ALPENGLOWED_SRC}/src" ]; then
  echo "ERROR: alpenglowed source not found. Pass path as 2nd arg." >&2
  exit 1
fi

ALPENGLOWED_SRC="$(CDPATH='' cd -- "${ALPENGLOWED_SRC}" && pwd)"
rm -rf "${OUT_DIR}/alpenglowed-musl"
mkdir -p "${OUT_DIR}/alpenglowed-musl"

echo "→ Building alpenglowed (dynamic musl, ${SKU})..."

# The source may be somebody else's active checkout. Mount it read-only, then
# build from a container-local copy: sed, Cargo.lock and target must never leak
# back into the source tree. Do not copy host build artifacts or Git metadata.

docker run --rm --platform linux/amd64 -e ALPENGLOW_SKU="${SKU}" \
  -e ALPENGLOW_DESKTOP_FULL="${ALPENGLOW_DESKTOP_FULL:-1}" \
  -v "${ALPENGLOWED_SRC}:/src/alpenglowed:ro" -v "${OUT_DIR}/alpenglowed-musl:/out" rust:alpine3.23 sh -c '
  set -e
  apk add --no-cache build-base pkgconf linux-headers wayland-dev libxkbcommon-dev libxkbcommon-x11 fontconfig-dev freetype-dev perl tar >/dev/null
  export RUSTFLAGS="-C target-feature=-crt-static"

  mkdir -p /build/alpenglowed
  tar -C /src/alpenglowed --exclude=.git --exclude=target -cf /tmp/alpenglowed-src.tar .
  tar -C /build/alpenglowed -xf /tmp/alpenglowed-src.tar
  rm /tmp/alpenglowed-src.tar
  cd /build/alpenglowed
  sed -i "s#crepuscularity-core = { path = \"../crepuscularity/crates/crepuscularity-core\" }#crepuscularity-core = \"0.4.18\"#" Cargo.toml
  sed -i "s#crepuscularity-gpui = { path = \"../crepuscularity/crates/crepuscularity-gpui\", features = \\[\"wayland\"\\] }#crepuscularity-gpui = { version = \"0.5.0\", features = [\"wayland\"] }#g" Cargo.toml
  sed -i "s#crepuscularity-web = { path = \"../crepuscularity/crates/crepuscularity-web\" }#crepuscularity-web = \"0.4.11\"#" Cargo.toml
  sed -i "s#crepuscularity-gpui = { path = \"../../crepuscularity/crates/crepuscularity-gpui\", features = \\[\"wayland\"\\] }#crepuscularity-gpui = { version = \"0.5.0\", features = [\"wayland\"] }#" alpenglow-greeter/Cargo.toml
  # The host must be able to remove even a partially built tree on the next run.
  owner=$(stat -c "%u:%g" "/out")
  trap "chown -R $owner /out" EXIT
  mkdir -p /out/usr/bin
  case "${ALPENGLOW_SKU}" in
    potato|potatoes)
      cargo build --release --no-default-features
      ln -s alpenglowed /out/usr/bin/alpenglowed-lite
      ;;
    compositor)
      cargo build --release --features compositor
      ;;
    *)
      cargo build --release
      ;;
  esac
  install -m 755 target/release/alpenglowed /out/usr/bin/
  if [ "$ALPENGLOW_DESKTOP_FULL" = 1 ]; then
    cargo build --release -p alpenglow-greeter
    install -m 755 target/release/alpenglow-greeter /out/usr/bin/
  fi
'
