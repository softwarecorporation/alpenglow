#!/bin/sh
# Fetch cage (Wayland kiosk compositor), iwd, greetd + musl runtime deps
# from Alpine packages. Output: $OUT_DIR/cage/
set -eu

OUT_DIR="${1:-/build/out}"
GRAPHICS_BACKEND="${GRAPHICS_BACKEND:-software}"
case "$GRAPHICS_BACKEND" in
  software) alpine=3.23 ;;
  hardware) alpine=3.24 ;; # First Alpine release with the virtio Vulkan driver.
  *) echo 'GRAPHICS_BACKEND must be software or hardware' >&2; exit 1 ;;
esac
[ -d "${OUT_DIR}" ] || mkdir -p "${OUT_DIR}"
OUT_DIR="$(CDPATH='' cd -- "${OUT_DIR}" && pwd)"
# Never validate against a previous build or publish a partial payload.
rm -rf "${OUT_DIR}/cage"
stage="$(mktemp -d "${OUT_DIR}/.cage.XXXXXXXX")"
trap 'rm -rf "$stage"' EXIT

echo "→ Fetching cage, iwd, greetd + musl deps from Alpine $alpine ($GRAPHICS_BACKEND)..."

docker run --rm -i --platform linux/amd64 -e "GRAPHICS_BACKEND=$GRAPHICS_BACKEND" \
  -v "${stage}:/out" "alpine:$alpine" sh -eu <<'ALPINE'
  if [ "$GRAPHICS_BACKEND" = software ]; then
    set -- mesa-vulkan-swrast
  else
    set -- mesa-vulkan-intel mesa-vulkan-nouveau mesa-vulkan-virtio
  fi
  apk add --no-cache cage seatd eudev eudev-hwids libinput-udev libinput-libs \
    xkeyboard-config font-dejavu fontconfig iwd dbus greetd greetd-agreety \
    vulkan-loader mesa-dri-gallium mesa-gbm mesa-egl mesa-gl mesa-gles \
    wayland-libs-client wayland-libs-cursor wayland-libs-egl libxkbcommon-x11 \
    linux-pam pam-rundir "$@" >/dev/null

  # Let the caller remove the staging tree even if validation fails.
  owner=$(stat -c '%u:%g' /out)
  trap 'chown -R "$owner" /out 2>/dev/null || true' EXIT

  # Copy binaries. Alpine installs greetd in sbin; dinit uses /usr/bin/greetd.
  mkdir -p /out/bin /out/sbin /out/usr/bin /out/usr/libexec /out/usr/share/X11 /out/usr/lib /out/etc
  cp /usr/bin/cage /usr/bin/seatd /usr/bin/iwctl /usr/bin/dbus-daemon \
    /usr/bin/dbus-uuidgen /usr/sbin/greetd /usr/bin/agreety /out/usr/bin/
  cp /usr/libexec/iwd /out/usr/libexec/
  cp /sbin/udevd /usr/sbin/unix_chkpwd /out/sbin/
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
  cp /etc/pam.d/greetd /usr/lib/pam.d/base-* /out/etc/pam.d/
  cp /etc/environment /out/etc/
  cp /etc/security/pam_env.conf /etc/security/limits.conf /out/etc/security/
  cp /usr/lib/security/pam_unix.so /usr/lib/security/pam_nologin.so \
    /usr/lib/security/pam_env.so /usr/lib/security/pam_limits.so \
    /usr/lib/security/pam_rundir.so /out/usr/lib/security/

  set -- /out/usr/bin/* /out/usr/libexec/iwd /out/sbin/* /out/usr/lib/security/*.so
  for helper in /out/usr/lib/udev/*; do
    if [ -f "$helper" ] && [ -x "$helper" ]; then set -- "$@" "$helper"; fi
  done

  # Alpenglowed and the GUI dlopen these outside cage's ELF dependency tree.
  for lib in libvulkan.so.1 libEGL.so.1 libGLESv2.so.2 libGL.so.1 libgbm.so.1 libdrm.so.2 \
    libwayland-client.so.0 libwayland-server.so.0 libwayland-cursor.so.0 libwayland-egl.so.1 \
    libxkbcommon.so.0 libxkbcommon-x11.so.0 libfontconfig.so.1; do
    cp -L "/usr/lib/$lib" /out/usr/lib/
    set -- "$@" "/out/usr/lib/$lib"
  done

  # Copy DRI drivers, retaining Alpine's relative links to the shared shim.
  mkdir -p /out/usr/lib/dri /out/usr/lib/gbm /out/usr/share/vulkan/icd.d
  cp /usr/lib/dri/libdril_dri.so /out/usr/lib/dri/
  if [ "$GRAPHICS_BACKEND" = software ]; then
    drivers='swrast kms_swrast'
  else
    drivers='crocus i915 iris nouveau virtio_gpu vmwgfx zink'
  fi
  for driver in $drivers; do
    cp -P "/usr/lib/dri/${driver}_dri.so" /out/usr/lib/dri/
  done
  # Copy the GBM backend, which pulls in Gallium and LLVM on Alpine 3.23.
  cp /usr/lib/gbm/dri_gbm.so /out/usr/lib/gbm/
  set -- "$@" /out/usr/lib/dri/*.so /out/usr/lib/gbm/dri_gbm.so

  # Keep only selected ICDs and validate the exact library named by each JSON.
  for json in /usr/share/vulkan/icd.d/*.json; do
    name=${json##*/}
    case "$GRAPHICS_BACKEND:$name" in
      software:lvp_icd*.json) name=lvp_icd.json ;;
      hardware:intel*_icd*.json|hardware:nouveau_icd*.json|hardware:virtio*_icd*.json) ;;
      *) continue ;;
    esac
    lib=$(awk -F '"' '$2 == "library_path" {print $4}' "$json")
    case "$lib" in /usr/lib/libvulkan_*.so) ;; *) echo "Invalid ICD: $json" >&2; exit 1 ;; esac
    cp "$json" "/out/usr/share/vulkan/icd.d/$name"
    cp -L "$lib" "/out$lib"
    set -- "$@" "/out$lib"
  done
  if [ "$GRAPHICS_BACKEND" = software ]; then
    test -f /out/usr/lib/libvulkan_lvp.so
  else
    for driver in intel nouveau virtio; do test -f "/out/usr/lib/libvulkan_$driver.so"; done
  fi

  # Copy musl dynamic linker before the appliance usrmerge (/lib -> usr/lib).
  loader=/lib/ld-musl-x86_64.so.1
  mkdir -p /out/lib
  cp -L "$loader" /out/lib/
  ln -s "${loader##*/}" /out/lib/libc.musl-x86_64.so.1

  # Copy all runtime shared libs into /usr/lib.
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
