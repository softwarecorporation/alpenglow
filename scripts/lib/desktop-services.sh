#!/bin/sh
# Both desktop roots need a seat and enumerated input devices before Cage starts.
set -eu
ROOTFS="${1:?rootfs required}"

cat > "${ROOTFS}/etc/dinit.d/udevd" <<'EOF'
type = process
command = /sbin/udevd
restart = yes
EOF
cat > "${ROOTFS}/etc/dinit.d/udev-coldplug" <<'EOF'
type = scripted
command = /usr/local/bin/udev-coldplug
depends-on = udevd
EOF
cat > "${ROOTFS}/usr/local/bin/udev-coldplug" <<'EOF'
#!/bin/sh
set -eu
attempts=0
until /sbin/udevadm control --reload --timeout=2 2>/dev/null; do
  attempts=$((attempts + 1))
  if [ "${attempts}" -ge 30 ]; then
    echo 'udevd did not become ready' >&2
    exit 1
  fi
  sleep 1
done
/sbin/udevadm trigger --type=subsystems --action=add
/sbin/udevadm trigger --type=devices --action=add
/sbin/udevadm settle --timeout=60
EOF
chmod 755 "${ROOTFS}/usr/local/bin/udev-coldplug"
cat > "${ROOTFS}/etc/dinit.d/seatd" <<'EOF'
type = process
command = /usr/bin/seatd -g root -n 1
restart = yes
EOF
cat > "${ROOTFS}/etc/dinit.d/desktop" <<'EOF'
type = process
command = /usr/local/bin/start-desktop
depends-on = seatd
depends-on = udev-coldplug
restart = no
EOF
if [ -f "${ROOTFS}/etc/dinit.d/mount-filesystems" ]; then
  for service in udevd seatd; do
    echo 'depends-on = mount-filesystems' >> "${ROOTFS}/etc/dinit.d/${service}"
  done
fi
