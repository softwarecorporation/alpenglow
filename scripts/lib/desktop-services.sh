#!/bin/sh
# Both desktop roots need a seat and enumerated input devices before Cage starts.
set -eu
ROOTFS="${1:?rootfs required}"
seat_group=root
if [ "${2:-}" = installed ]; then
  seat_group=alpenglow
fi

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
# eudev sends the reload as soon as it parses the option. Set its timeout first.
until /sbin/udevadm control --timeout=2 --reload 2>/dev/null; do
  attempts=$((attempts + 1))
  # dinit may start us just before udevd opens its control socket. Retry
  # quickly for the first 100 ms, then keep the slow-start allowance.
  if [ "${attempts}" -le 5 ]; then
    sleep 0.02
  elif [ "${attempts}" -lt 35 ]; then
    sleep 1
  else
    echo 'udevd did not become ready' >&2
    exit 1
  fi
done
/sbin/udevadm trigger --type=subsystems --action=add
/sbin/udevadm trigger --type=devices --action=add
/sbin/udevadm settle --timeout=60
EOF
chmod 755 "${ROOTFS}/usr/local/bin/udev-coldplug"
cat > "${ROOTFS}/etc/dinit.d/seatd" <<EOF
type = process
command = /usr/bin/seatd -g ${seat_group} -n 3
ready-notification = pipefd:3
restart = yes
EOF
if [ -f "${ROOTFS}/etc/dinit.d/mount-filesystems" ]; then
  for service in udevd seatd; do
    echo 'depends-on = mount-filesystems' >> "${ROOTFS}/etc/dinit.d/${service}"
  done
fi
if [ "${2:-}" = installed ]; then
  # Alpine iwd needs the system bus even without a graphical login.
  [ -e "${ROOTFS}/var/run" ] || [ -L "${ROOTFS}/var/run" ] || ln -s ../run "${ROOTFS}/var/run"
  cat > "${ROOTFS}/etc/dinit.d/dbus" <<'EOF'
type = process
command = /bin/sh -ec "mkdir -p /run/dbus /var/lib/dbus; /usr/bin/dbus-uuidgen --ensure; exec /usr/bin/dbus-daemon --system --nofork --nopidfile --print-address=3"
ready-notification = pipefd:3
depends-on = mount-filesystems
restart = yes
EOF
  echo 'depends-on = dbus' >> "${ROOTFS}/etc/dinit.d/iwd"
  if ! grep -qx 'depends-on = greetd' "${ROOTFS}/etc/dinit.d/boot"; then
    for service in cage sold; do
      echo 'depends-on = udev-coldplug' >> "${ROOTFS}/etc/dinit.d/${service}"
    done
    exit 0
  fi
  # The default installed desktop starts the client through the login manager.
  cat >> "${ROOTFS}/etc/dinit.d/greetd" <<'EOF'
depends-on = udev-coldplug
depends-on = alpenglow-role
depends-on = desktop-runtime
EOF
  cat > "${ROOTFS}/etc/dinit.d/desktop-runtime" <<'EOF'
type = scripted
command = /usr/local/bin/alpenglow-session-start --prepare
depends-on = mount-filesystems
depends-on = state-mount
restart = no
EOF
  echo 'depends-on = mount-filesystems' >> "${ROOTFS}/etc/dinit.d/alpenglow-role"
  exit 0
fi
cat > "${ROOTFS}/etc/dinit.d/desktop" <<'EOF'
type = process
command = /usr/local/bin/start-desktop
depends-on = seatd
depends-on = udev-coldplug
restart = no
EOF
