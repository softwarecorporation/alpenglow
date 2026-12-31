#!/bin/sh
# Compose each appliance edition's rootfs with the release assembler (the code
# boot-native.sh runs), using stub service binaries, and check it against
# editions.toml with check-release-rootfs.sh. No Docker, kernel or network.
set -eu

REPO_ROOT="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "${tmp}"' EXIT INT TERM
fail() { printf 'test-release-rootfs: %s\n' "$1" >&2; exit 1; }

stub() { mkdir -p "$(dirname "$1")"; printf '#!/bin/sh\n' > "$1"; chmod 755 "$1"; }

# compose <edition> <out-dir>: rootfs at <out-dir>/rootfs, as boot-native.sh
# leaves it just before assemble_rootfs_config.
compose() (
  unset FAST GRAPHICAL BUILD_SERVICES WORLD_FILE KERNEL_POLICY ZIG_INIT SESSION
  ROOT_DIR="${REPO_ROOT}"
  ALPENGLOW_EDITION="$1"
  OUT_DIR="$2"
  export ALPENGLOW_EDITION
  set --  # edition-resolve.sh reads and resets the positional parameters
  . "${REPO_ROOT}/scripts/edition-resolve.sh"
  ROOTFS_DIR="${OUT_DIR}/rootfs"
  BACKEND_DIR="${REPO_ROOT}/system/backends/appliance"
  ALPENGLOW_MODULE="${OUT_DIR}/none.ko"
  [ "${FAST}" != 1 ] || ZIG_INIT=1
  [ "${ZIG_INIT:-0}" != "1" ] || stub "${OUT_DIR}/alpenglow-init"
  mkdir -p "${ROOTFS_DIR}/bin" "${ROOTFS_DIR}/sbin" "${ROOTFS_DIR}/etc/alpenglow" \
    "${ROOTFS_DIR}/dev" "${ROOTFS_DIR}/usr/local/bin"
  stub "${ROOTFS_DIR}/bin/toybox"
  stub "${ROOTFS_DIR}/bin/busybox"
  ln -s toybox "${ROOTFS_DIR}/bin/true"
  ln -s busybox "${ROOTFS_DIR}/bin/sh"
  stub "${ROOTFS_DIR}/sbin/dinit"
  [ "${KERNEL_POLICY}" = "none" ] ||
    cp "${BACKEND_DIR}/kernel-policy-${KERNEL_POLICY}.json" "${ROOTFS_DIR}/etc/alpenglow/kernel-policy.json"
  toybox_has() { case "$1" in mount|getty|true|sh|ifconfig|route) return 0 ;; *) return 1 ;; esac; }
  . "${REPO_ROOT}/scripts/lib/assemble-rootfs.sh"
  assemble_rootfs_config >/dev/null
)

check() (
  ROOT_DIR="${REPO_ROOT}"
  ALPENGLOW_EDITION="$1"
  export ALPENGLOW_EDITION
  unset ALPENGLOW_SKU FAST WORLD_FILE
  sh "${REPO_ROOT}/scripts/check-release-rootfs.sh" "$2/rootfs"
)

payloads() {
  stub "$1/dropbear/usr/sbin/dropbear"
  stub "$1/chrony/usr/sbin/chronyd"
  stub "$1/dnsmasq/usr/sbin/dnsmasq"
  stub "$1/sdhcp/usr/sbin/sdhcp"
  stub "$1/oil"
  stub "$1/alpenglow-ctl/bin/alpenglow-ctl"
  if [ "${2:-}" = desktop ]; then
    # boot-native stages the shared Alpine runtime and clients before usrmerge and dinit filtering.
    for exe in usr/bin/greetd usr/bin/agreety usr/bin/cage usr/bin/seatd sbin/udevd bin/udevadm \
      usr/bin/dbus-daemon usr/bin/dbus-uuidgen usr/libexec/iwd sbin/unix_chkpwd \
      usr/bin/alpenglowed lib/ld-musl-x86_64.so.1; do
      stub "$1/rootfs/${exe}"
    done
    ln -s ../bin/udevadm "$1/rootfs/sbin/udevadm"
    for file in usr/lib/libvulkan.so.1 usr/lib/libwayland-client.so.0 \
      etc/pam.d/greetd etc/pam.d/base-auth etc/pam.d/base-account etc/pam.d/base-password \
      etc/pam.d/base-session etc/pam.d/base-session-noninteractive usr/lib/security/pam_unix.so \
      usr/lib/security/pam_rundir.so usr/lib/security/pam_nologin.so usr/lib/security/pam_env.so \
      usr/lib/security/pam_limits.so etc/dbus-1/system.conf usr/share/dbus-1/system.conf usr/share/dbus-1/system.d/iwd-dbus.conf; do
      mkdir -p "$1/rootfs/${file%/*}"
      printf 'fixture\n' > "$1/rootfs/${file}"
    done
  fi
}

if [ "${1:-}" = compose-only ]; then compose "$2" "$3"; exit; fi

# Keep existing providers, including links that only resolve in the image.
stub "${tmp}/internet/rootfs/usr/sbin/mkswap"
ln -s /bin/busybox "${tmp}/internet/rootfs/usr/sbin/swapon"
for edition in potato internet desktop fast; do
  out="${tmp}/${edition}"
  payloads "${out}" "${edition}"
  compose "${edition}" "${out}"
  check "${edition}" "${out}" >/dev/null || fail "${edition}: release rootfs rejected"
done
[ ! -L "${tmp}/internet/rootfs/usr/sbin/mkswap" ] || fail 'internet: replaced existing mkswap'
[ "$(readlink "${tmp}/internet/rootfs/usr/sbin/swapon")" = /bin/busybox ] || fail 'internet: replaced existing swapon'
for tool in mkswap swapon; do
  for edition in potato desktop; do
    root="${tmp}/${edition}/rootfs"
    [ "${root}/usr/sbin/${tool}" -ef "${root}/bin/busybox" ] || fail "${edition}: ${tool} is not BusyBox"
  done
  path="${tmp}/fast/rootfs/usr/sbin/${tool}"
  [ ! -e "${path}" ] && [ ! -L "${path}" ] || fail "fast: shipped ${tool}"
done

# Run the generated mount service against a mount table, not the host's mounts.
for edition in fast potato; do
  (
    cd "${tmp}/${edition}/rootfs"
    command=$(sed -n 's/^command = //p' etc/dinit.d/mount-filesystems)
    [ -x ".${command}" ] || fail "${edition}: missing mount service command"
    sed 's|/proc/self/mounts|./mounts|g; s|/bin/toybox |echo |g' ".${command}" > mount.sh
    printf '%s\n' 'proc /proc proc rw 0 0' 'sysfs /sys sysfs rw 0 0' 'devtmpfs /dev devtmpfs rw 0 0' > mounts
    calls=$(sh mount.sh)
    [ "${calls}" = 'mount -t tmpfs -o nosuid,nodev,noexec,mode=0755 tmpfs /run
mkdir -p -m 0700 /run/user/0' ] || fail "${edition}: did not restore just the missing /run"
    echo 'tmpfs /run tmpfs rw,nosuid,nodev,noexec 0 0' >> mounts
    calls=$(sh mount.sh)
    [ -z "${calls}" ] || fail "${edition}: repeated init mounts: ${calls}"
  )
done

if compose kiosk "${tmp}/kiosk" 2>"${tmp}/err"; then fail 'kiosk built with a serial login'; fi
grep -q 'Cannot build a locked native image' "${tmp}/err" || fail 'kiosk: wrong error'
if (ALPENGLOW_KIOSK=1 compose desktop "${tmp}/locked-desktop") 2>"${tmp}/err"; then
  fail 'desktop kiosk override built with a serial login'
fi
grep -q 'Cannot build a locked native image' "${tmp}/err" || fail 'desktop kiosk: wrong error'

for edition in potato internet desktop fast; do
  out="${tmp}/release-${edition}"
  payloads "${out}" "${edition}"
  require_state=1
  [ "${edition}" != fast ] || require_state=0
  ALPENGLOW_REQUIRE_STATE="${require_state}" compose "${edition}" "${out}"
  check "${edition}" "${out}" >/dev/null || fail "${edition}: state-aware release rootfs rejected"
done
grep -qx 'depends-on = state-mount' "${tmp}/release-potato/rootfs/etc/dinit.d/boot" ||
  fail "potato release: persistent state must remain required"

reject_desktop() {
  if check desktop "${2:-${tmp}/release-desktop}" 2>"${tmp}/err"; then
    fail "desktop ${ALPENGLOW_SESSION:-alpenglowed} accepted broken ${1}"
  fi
  grep -Fq "$1" "${tmp}/err" || fail "desktop: wrong error for ${1}"
}

for session in cage sold none; do
  (
    export ALPENGLOW_SESSION="${session}" ALPENGLOW_REQUIRE_STATE=1
    out="${tmp}/desktop-${session}"
    root="${out}/rootfs"
    payloads "${out}" desktop
    # Direct and disabled sessions do not need the greetd login stack.
    rm "${root}/usr/bin/greetd" "${root}/etc/pam.d/greetd" "${root}/usr/bin/alpenglowed"
    [ "${session}" != sold ] || stub "${root}/usr/bin/sold"
    compose desktop-full "${out}"
    check desktop-full "${out}" >/dev/null || fail "desktop: ${session} session rejected"
    units="${root}/etc/dinit.d"
    grep -Fqx 'depends-on = dbus' "${units}/iwd" || fail "${session}: iwd lacks the system bus"
    mv "${units}/dbus" "${tmp}/bus"
    reject_desktop 'iwd must depend on dbus' "${out}"
    mv "${tmp}/bus" "${units}/dbus"
    mv "${root}/etc/shadow" "${tmp}/shadow"
    sed '/^messagebus:/d' "${tmp}/shadow" > "${root}/etc/shadow"
    reject_desktop 'messagebus must ship locked' "${out}"
    mv "${tmp}/shadow" "${root}/etc/shadow"
    for file in usr/bin/cage usr/bin/seatd usr/libexec/iwd usr/local/bin/alpenglow-login; do
      mv "${root}/${file}" "${tmp}/removed"
      reject_desktop "/${file}" "${out}"
      mv "${tmp}/removed" "${root}/${file}"
    done
    boot="${root}/etc/dinit.d/boot"
    if [ "${session}" = none ]; then
      printf 'waits-for = live-installer\n' >> "${boot}"
      reject_desktop live-installer "${out}"
    else
      sed -E "/^(depends-on|waits-for) = ${session}$/d" "${boot}" > "${tmp}/boot"
      mv "${tmp}/boot" "${boot}"
      reject_desktop "${session} is not started at boot" "${out}"
    fi
  )
done

for edition in potato internet; do
  boot="${tmp}/release-${edition}/rootfs/etc/dinit.d/boot"
  grep -qx 'waits-for = alpenglow-zram' "${boot}" || fail "${edition}: missing zram service"
  grep -qx 'depends-on = mount-filesystems' "${boot%/*}/alpenglow-kernel-policy" || fail "${edition}: policy races mounts"
  ! grep -Eq '^(depends-on|waits-for) = alpenglow-(netd|pressure)$' "${boot}" ||
    fail "${edition}: packaging applets enabled extra services"
done

# The installed image must work before the live installer modifies its own copy.
desktop="${tmp}/release-desktop/rootfs"
units="${desktop}/etc/dinit.d"
grep -qx 'depends-on = state-mount' "${units}/boot" || fail 'desktop release: persistent state must remain required'
# Run the wired startup command without touching the host's network interfaces.
launcher="${desktop}/usr/local/bin/start-sdhcp.sh"
[ -s "${launcher}" ] || fail 'desktop: missing DHCP launcher'
sed 's|/bin/busybox route|echo route|g; s|/usr/sbin/sdhcp|echo dhcp|g' "${launcher}" > "${tmp}/dhcp.sh"
network=$(sed -n 's|^command = /bin/sh -ec "\(.*\)"$|\1|p' "${units}/networking" |
  sed 's|/bin/toybox ifconfig|configure|g; s|/bin/busybox sh /usr/local/bin/start-sdhcp.sh|sh "$dhcp"|g; s|/sys/class/net/eth0|"$nic"|g')
[ -n "${network}" ] || fail 'desktop: missing network startup command'
network_start() {
  nic="${tmp}/eth0" dhcp="${tmp}/dhcp.sh" broken="${1:-}" sh -ec '
    configure() { echo "$*"; [ "$1" != "$broken" ]; }
    '"${network}"'
    wait'
}
[ "$(network_start)" = 'lo 127.0.0.1 up' ] || fail 'desktop: offline boot attempted wired setup'
mkdir "${tmp}/eth0"
[ "$(network_start)" = 'lo 127.0.0.1 up
eth0 up
route add default dev eth0 metric 32760
dhcp eth0
route del default dev eth0 metric 32760' ] || fail 'desktop: wired boot did not bootstrap DHCP'
for interface in lo eth0; do
  if network_start "${interface}" >/dev/null; then fail "desktop: ignored ${interface} failure"; fi
done
for lib in ld-linux-x86-64.so.2 libc.so.6; do
  touch "${desktop}/usr/lib/${lib}"
  reject_desktop 'unexpected glibc runtime'
  rm "${desktop}/usr/lib/${lib}"
done
for file in usr/sbin/mkswap usr/sbin/swapon \
  usr/bin/cage usr/bin/seatd usr/bin/greetd usr/bin/alpenglowed usr/lib/libvulkan.so.1 \
  sbin/udevd sbin/udevadm usr/bin/dbus-daemon usr/libexec/iwd etc/pam.d/greetd usr/lib/security/pam_rundir.so; do
  mv "${desktop}/${file}" "${tmp}/removed"
  reject_desktop "/${file}"
  mv "${tmp}/removed" "${desktop}/${file}"
done
for edge in boot:alpenglow-zram boot:greetd boot:shell-ttyS0 boot:iwd greetd:udev-coldplug iwd:dbus; do
  unit="${units}/${edge%:*}"
  mv "${unit}" "${tmp}/original"
  sed -E "/^(depends-on|waits-for) = ${edge#*:}$/d" "${tmp}/original" > "${unit}"
  reject_desktop "${edge#*:}"
  mv "${tmp}/original" "${unit}"
done
mv "${units}/greetd" "${tmp}/original"
sed 's|^command = .*|command = /bin/true|' "${tmp}/original" > "${units}/greetd"
reject_desktop '/usr/bin/greetd'
mv "${tmp}/original" "${units}/greetd"
cp "${units}/boot" "${tmp}/boot"
printf 'waits-for = foot\n' >> "${units}/boot"
reject_desktop foot
mv "${tmp}/boot" "${units}/boot"
cp "${desktop}/etc/shadow" "${tmp}/shadow"
for account in root greetd alpenglow messagebus; do
  sed "s/^${account}:!:/${account}:fixture:/" "${tmp}/shadow" > "${desktop}/etc/shadow"
  reject_desktop "${account} must ship locked"
done
mv "${tmp}/shadow" "${desktop}/etc/shadow"
config="${desktop}/etc/greetd/config.toml"
sed 's/user = "alpenglow"/user = "root"/' "${config}" > "${tmp}/bad-config"
mv "${config}" "${tmp}/config"
mv "${tmp}/bad-config" "${config}"
reject_desktop 'greetd/config.toml'
sed '/^\[default_session\]/,$s|^command = .*|command = "/usr/bin/agreety --cmd /usr/local/bin/alpenglow-session-start"|' \
  "${desktop}/etc/greetd/config-autologin.toml" > "${config}"
reject_desktop 'greetd/config.toml'
mv "${tmp}/config" "${config}"
check desktop "${tmp}/release-desktop" >/dev/null || fail 'desktop: restored release rootfs rejected'

# Exercise the actual live service command after replacing /run with an empty tree.
printf 'compressed disk fixture\n' > "${tmp}/image"
stub "${tmp}/cli"
stub "${tmp}/gui"
for edition in potato desktop; do
  live="${tmp}/live-${edition}"
  cp -R "${tmp}/release-${edition}/rootfs" "${live}"
  units="${live}/etc/dinit.d"
  gui=''
  if [ "${edition}" = desktop ]; then
    gui="${tmp}/gui"
    mv "${live}/usr/bin/cage" "${tmp}/cage"
    if sh "${REPO_ROOT}/scripts/stage-live-installer.sh" "${live}" "${tmp}/image" "${tmp}/cli" "${gui}" 2>"${tmp}/err"; then
      fail 'live desktop accepted missing cage'
    fi
    grep -q 'usr/bin/cage' "${tmp}/err" || fail 'wrong missing-runtime error'
    mv "${tmp}/cage" "${live}/usr/bin/cage"
    # The real installed graph supplies greetd. Also cover legacy direct sessions.
    printf 'depends-on = alpenglowed\nwaits-for = foot\n' >> "${units}/boot"
    for svc in cage sold alpenglow-session; do
      printf 'waits-for = %s\n' "${svc}" >> "${units}/boot"
      ln -sf "/etc/dinit.d/${svc}" "${units}/boot.d/${svc}"
    done
  fi
  sh "${REPO_ROOT}/scripts/stage-live-installer.sh" "${live}" "${tmp}/image" "${tmp}/cli" "${gui}"
  grep -qx 'depends-on = live-installer' "${units}/shell-ttyS0"
  grep -qx 'depends-on = mount-filesystems' "${units}/live-installer"
  mkdir "${live}/run-after-mount"
  sed -n 's|^command = /bin/sh -ec "\(.*\)"$|\1|p' "${units}/live-installer" |
    sed 's|/run/|./run-after-mount/|g; s|/usr/share/|./../../usr/share/|g' > "${tmp}/link-image"
  (cd "${live}" && sh -e "${tmp}/link-image")
  cmp "${tmp}/image" "${live}/run-after-mount/alpenglow/alpenglow.img.zst"
  if [ "${edition}" = desktop ]; then
    grep -qx 'waits-for = desktop' "${units}/boot"
    grep -qx 'depends-on = live-installer' "${units}/desktop"
    grep -qx 'depends-on = mount-filesystems' "${units}/seatd"
    grep -Fqx 'exec /usr/bin/cage -- /usr/bin/alpenglow-install-gui /run/alpenglow/alpenglow.img.zst' "${live}/usr/local/bin/start-desktop"
    ! grep -Eq '= (greetd|alpenglowed|alpenglowed-lite|alpenglow-session|foot|cage|sold)$' "${units}/boot" || fail 'competing desktop service on live media'
    for svc in greetd alpenglowed alpenglowed-lite alpenglow-session foot cage sold; do
      [ ! -L "${units}/boot.d/${svc}" ] || fail "live boot.d starts ${svc}"
    done
  else
    [ ! -e "${live}/usr/bin/alpenglow-install-gui" ] || fail 'appliance shipped GUI'
  fi
done

# An inactive applet can resolve on the build host but not inside the image.
out="${tmp}/release-potato"
ln -sf "${out}/alpenglow-ctl/bin/alpenglow-ctl" "${out}/rootfs/usr/local/bin/alpenglow-netd"
if check potato "${out}" 2>"${tmp}/err"; then fail "host-only applet link accepted"; fi
grep -q 'alpenglow-netd must be a relative link' "${tmp}/err" || fail "host-only applet link: wrong error"

out="${tmp}/release-fast"
ln -s alpenglow-ctl "${out}/rootfs/usr/local/bin/alpenglow-kernelctl"
if check fast "${out}" 2>"${tmp}/err"; then fail "fast accepted a dangling applet link"; fi
grep -q 'fast must not ship alpenglow-kernelctl' "${tmp}/err" || fail "fast applet link: wrong error"

for edition in fast potato internet; do
  out="${tmp}/arm-${edition}"
  payloads "${out}"
  require_state=1
  [ "${edition}" != fast ] || require_state=0
  ARCH=aarch64 ALPENGLOW_REQUIRE_STATE="${require_state}" compose "${edition}" "${out}"
  check "${edition}" "${out}" >/dev/null || fail "${edition}: ARM release rootfs rejected"
  root="${out}/rootfs"
  units="${root}/etc/dinit.d"
  cmp "${REPO_ROOT}/system/backends/appliance/packages-${edition}.txt" "${root}/etc/alpenglow/world"
  grep -qx 'waits-for = shell-ttyAMA0' "${units}/boot"
  grep -q 'getty -L -l /usr/local/bin/alpenglow-login 115200 ttyAMA0 ' "${units}/shell-ttyAMA0"
  [ ! -e "${units}/shell-ttyS0" ] || fail "${edition}: x86 console on ARM"
  if [ "${edition}" = internet ]; then
    grep -Fqx 'exec </dev/ttyAMA0 >/dev/ttyAMA0 2>&1' "${root}/init"
  else
    cmp "${out}/alpenglow-init" "${root}/init"
  fi
  if [ "${edition}" = fast ]; then
    [ ! -e "${root}/usr/local/bin/oil" ] || fail 'ARM fast shipped Oil'
    ! grep -q state-mount "${units}/shell-ttyAMA0" || fail 'ARM fast requires state'
  else
    grep -qx 'depends-on = state-mount' "${units}/shell-ttyAMA0"
    grep -qx 'depends-on = state-mount' "${units}/boot"
    [ "$(readlink "${root}/lib/ld-musl-aarch64.so.1")" = /opt/oil/lib/ld-musl-aarch64.so.1 ]
    grep -qx '/opt/oil/lib' "${root}/etc/ld-musl-aarch64.path"
    [ ! -e "${root}/etc/ld-musl-x86_64.path" ] || fail "${edition}: x86 musl path on ARM"
  fi
done

# The generated boot service does not import boot.d: a leftover link is inert.
out="${tmp}/inactive-service"
payloads "${out}"
compose potato "${out}"
sed '/^waits-for = dropbear$/d; /^depends-on = dropbear$/d' "${out}/rootfs/etc/dinit.d/boot" > "${tmp}/boot"
mv "${tmp}/boot" "${out}/rootfs/etc/dinit.d/boot"
mkdir -p "${out}/rootfs/etc/dinit.d/boot.d"
ln -sf ../dropbear "${out}/rootfs/etc/dinit.d/boot.d/dropbear"
if check potato "${out}" 2>"${tmp}/err"; then fail "unused boot.d link accepted"; fi
grep -q 'dropbear is not started at boot' "${tmp}/err" || fail "unused boot.d link: wrong error"

# Lean editions: the units the checker accepted actually run the services.
lean="${tmp}/potato/rootfs/etc/dinit.d"
grep -q 'dropbear -F -R -s' "${lean}/dropbear" || fail "potato: dropbear unit"
grep -q 'waits-for = networking' "${lean}/chronyd" || fail "potato: chronyd must not block offline boot"
for svc in dropbear dnsmasq; do
  grep -qx 'waits-for = networking' "${lean}/${svc}" || fail "${svc}: missing DHCP ordering edge"
done
grep -q '/usr/local/bin/start-sdhcp.sh eth0 -d &' "${lean}/networking" || fail "potato: networking unit"
[ -s "${tmp}/potato/rootfs/usr/local/bin/start-sdhcp.sh" ] || fail "potato: missing DHCP launcher"
grep -q 'mount-state.sh' "${lean}/state-mount" || fail "potato: state-mount unit"
grep -qx 'nameserver 127.0.0.1' "${tmp}/potato/rootfs/etc/resolv.conf" || fail "potato: resolver"
grep -q '^chrony:' "${tmp}/potato/rootfs/etc/passwd" || fail "potato: chrony user"
[ -x "${tmp}/potato/rootfs/usr/local/bin/oil" ] || fail "potato: oil"
[ -L "${tmp}/potato/rootfs/lib/ld-musl-x86_64.so.1" ] || fail "potato: musl loader link for /opt/oil"
grep -qx '/opt/oil/lib' "${tmp}/potato/rootfs/etc/ld-musl-x86_64.path" || fail "potato: /opt/oil library path"
for edition in potato fast desktop; do
  grep -q '^root:!:' "${tmp}/${edition}/rootfs/etc/shadow" || fail "${edition}: root must ship locked"
  grep -q 'getty -L -l /usr/local/bin/alpenglow-login' "${tmp}/${edition}/rootfs/etc/dinit.d/shell-ttyS0" ||
    fail "${edition}: console login must set the first root password"
done
# configure-rootfs.sh service users survive the serial-login passwd step.
grep -q '^dnsmasq:' "${tmp}/desktop/rootfs/etc/passwd" || fail "desktop: service users dropped"
awk -F: '$1=="audio" {audio=$3} $1=="dnsmasq" {dns=$3} END {exit !(audio && dns && audio!=dns)}' \
  "${tmp}/desktop/rootfs/etc/group" || fail "desktop: dnsmasq shares the audio group"
grep -q -- '-f /etc/chrony/chrony.conf' "${tmp}/desktop/rootfs/etc/dinit.d/chronyd" ||
  fail "desktop: chronyd must use the configured path"
# The console waits for /state so the first password can be kept there.
grep -qx 'waits-for = state-mount' "${lean}/shell-ttyS0" || fail "potato: console must wait for state-mount"
grep -qx 'waits-for = state-mount' "${tmp}/desktop/rootfs/etc/dinit.d/shell-ttyS0" ||
  fail "desktop: console must wait for optional state-mount"
# Run the generated restore step against a disposable root. Fail the first
# persistence operation even when the test runs as root.
(
  cd "${tmp}/potato/rootfs"
  mkdir -p state/etc
  printf 'root:fixture:1:0:99:7:::\n' > state/etc/root-shadow
  printf 'service:!:::::::\n' >> etc/shadow
  sed -n '/^saved=/,/^fi$/p' usr/local/bin/alpenglow-login |
    sed -e 's|/state/|state/|g' -e 's|/etc/shadow|etc/shadow|g' -e 's|/bin/busybox ||g' \
        -e 's/^state_mounted().*/state_mounted() { return 0; }/' > restore.sh
  mkdir() { return 1; }
  . ./restore.sh
  grep -q '^root:fixture:' etc/shadow && grep -q '^service:' etc/shadow || fail "read-only state lost credentials"
)
# A missing validation input is not an empty package list.
for world in missing-world unreadable-world directory-world; do
  fixture="${tmp}/world-input/system/backends/appliance"
  mkdir -p "${fixture}"
  case "${world}" in
    unreadable-world)
      : > "${fixture}/${world}"
      chmod 000 "${fixture}/${world}"
      # Root can still read mode-000 files; that is not an unreadable input.
      [ ! -r "${fixture}/${world}" ] || continue
      ;;
    directory-world) mkdir "${fixture}/${world}" ;;
  esac
  if ROOT_DIR="${tmp}/world-input" FAST=0 WORLD_FILE="${world}" \
    ALPENGLOW_SKU=potato KERNEL_POLICY=none \
    sh "${REPO_ROOT}/scripts/check-release-rootfs.sh" "${tmp}/potato/rootfs" 2>"${tmp}/err"; then
    fail "${world}: invalid world input accepted"
  fi
  grep -q 'world file is not a readable regular file' "${tmp}/err" || fail "${world}: wrong error"
done

# A failed rebuild must not supply an older, unpatched DHCP client.
sed -n '/^if world_has sdhcp; then$/,/^# Graphical builds:/p' "${REPO_ROOT}/scripts/boot-native.sh" |
  sed '$d' > "${tmp}/build-sdhcp.sh"
[ -s "${tmp}/build-sdhcp.sh" ] || fail "DHCP build fixture is empty"
(
  OUT_DIR="${tmp}/failed-dhcp"
  export ROOT_DIR="${REPO_ROOT}" DOCKER_PLATFORM=linux/amd64
  stub "${OUT_DIR}/sdhcp/usr/sbin/sdhcp"
  world_has() { return 0; }
  docker() { return 71; }
  . "${tmp}/build-sdhcp.sh"
  [ ! -e "${OUT_DIR}/sdhcp/usr/sbin/sdhcp" ] || fail "failed DHCP rebuild kept stale client"
) 2>"${tmp}/err"

# A failed DHCP build must not leave dangling service-description edges.
out="${tmp}/no-dhcp"
payloads "${out}"
rm -rf "${out}/sdhcp"
sh "$0" compose-only potato "${out}" || fail "potato without DHCP: assembler failed"
for svc in dropbear chronyd dnsmasq; do
  ! grep -q 'waits-for = networking' "${out}/rootfs/etc/dinit.d/${svc}" ||
    fail "${svc}: references missing networking description"
done
# Even optional waits-for targets must have descriptions for dinit to load.
if (
  ROOTFS_DIR="${out}/rootfs"
  toybox_has() { return 0; }
  . "${REPO_ROOT}/scripts/lib/assemble-rootfs.sh"
  printf 'waits-for = missing-description\n' >> "${ROOTFS_DIR}/etc/dinit.d/dropbear"
  _assemble_native_validate_services
) 2>"${tmp}/err"; then fail "missing waits-for description accepted"; fi
grep -q 'native boot service is not runnable: dropbear' "${tmp}/err" || fail "missing waits-for: wrong error"
# Missing optional payloads are a dev-boot condition, not an assembler failure.
# Run in its own shell: inside `||` the shell would ignore set -e.
sh "$0" compose-only potato "${tmp}/bare" ||
  fail "potato without payloads: assembler failed"
# fast stays zero-overhead.
! grep -q 'state-mount' "${tmp}/fast/rootfs/etc/dinit.d/shell-ttyS0" || fail "fast: console waits for state-mount"
[ ! -e "${tmp}/fast/rootfs/etc/dinit.d/boot.d/dropbear" ] || fail "fast: dropbear started"
[ ! -e "${tmp}/fast/rootfs/usr/local/bin/oil" ] || fail "fast: oil shipped"

# The checker catches what used to ship silently: a world service that was
# never built, and an empty root password.
out="${tmp}/broken"
payloads "${out}"
rm -rf "${out}/dropbear"
compose potato "${out}"
if check potato "${out}" 2>"${tmp}/err"; then fail "missing dropbear accepted"; fi
grep -q 'lists dropbear but dropbear is not in the image' "${tmp}/err" || fail "missing dropbear: wrong error"
sed 's/^root:!:/root::/' "${out}/rootfs/etc/shadow" > "${tmp}/shadow" && mv "${tmp}/shadow" "${out}/rootfs/etc/shadow"
if check potato "${out}" 2>"${tmp}/err"; then fail "empty root password accepted"; fi
grep -q 'empty password in /etc/shadow for: root' "${tmp}/err" || fail "empty password: wrong error"

printf 'test-release-rootfs: ok\n'
