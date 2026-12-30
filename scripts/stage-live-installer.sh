#!/bin/sh
# Run only after packing the installed disk. The live initramfs contains that
# disk's compressed image, never the other way around.
set -eu
root="${1:?live root required}"
image="${2:?disk image required}"
cli="${3:?installer required}"
gui="${4:-}"
units="${root}/etc/dinit.d"
test -f "${units}/boot" && test -s "${image}" && test -x "${cli}" || exit 1
if [ -n "${gui}" ]; then
  for exe in "${gui}" "${root}/usr/bin/cage" "${root}/usr/bin/seatd" "${root}/sbin/udevd"; do
    test -x "${exe}" || { echo "missing live desktop executable: ${exe}" >&2; exit 1; }
  done
  # Alpine's /sbin/udevadm is an absolute symlink inside the guest.
  test -x "${root}/bin/udevadm" || test -x "${root}/sbin/udevadm"
fi
mkdir -p "${root}/usr/bin" "${root}/usr/share/alpenglow"
cp "${cli}" "${root}/usr/bin/alpenglow-install"

# Both appliance inits mount tmpfs over /run. Expose the installer's
# default source only after dinit's final mount, without copying it twice.
cp "${image}" "${root}/usr/share/alpenglow/alpenglow.img.zst"
cat > "${units}/live-installer" <<'EOF'
type = scripted
command = /bin/sh -ec "/bin/mkdir -p /run/alpenglow; /bin/ln -sf /usr/share/alpenglow/alpenglow.img.zst /run/alpenglow/alpenglow.img.zst; test -s /run/alpenglow/alpenglow.img.zst"
restart = no
EOF
if [ -f "${units}/mount-filesystems" ]; then
  echo 'depends-on = mount-filesystems' >> "${units}/live-installer"
fi
for service in boot shell-ttyAMA0 shell-ttyS0; do
  [ -f "${units}/${service}" ] || continue
  echo 'depends-on = live-installer' >> "${units}/${service}"
done

[ -n "${gui}" ] || exit 0
cp "${gui}" "${root}/usr/bin/alpenglow-install-gui"
if [ ! -f "${units}/desktop" ]; then
  # Only the installer may claim the live seat. Keep the installed boot graph intact.
  sed -E '/^(depends-on|waits-for) = (greetd|alpenglowed|alpenglowed-lite|alpenglow-session|foot|cage|sold)$/d' \
    "${units}/boot" > "${units}/boot.live"
  mv "${units}/boot.live" "${units}/boot"
  for service in greetd alpenglowed alpenglowed-lite alpenglow-session foot cage sold; do
    rm -f "${units}/boot.d/${service}"
  done
  sh "$(dirname -- "$0")/lib/desktop-services.sh" "${root}"
  echo 'waits-for = desktop' >> "${units}/boot"
fi
echo 'depends-on = live-installer' >> "${units}/desktop"
cat > "${root}/usr/local/bin/start-desktop" <<'EOF'
#!/bin/sh
set -eu
export XDG_RUNTIME_DIR=/run/user/0
mkdir -p "${XDG_RUNTIME_DIR}"
chmod 700 "${XDG_RUNTIME_DIR}"
export LIBSEAT_BACKEND=seatd WLR_RENDERER=pixman WLR_NO_HARDWARE_CURSORS=1
exec /usr/bin/cage -- /usr/bin/alpenglow-install-gui /run/alpenglow/alpenglow.img.zst
EOF
chmod 755 "${root}/usr/local/bin/start-desktop"
