#!/bin/sh
# Fetch cage (Wayland kiosk compositor), iwd, greetd + musl runtime deps
# from Alpine 3.21 packages. Output: $OUT_DIR/cage/
set -eu

OUT_DIR="${1:-/build/out}"
[ -d "${OUT_DIR}" ] || mkdir -p "${OUT_DIR}"
OUT_DIR="$(CDPATH='' cd -- "${OUT_DIR}" && pwd)"
# Never validate against a previous build or publish a partial payload.
rm -rf "${OUT_DIR}/cage"
stage="$(mktemp -d "${OUT_DIR}/.cage.XXXXXXXX")"
trap 'rm -rf "$stage"' EXIT

echo "→ Fetching cage, iwd, greetd + musl deps from Alpine 3.21..."

docker run --rm -i --platform linux/amd64 -e "CAGE_MESA=${CAGE_MESA:-0}" \
  -v "${stage}:/out" alpine:3.21 sh -eu <<'ALPINE'
  if [ "$CAGE_MESA" = 1 ]; then set -- mesa-dri-gallium; fi
  apk add --no-cache cage seatd eudev eudev-hwids libinput-udev libinput-libs \
    xkeyboard-config font-dejavu fontconfig iwd dbus greetd greetd-agreety \
    linux-pam pam-rundir "$@" >/dev/null

  # Let the caller remove the staging tree even if validation fails.
  owner=$(stat -c '%u:%g' /out)
  trap 'chown -R "$owner" /out 2>/dev/null || true' EXIT

  # Copy binaries. Alpine installs greetd in sbin; dinit uses /usr/bin/greetd.
  mkdir -p /out/bin /out/sbin /out/usr/bin /out/usr/libexec /out/usr/share/X11 /out/usr/lib /out/etc
  cp /usr/bin/cage /usr/bin/seatd /usr/bin/iwctl /usr/bin/dbus-daemon \
    /usr/bin/dbus-uuidgen /usr/sbin/greetd /usr/bin/agreety /out/usr/bin/
  cp /usr/libexec/iwd /out/usr/libexec/
  cp /sbin/udevd /sbin/unix_chkpwd /out/sbin/
  cp /bin/udevadm /out/bin/
  ln -s ../bin/udevadm /out/sbin/udevadm
  if [ -x /usr/bin/seatd-launch ]; then cp /usr/bin/seatd-launch /out/usr/bin/; fi
  cp -R /usr/lib/udev /out/usr/lib/
  cp -R /usr/share/X11/xkb /out/usr/share/X11/
  cp -R /usr/share/fonts /usr/share/fontconfig /usr/share/libinput /out/usr/share/
  cp -R /etc/fonts /etc/udev /out/etc/
  test -s /out/etc/udev/hwdb.bin || test -s /out/usr/lib/udev/hwdb.bin
  for conf in /out/etc/fonts/conf.d/*.conf; do test -s "$conf"; done

  # Only the system bus and iwd policy, never the builder's machine ID.
  mkdir -p /out/etc/dbus-1/system.d /out/usr/share/dbus-1/system.d /out/usr/share/dbus-1/system-services
  cp /etc/dbus-1/system.conf /out/etc/dbus-1/
  cp /usr/share/dbus-1/system.conf /out/usr/share/dbus-1/
  cp /usr/share/dbus-1/system.d/iwd-dbus.conf /out/usr/share/dbus-1/system.d/

  # greetd includes Alpine's base-* stack; PAM loads these modules at runtime.
  mkdir -p /out/etc/pam.d /out/etc/security/limits.d /out/usr/lib/security
  cp /etc/pam.d/greetd /etc/pam.d/base-auth /etc/pam.d/base-account \
    /etc/pam.d/base-password /etc/pam.d/base-session \
    /etc/pam.d/base-session-noninteractive /out/etc/pam.d/
  cp /etc/environment /out/etc/
  cp /etc/security/pam_env.conf /etc/security/limits.conf /out/etc/security/
  cp /usr/lib/security/pam_unix.so /usr/lib/security/pam_nologin.so \
    /usr/lib/security/pam_env.so /usr/lib/security/pam_limits.so \
    /usr/lib/security/pam_rundir.so /out/usr/lib/security/

  set -- /out/usr/bin/* /out/usr/libexec/iwd /out/sbin/* /out/usr/lib/security/*.so
  for helper in /out/usr/lib/udev/*; do
    if [ -f "$helper" ] && [ -x "$helper" ]; then set -- "$@" "$helper"; fi
  done

  # Copy DRI drivers
  if [ "$CAGE_MESA" = 1 ]; then
    dri=/usr/lib/xorg/modules/dri
    mkdir -p "/out$dri"
    cp -P "$dri/libdril_dri.so" "$dri/swrast_dri.so" "$dri/kms_swrast_dri.so" "/out$dri/"
    ln -s xorg/modules/dri /out/usr/lib/dri
    set -- "$@" /out/usr/lib/dri/*swrast_dri.so

    # Copy gallium pipe loaders and GBM backends when packaged separately.
    for plugin in /usr/lib/gallium-pipe/pipe_swrast.so /usr/lib/gbm/gbm_dri.so; do
      [ -f "$plugin" ] || continue
      mkdir -p "/out${plugin%/*}"
      cp -L "$plugin" "/out$plugin"
      set -- "$@" "/out$plugin"
    done
  fi

  # Copy musl dynamic linker before the appliance usrmerge (/lib -> usr/lib).
  loader=/lib/ld-musl-x86_64.so.1
  mkdir -p /out/lib
  cp -L "$loader" /out/lib/
  ln -s "${loader##*/}" /out/lib/libc.musl-x86_64.so.1

  # Copy all runtime shared libs into /usr/lib, separate from Debian's multiarch libs.
  # Use the same roots for dependency discovery and isolated validation, including
  # pam_limits.so -> libutmps -> libskarnet. Don't hide loader errors in a pipe.
  for bin in "$@"; do
    "$loader" --list "$bin"
  done > /tmp/cage.ldd
  awk -v loader="$loader" '$2 == "=>" && $3 != loader && !seen[$3]++ {print $3}' \
    /tmp/cage.ldd > /tmp/cage.libs
  while IFS= read -r dep; do cp -L "$dep" /out/usr/lib/; done < /tmp/cage.libs
  for bin in "$@"; do
    chroot /out "$loader" --list "${bin#/out}" >/dev/null
  done

  echo "  cage: $(stat -c %s /out/usr/bin/cage) bytes"
  echo "  libs: $(wc -l < /tmp/cage.libs) files"
ALPINE

chmod 755 "$stage"
mv "$stage" "${OUT_DIR}/cage"
echo "  output: ${OUT_DIR}/cage"
