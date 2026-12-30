#!/bin/sh
set -eu

ROOT_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
BUILDER="${ROOT_DIR}/scripts/build-aarch64-desktop.sh"

extract() {
  awk -v target="$1" '
    index($0, "cat > \"${ROOTFS}/" target "\" <<\047EOF\047") { found=1; next }
    found && $0 == "EOF" { exit }
    found { print }
  ' "${BUILDER}"
}

fail() { echo "FAIL: $*" >&2; exit 1; }
grep -Eq 'PACKAGES="[^"]* eudev ' "${BUILDER}" || fail 'eudev package missing'
grep -Eq 'PACKAGES="[^"]* eudev-hwids ' "${BUILDER}" || fail 'eudev hardware database missing'
init="$(extract init)"
printf '%s\n' "${init}" | awk '
  /mount -t devtmpfs/ { dev=NR }
  /mkdir -p \/dev\/pts/ { pts=NR }
  /mount -t devpts/ { mountpts=NR }
  /mkdir -p \/dev\/shm/ { shm=NR }
  /mount -t tmpfs .*\/dev\/shm/ { mountshm=NR }
  END { exit !(dev && dev < pts && pts < mountpts && dev < shm && shm < mountshm) }
' || fail 'devpts or shared memory setup missing or ordered incorrectly'
root=$(mktemp -d)
trap 'rm -rf "${root}"' EXIT INT TERM
units="${root}/etc/dinit.d"
mkdir -p "${units}/boot.d" "${root}/usr/local/bin"
extract etc/dinit.d/boot > "${units}/boot"
sh "${ROOT_DIR}/scripts/lib/desktop-services.sh" "${root}"
grep -qx 'command = /sbin/udevd' "${units}/udevd" || fail 'udevd is not supervised in foreground'
grep -qx 'depends-on = udevd' "${units}/udev-coldplug" || fail 'coldplug does not depend on udevd'
grep -qx 'depends-on = udev-coldplug' "${units}/desktop" || fail 'desktop does not wait for coldplug'
grep -q 'udevadm trigger' "${root}/usr/local/bin/udev-coldplug" || fail 'coldplug trigger missing'
grep -q 'udevadm settle' "${root}/usr/local/bin/udev-coldplug" || fail 'coldplug settle missing'
if grep -q 'live-installer' "${units}/desktop"; then fail 'installed desktop starts the installer'; fi
for bin in usr/bin/cage usr/bin/seatd sbin/udevd bin/udevadm; do
  mkdir -p "${root}/${bin%/*}"
  printf '#!/bin/sh\n' > "${root}/${bin}"
  chmod 755 "${root}/${bin}"
done
ln -s /bin/udevadm "${root}/sbin/udevadm"
sh "${ROOT_DIR}/scripts/stage-live-installer.sh" "${root}" "$0" "${root}/usr/bin/cage" "${root}/usr/bin/cage"
grep -qx 'depends-on = live-installer' "${units}/desktop" || fail 'desktop can start without an image'
if grep -q mount-filesystems "${units}/live-installer"; then fail 'ARM desktop has no mount unit'; fi
grep -qx 'exec /usr/bin/cage -- /usr/bin/alpenglow-install-gui /run/alpenglow/alpenglow.img.zst' \
  "${root}/usr/local/bin/start-desktop" || fail 'expected only the installer image, no preset destination'
echo 'aarch64 desktop boot contract: OK'
