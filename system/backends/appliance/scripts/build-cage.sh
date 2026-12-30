#!/bin/sh
# Fetch cage (Wayland kiosk compositor) + musl runtime deps
# from Alpine 3.21 packages. Output: $OUT_DIR/cage/
set -eu

OUT_DIR="${1:-/build/out}"
[ -d "${OUT_DIR}" ] || mkdir -p "${OUT_DIR}"
OUT_DIR="$(CDPATH='' cd -- "${OUT_DIR}" && pwd)"
mkdir -p "${OUT_DIR}/cage"

echo "→ Fetching cage + musl deps from Alpine 3.21..."

docker run --rm --platform linux/amd64 -v "${OUT_DIR}/cage:/out" alpine:3.21 sh -c '
  set -e
  apk add --no-cache cage seatd eudev eudev-hwids libinput-udev xkeyboard-config font-dejavu >/dev/null

  # Copy binaries
  mkdir -p /out/usr/bin /out/sbin /out/usr/share /out/usr/lib /out/etc
  cp /usr/bin/cage /usr/bin/seatd /out/usr/bin/
  cp -L /sbin/udevd /sbin/udevadm /out/sbin/
  cp -R /usr/lib/udev /out/usr/lib/
  cp -R /usr/share/X11 /usr/share/fonts /usr/share/libinput /out/usr/share/
  cp -R /etc/fonts /etc/udev /out/etc/
  cp /usr/bin/seatd-launch /out/usr/bin/ 2>/dev/null || true

  # Copy all runtime shared libs from /usr/lib
  copy_deps() {
    for bin in "$@"; do
      [ -e "$bin" ] || continue
      ldd "$bin" 2>/dev/null | awk "{print \$3}" | grep "^/" | while read dep; do
        cp -L "$dep" /out/usr/lib/
      done
    done
  }
  copy_deps /usr/bin/cage /usr/bin/seatd /usr/bin/seatd-launch /sbin/udevd /sbin/udevadm /usr/lib/udev/*_id

  # Copy DRI drivers
  if [ "${CAGE_MESA:-0}" = "1" ]; then
    mkdir -p /out/usr/lib/dri
    cp /usr/lib/dri/swrast_dri.so /out/usr/lib/dri/ 2>/dev/null || true
    cp /usr/lib/dri/kms_swrast_dri.so /out/usr/lib/dri/ 2>/dev/null || true
    copy_deps /usr/lib/dri/swrast_dri.so /usr/lib/dri/kms_swrast_dri.so

    # Copy gallium pipe loaders
    mkdir -p /out/usr/lib/gallium-pipe
    cp /usr/lib/gallium-pipe/pipe_swrast.so /out/usr/lib/gallium-pipe/ 2>/dev/null || true
    copy_deps /usr/lib/gallium-pipe/pipe_swrast.so

    # Copy gbm backends
    mkdir -p /out/usr/lib/gbm
    cp /usr/lib/gbm/gbm_dri.so /out/usr/lib/gbm/ 2>/dev/null || true
    copy_deps /usr/lib/gbm/gbm_dri.so
  fi

  # Copy musl dynamic linker (Alpine 3.21 is already usrmerged: /lib -> usr/lib)
  mkdir -p /out/lib
  cp /usr/lib/ld-musl-x86_64.so.1 /out/lib/ 2>/dev/null || cp /lib/ld-musl-x86_64.so.1 /out/lib/
  for bin in /usr/bin/cage /usr/bin/seatd /sbin/udevd /sbin/udevadm; do
    chroot /out /lib/ld-musl-x86_64.so.1 --list "$bin" >/dev/null
  done

  echo "  cage: $(ls -la /out/usr/bin/cage | awk "{print \$5}") bytes"
  echo "  libs: $(ls /out/usr/lib/lib*.so* 2>/dev/null | wc -l) files"
  chown -R "$(stat -c %u /out):$(stat -c %g /out)" /out 2>/dev/null || true
'

echo "  output: ${OUT_DIR}/cage"
