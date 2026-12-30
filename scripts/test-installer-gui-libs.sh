#!/bin/sh
# Verify the cage bundle covers the dynamic musl installer GUI's shared-library needs.
# Usage: test-installer-gui-libs.sh path/to/alpenglow-install-gui path/to/cage
# Uses only temp fixtures; no image builds, downloads, or guest boots.
set -eu
export LC_ALL=C
BIN="${1:?GUI binary required}"
BUNDLE="${2:?cage directory required}"
loader=/lib/ld-musl-x86_64.so.1
gui=/usr/bin/alpenglow-install-gui
adapter=/usr/lib/libxkbcommon-x11.so.0

fail() { printf 'test-installer-gui-libs: FAIL: %s\n' "$1" >&2; exit 1; }

test -f "${BIN}" || fail "missing GUI binary: ${BIN} (build with --features gui)"
command -v readelf >/dev/null 2>&1 || fail "missing: readelf"
# Invoking the loader directly bypasses the interpreter recorded in the executable.
interp="$(readelf -lW "${BIN}" | sed -n 's/.*Requesting program interpreter: \(.*\)]/\1/p')"
[ "${interp}" = "${loader}" ] || fail "expected ${loader}, got ${interp:-no interpreter}"

# A root laid out like the live root must resolve every library through the
# loader's own search path. Needs root for chroot.
root="$(mktemp -d)"
trap 'rm -rf "${root}"' EXIT HUP INT TERM
mkdir -p "${root}/usr/bin"
cp -a "${BUNDLE}/lib" "${root}/"
cp -a "${BUNDLE}/usr/lib" "${root}/usr/"
cp "${BIN}" "${root}${gui}"
unset LD_LIBRARY_PATH LD_PRELOAD
list_deps() {
  chroot "${root}" "${loader}" --list "$1" 2>&1
}
# The Wayland-only wizard needs xkbcommon, but the linker can drop the X11
# adapter. Check the adapter's own dependency chain independently. Wayland
# and Vulkan are loaded via dlopen and won't appear in the GUI's DT_NEEDED.
for elf in "${gui}" "${adapter}" /usr/lib/libwayland-client.so.0 /usr/lib/libvulkan.so.1; do
  out="$(list_deps "${elf}")" || fail "loader could not list ${elf}: ${out}"
  printf '%s\n' "${out}"
done
# And prove the check is meaningful: dropping the xkb libs must make it fail.
rm "${root}/usr/lib/libxcb-xkb.so.1"
out="$(list_deps "${adapter}")" && fail 'loader accepted missing libxcb-xkb'
case "${out}" in *libxcb-xkb.so.1*) ;; *) fail "unexpected X11 loader failure: ${out}" ;; esac
rm "${root}/usr/lib/libxkbcommon.so.0"
out="$(list_deps "${gui}")" && fail 'loader accepted missing libxkbcommon'
case "${out}" in *libxkbcommon.so.0*) ;; *) fail "unexpected GUI loader failure: ${out}" ;; esac

printf 'test-installer-gui-libs: ok\n'
