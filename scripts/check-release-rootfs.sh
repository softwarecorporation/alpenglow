#!/bin/sh
# Fail a release build whose composed rootfs does not honour its edition.
# Usage: check-release-rootfs.sh <rootfs>   (edition env from edition-resolve.sh)
# Dev boots stay best effort; only release images must carry what the
# edition's world file promises.
set -eu

ROOTFS="${1:?rootfs directory}"
ROOT_DIR="${ROOT_DIR:-$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)}"
[ -n "${FAST:-}" ] && [ -n "${WORLD_FILE:-}" ] || . "${ROOT_DIR}/scripts/edition-resolve.sh"
WORLD="${ROOT_DIR}/system/backends/appliance/${WORLD_FILE}"
[ -f "${WORLD}" ] && [ -r "${WORLD}" ] || {
  echo "check-release-rootfs: world file is not a readable regular file: ${WORLD}" >&2
  exit 1
}
problems=""
problem() { problems="${problems}  - $1
"; }
world_has() { grep -qx "$1" "${WORLD}"; }
boot_has() {
  grep -Eq "^(depends-on|waits-for) = $1\$" "${ROOTFS}/etc/dinit.d/boot" 2>/dev/null
}
have_bin() { [ -x "${ROOTFS}/usr/sbin/$1" ] || [ -x "${ROOTFS}/usr/bin/$1" ]; }

[ -d "${ROOTFS}" ] || { echo "check-release-rootfs: no rootfs at ${ROOTFS}" >&2; exit 1; }
[ -e "${ROOTFS}/init" ] || problem "/init missing"
[ -f "${ROOTFS}/etc/dinit.d/boot" ] || problem "dinit boot service missing"

# No account may have an empty password field.
if [ -f "${ROOTFS}/etc/shadow" ]; then
  empty="$(awk -F: '$2 == "" { print $1 }' "${ROOTFS}/etc/shadow")"
  [ -z "${empty}" ] || problem "empty password in /etc/shadow for: ${empty}"
else
  problem "/etc/shadow missing"
fi

bin="${ROOTFS}/usr/local/bin"
applets="alpenglow-kernelctl alpenglow-netd alpenglow-zramctl-zig alpenglow-pressurectl-zig"
if [ "${FAST}" = "1" ]; then
  for name in alpenglow-ctl ${applets}; do
    [ ! -e "${bin}/${name}" ] && [ ! -L "${bin}/${name}" ] || problem "fast must not ship ${name}"
  done
  # Zero overhead: nothing optional may start.
  for svc in dropbear chronyd dnsmasq networking state-mount; do
    boot_has "${svc}" && problem "fast must not start ${svc}"
  done
else
  [ -f "${bin}/alpenglow-ctl" ] && [ ! -L "${bin}/alpenglow-ctl" ] && [ -x "${bin}/alpenglow-ctl" ] ||
    problem "alpenglow-ctl must be a regular executable"
  for name in ${applets}; do
    [ -L "${bin}/${name}" ] && [ "$(readlink "${bin}/${name}")" = alpenglow-ctl ] && [ -x "${bin}/${name}" ] ||
      problem "${name} must be a relative link to executable alpenglow-ctl"
  done
  for pair in dropbear:dropbear chrony:chronyd dnsmasq:dnsmasq; do
    pkg="${pair%%:*}"
    svc="${pair#*:}"
    world_has "${pkg}" || continue
    have_bin "${svc}" || problem "${WORLD_FILE} lists ${pkg} but ${svc} is not in the image"
    boot_has "${svc}" || problem "${svc} is not started at boot"
  done
  if world_has sdhcp; then
    have_bin sdhcp || problem "${WORLD_FILE} lists sdhcp but it is not in the image"
    boot_has networking || problem "networking is not started at boot"
  fi
  boot_has state-mount || problem "/state is never mounted"
  [ -x "${ROOTFS}/usr/local/bin/oil" ] || problem "oil is not in the image"
  if [ "${KERNEL_POLICY}" != "none" ]; then
    [ -f "${ROOTFS}/etc/alpenglow/kernel-policy.json" ] || problem "kernel policy ${KERNEL_POLICY} not shipped"
    boot_has alpenglow-kernel-policy || problem "kernel policy is never applied"
  fi
fi

# The x86 desktop disk is packed before the live wizard takes over the seat.
# Check the final graph: the native assembler skips unavailable optional units.
arch="${KERNEL_ARCH:-${ALPENGLOW_ARCH:-x86_64}}"
check_greetd=0
if [ "${ALPENGLOW_SKU}" = desktop ] && [ "${ALPENGLOW_DESKTOP_FULL:-1}" = 1 ] &&
   [ "${ARTIFACT:-image}" = image ] && { [ "${arch}" = x86_64 ] || [ "${arch}" = amd64 ]; }; then
  units="${ROOTFS}/etc/dinit.d"
  for svc in iwd shell-ttyS0; do
    boot_has "${svc}" || problem "${svc} is not started at boot"
  done
  for svc in live-installer desktop alpenglowed alpenglowed-lite alpenglow-session foot cage sold; do
    case "${SESSION:-alpenglowed}:${svc}" in cage:cage|sold:sold) continue ;; esac
    boot_has "${svc}" && problem "installed desktop must not start ${svc}"
  done
  grep -q '^command = /bin/toybox getty -L -l /usr/local/bin/alpenglow-login 115200 ttyS0 ' "${units}/shell-ttyS0" ||
    problem 'shell-ttyS0 must use the first-login wrapper'
  if [ "${SESSION:-alpenglowed}" = alpenglowed ]; then
    check_greetd=1
  elif boot_has greetd; then
    problem "${SESSION} session must not start greetd"
  fi
fi

if [ "${check_greetd}" = 1 ]; then
  for exe in /usr/bin/greetd /usr/bin/cage /usr/bin/seatd /sbin/udevd /sbin/udevadm \
    /usr/bin/dbus-daemon /usr/bin/dbus-uuidgen /usr/libexec/iwd /sbin/unix_chkpwd \
    /usr/local/bin/udev-coldplug /usr/local/bin/alpenglow-login /usr/local/bin/alpenglow-role-publish \
    /usr/local/bin/alpenglow-session-start /usr/local/bin/mount-state.sh \
    /usr/bin/alpenglowed-run.sh /usr/bin/alpenglowed-bin /lib/ld-musl-x86_64.so.1 /lib64/ld-linux-x86-64.so.2; do
    [ -f "${ROOTFS}${exe}" ] && [ -s "${ROOTFS}${exe}" ] && [ -x "${ROOTFS}${exe}" ] ||
      problem "missing or non-executable desktop payload: ${exe}"
  done
  # PAM modules and D-Bus policy are loaded at runtime, not by the ELF loader.
  for file in /etc/pam.d/greetd /etc/pam.d/base-auth /etc/pam.d/base-account /etc/pam.d/base-password \
    /etc/pam.d/base-session /etc/pam.d/base-session-noninteractive /usr/lib/security/pam_unix.so \
    /usr/lib/security/pam_rundir.so /usr/lib/security/pam_nologin.so /usr/lib/security/pam_env.so \
    /usr/lib/security/pam_limits.so /etc/dbus-1/system.conf /usr/share/dbus-1/system.conf /usr/share/dbus-1/system.d/iwd-dbus.conf; do
    [ -f "${ROOTFS}${file}" ] && [ -s "${ROOTFS}${file}" ] || problem "missing desktop runtime file: ${file}"
  done

  boot_has greetd || problem 'greetd is not started at boot'
  for edge in greetd:state-mount greetd:seatd greetd:udev-coldplug greetd:desktop-runtime greetd:alpenglow-role \
    desktop-runtime:state-mount desktop-runtime:mount-filesystems alpenglow-role:mount-filesystems seatd:mount-filesystems \
    udev-coldplug:udevd udevd:mount-filesystems iwd:dbus dbus:mount-filesystems; do
    [ -s "${units}/${edge#*:}" ] && grep -Fqx "depends-on = ${edge#*:}" "${units}/${edge%:*}" ||
      problem "${edge%:*} must depend on ${edge#*:}"
  done
  for pair in greetd:/usr/bin/greetd iwd:/usr/libexec/iwd udevd:/sbin/udevd udev-coldplug:/usr/local/bin/udev-coldplug \
    alpenglow-role:/usr/local/bin/alpenglow-role-publish state-mount:/usr/local/bin/mount-state.sh; do
    grep -Fqx "command = ${pair#*:}" "${units}/${pair%:*}" || problem "${pair%:*} must run ${pair#*:}"
  done
  grep -q '^command = .*/usr/bin/dbus-daemon --system' "${units}/dbus" || problem 'dbus must start the system bus'
  grep -Eq '^command = /usr/bin/seatd -g alpenglow( |$)' "${units}/seatd" || problem 'seatd must grant access to alpenglow'
  grep -Fqx 'command = /usr/local/bin/alpenglow-session-start --prepare' "${units}/desktop-runtime" ||
    problem 'desktop-runtime must only prepare the session'

  for account in root greetd alpenglow messagebus; do
    awk -F: -v name="${account}" '$1 == name { count++; locked = $2 == "!" } END { exit !(count == 1 && locked) }' \
      "${ROOTFS}/etc/shadow" || problem "${account} must ship locked"
  done
  grep -q '^alpenglow:x:770:770:' "${ROOTFS}/etc/passwd" || problem 'alpenglow must use the state owner 770:770'
  grep -q '^alpenglow:x:770:' "${ROOTFS}/etc/group" || problem 'seatd requires the alpenglow group at GID 770'
  for account in greetd messagebus; do
    grep -Eq "^${account}:x:[1-9][0-9]*:[1-9][0-9]*:" "${ROOTFS}/etc/passwd" || problem "missing non-root ${account} user"
  done
  # Check the effective config, not just the existence of the autologin template.
  awk -F ' *= *' '
    /^\[/ { section = $0; next }
    NF == 2 { config[section, $1] = $2 }
    END {
      exit !(config["[terminal]", "vt"] == "1" &&
        config["[default_session]", "user"] == "\"alpenglow\"" &&
        config["[default_session]", "command"] == "\"/usr/local/bin/alpenglow-session-start\"" &&
        config["[initial_session]", "user"] == "\"alpenglow\"" &&
        config["[initial_session]", "command"] == "\"/usr/local/bin/alpenglow-session-start\"")
    }' "${ROOTFS}/etc/greetd/config.toml" || problem '/etc/greetd/config.toml must start and restart the alpenglow session on VT1'
fi

if [ -n "${problems}" ]; then
  printf 'check-release-rootfs: %s image does not match editions.toml:\n%s' "${ALPENGLOW_SKU}" "${problems}" >&2
  exit 1
fi
printf 'check-release-rootfs: %s ok\n' "${ALPENGLOW_SKU}"
