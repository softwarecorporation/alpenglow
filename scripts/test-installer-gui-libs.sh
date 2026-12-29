#!/bin/sh
# Verify the live-root glibc bundle covers the installer GUI's shared-library needs.
# Usage: test-installer-gui-libs.sh [path/to/alpenglow-install-gui] [path/to/glibc-libs]
# Uses only temp fixtures; no image builds, downloads, or guest boots.
set -eu

ROOT_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
BIN="${1:-${ROOT_DIR}/target/debug/alpenglow-install-gui}"
BUNDLE="${2:-}"
BUNDLE_SCRIPT="${ROOT_DIR}/system/backends/appliance/scripts/install-graphics-libs.sh"
BOOT_SCRIPT="${ROOT_DIR}/scripts/boot-native.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "${TMP}"' EXIT HUP INT TERM

fail() { printf 'test-installer-gui-libs: FAIL: %s\n' "$1" >&2; exit 1; }

test -f "${BIN}" || fail "missing GUI binary: ${BIN} (build with --features gui)"
command -v readelf >/dev/null 2>&1 || fail "missing: readelf"

# 1. Every direct DT_NEEDED soname must be copied by the bundle script.
needed="$(readelf -d "${BIN}" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p')"
test -n "${needed}" || fail "no NEEDED entries read from ${BIN}"
for lib in ${needed}; do
  case "${lib}" in
    ld-linux-*) continue ;;
  esac
  grep -qw -- "${lib}" "${BUNDLE_SCRIPT}" || fail "${lib} is needed by the GUI but not bundled by install-graphics-libs.sh"
done

# 1b. Static (musl) links must name the X11 archives libxkbcommon-x11 needs (see system/installer/build.rs).
for lib in xcb-xkb xcb Xau Xdmcp; do
  grep -qF "\"${lib}\"" "${ROOT_DIR}/system/installer/build.rs" || fail "build.rs does not link ${lib} for static musl GUI builds"
done

# 2. The Debian packages providing the X11 xkb libs must be installed in the bundle build.
grep -qw libxkbcommon-x11-0 "${BUNDLE_SCRIPT}" || fail "libxkbcommon-x11-0 not installed by bundle script"
grep -qw libxcb-xkb1 "${BUNDLE_SCRIPT}" || fail "libxcb-xkb1 not installed by bundle script"

# 3. boot-native.sh must rebuild a cached bundle that lacks those libs.
extract_cache_check() {
  sed -n '/graphics-backend" 2>\/dev\/null/,/; then$/p' "${BOOT_SCRIPT}"
}
check="$(extract_cache_check)"
for lib in libxkbcommon-x11.so.0 libxcb-xkb.so.1; do
  printf '%s\n' "${check}" | grep -qF "${lib}" || fail "boot-native.sh cache check ignores ${lib}"
done

# Simulate the cache condition against an old-style and a refreshed bundle.
cache_stale() {
  dir="$1"
  [ ! -f "${dir}/lib/x86_64-linux-gnu/libvulkan.so.1" ] ||
    [ ! -f "${dir}/lib/x86_64-linux-gnu/libxkbcommon-x11.so.0" ] ||
    [ ! -f "${dir}/lib/x86_64-linux-gnu/libxcb-xkb.so.1" ]
}
mkdir -p "${TMP}/old/lib/x86_64-linux-gnu" "${TMP}/new/lib/x86_64-linux-gnu"
touch "${TMP}/old/lib/x86_64-linux-gnu/libvulkan.so.1" "${TMP}/new/lib/x86_64-linux-gnu/libvulkan.so.1" \
  "${TMP}/new/lib/x86_64-linux-gnu/libxkbcommon-x11.so.0" "${TMP}/new/lib/x86_64-linux-gnu/libxcb-xkb.so.1"
cache_stale "${TMP}/old" || fail "pre-fix bundle cache would not be rebuilt"
! cache_stale "${TMP}/new" || fail "refreshed bundle cache would be rebuilt needlessly"

# 4. Loader check: a root laid out like the live root (no LD_LIBRARY_PATH, no ld.so.cache)
#    must resolve every library through the loader's own search path. Needs root for chroot.
if [ -n "${BUNDLE}" ]; then
  [ -f "${BUNDLE}/lib64/ld-linux-x86-64.so.2" ] || fail "missing loader in ${BUNDLE}"
  root="${TMP}/live"
  mkdir -p "${root}/usr/bin"
  cp -a "${BUNDLE}/lib" "${BUNDLE}/lib64" "${root}/"
  cp "${BIN}" "${root}/usr/bin/alpenglow-install-gui"
  list_deps() {
    env -u LD_LIBRARY_PATH chroot "${root}" /lib64/ld-linux-x86-64.so.2 --inhibit-cache --list "$1" 2>&1
  }
  # The Wayland-only wizard needs xkbcommon, but the linker can drop the X11
  # adapter. Check the adapter's own dependency chain independently.
  for elf in /usr/bin/alpenglow-install-gui /lib/x86_64-linux-gnu/libxkbcommon-x11.so.0; do
    out="$(list_deps "${elf}")" || fail "loader could not list ${elf}: ${out}"
    printf '%s\n' "${out}"
    case "${out}" in
      *"not found"*) fail "unresolved libraries in live-root layout: ${out}" ;;
    esac
  done
  # And prove the check is meaningful: dropping the xkb libs must make it fail.
  rm "${root}/lib/x86_64-linux-gnu/libxcb-xkb.so.1"
  out="$(list_deps /lib/x86_64-linux-gnu/libxkbcommon-x11.so.0)" && fail 'loader accepted missing libxcb-xkb'
  case "${out}" in *libxcb-xkb.so.1*) ;; *) fail "unexpected X11 loader failure: ${out}" ;; esac
  rm "${root}/lib/x86_64-linux-gnu/libxkbcommon.so.0"
  out="$(list_deps /usr/bin/alpenglow-install-gui)" && fail 'loader accepted missing libxkbcommon'
  case "${out}" in *libxkbcommon.so.0*) ;; *) fail "unexpected GUI loader failure: ${out}" ;; esac
else
  printf 'test-installer-gui-libs: static checks only (pass the glibc-libs directory to test the loader)\n'
fi

printf 'test-installer-gui-libs: ok\n'
