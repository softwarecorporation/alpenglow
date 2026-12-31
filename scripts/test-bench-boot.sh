#!/bin/sh
# Exercise boot benchmark outcomes without launching a real VM.
set -eu

ROOT_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT INT TERM
mkdir -p "${TMP_DIR}/scripts/lib" "${TMP_DIR}/bin" \
  "${TMP_DIR}/build/native" "${TMP_DIR}/build/cross/aarch64"
cp "${ROOT_DIR}/scripts/bench-boot.sh" "${ROOT_DIR}/scripts/bench-boot-aarch64.sh" "${TMP_DIR}/scripts/"
cp "${ROOT_DIR}/scripts/lib/time-qemu-login.py" "${TMP_DIR}/scripts/lib/"
cp "${ROOT_DIR}/scripts/lib/qemu-boot-x86_64.sh" "${TMP_DIR}/scripts/lib/"
: > "${TMP_DIR}/build/native/vmlinuz"
: > "${TMP_DIR}/build/native/initramfs.cpio.gz"
: > "${TMP_DIR}/build/cross/aarch64/vmlinuz"
: > "${TMP_DIR}/build/cross/aarch64/initramfs.cpio.gz"

cat > "${TMP_DIR}/bin/fake-qemu" <<'EOF'
#!/bin/sh
case "$*" in
  '-display help') printf 'Available display backend types:\nnone\ngtk\nsdl\n'; exit 0 ;;
  *'-M none'*) exit 124 ;; # A working display stays open until timeout.
esac
printf '%s\n' "$@" > "${FAKE_QEMU_ARGS}"
case "${FAKE_QEMU_MODE}" in
  success) printf 'Alpenglow boot\nlogin:\n'; exec sleep 10 ;;
  split-login) printf 'Alpenglow boot\nlo'; sleep 0.02; printf 'gin: '; exec sleep 10 ;;
  login-exit) printf 'login:\n'; exit 0 ;;
  timeout) printf 'Alpenglow boot\n'; exec sleep 10 ;;
  no-marker) printf 'Alpenglow boot\n'; exit 0 ;;
  error) printf 'QEMU launch failed\n' >&2; exit 42 ;;
  login-error) printf 'login:\n'; exit 42 ;;
  *) exit 99 ;;
esac
EOF
chmod +x "${TMP_DIR}/bin/fake-qemu"
ln -s fake-qemu "${TMP_DIR}/bin/qemu-system-x86_64"
ln -s fake-qemu "${TMP_DIR}/bin/qemu-system-aarch64"

fail() { printf 'test-bench-boot: %s\n' "$1" >&2; exit 1; }
run() {
  script="$1"
  mode="$2"
  accel="$3"
  case "${mode}" in
    timeout) max_polls=2 ;;
    *) max_polls=20 ;;
  esac
  : > "${TMP_DIR}/args"
  env PATH="${TMP_DIR}/bin:${PATH}" FAKE_QEMU_ARGS="${TMP_DIR}/args" \
    FAKE_QEMU_MODE="${mode}" BENCH_MAX_POLLS="${max_polls}" ACCEL="${accel}" \
    sh "${TMP_DIR}/scripts/${script}" > "${TMP_DIR}/output" 2>&1
}
expect_ok() {
  run "$1" "$2" "$3" || fail "$1 $2 $3 should succeed: $(cat "${TMP_DIR}/output")"
  grep -q 'bench: ok' "${TMP_DIR}/output" || fail "$1 $2 missing success result"
  grep -q 'VM launch to login' "${TMP_DIR}/output" || fail "$1 $2 timing label"
}
expect_fail() {
  if run "$1" "$2" "$3"; then
    fail "$1 $2 $3 should fail"
  fi
  grep -q "$4" "${TMP_DIR}/output" || fail "$1 $2 wrong failure: $(cat "${TMP_DIR}/output")"
  if grep -q 'bench: ok' "${TMP_DIR}/output"; then
    fail "$1 $2 reported success on failure"
  fi
}

for script in bench-boot.sh bench-boot-aarch64.sh; do
  expect_ok "${script}" success tcg
  expect_ok "${script}" split-login tcg
  expect_ok "${script}" login-exit tcg
  expect_fail "${script}" timeout tcg 'timed out waiting for login marker'
  expect_fail "${script}" no-marker tcg 'login marker not found'
  expect_fail "${script}" error tcg 'QEMU exited with an error'
  expect_fail "${script}" login-error tcg 'QEMU exited with an error'
done

# A different edition can replace vmlinuz without removing the previous stamp.
touch -t 200101010000 "${TMP_DIR}/build/native/.kernel-fast.ok" "${TMP_DIR}/build/native/initramfs.cpio.lz4"
expect_ok bench-boot.sh success tcg
grep -Fqx "${TMP_DIR}/build/native/initramfs.cpio.gz" "${TMP_DIR}/args" || fail 'new kernel lost its current initramfs'
grep -qx 'q35,sata=off,accel=tcg' "${TMP_DIR}/args" || fail 'diskless boot probed empty SATA ports'
grep -Fq 'alpenglow.live=1' "${TMP_DIR}/args" || fail 'diskless benchmark requires state'
grep -Fq 'pci=lastbus=0' "${TMP_DIR}/args" || fail 'single-bus benchmark probed absent PCI buses'
grep -q '^virtio-net-pci,' "${TMP_DIR}/args" || fail 'benchmark NIC lacks a built-in driver'
touch "${TMP_DIR}/build/native/initramfs.cpio.lz4" "${TMP_DIR}/build/native/vmlinuz" "${TMP_DIR}/build/native/.kernel-fast.ok"
(FAST=1 MACHINE=q35 expect_ok bench-boot.sh success tcg)
grep -qx 'q35,accel=tcg' "${TMP_DIR}/args" || fail 'Fast changed the requested machine or accelerator'
if grep -Fq 'pci=lastbus' "${TMP_DIR}/args"; then fail 'custom machine lost PCI discovery'; fi
if grep -qx -- '-initrd' "${TMP_DIR}/args"; then fail 'Fast loaded the embedded initramfs twice'; fi

# The standalone launcher must boot the same files as the benchmark.
standalone() {
  env PATH="${TMP_DIR}/bin:${PATH}" FAKE_QEMU_ARGS="${TMP_DIR}/args" FAKE_QEMU_MODE=login-exit \
    QEMU_HEADLESS=1 sh "${ROOT_DIR}/system/backends/appliance/scripts/qemu.sh" "${TMP_DIR}/build/native" >/dev/null
}
standalone
grep -qx 'q35,sata=off,accel=tcg' "${TMP_DIR}/args" || fail 'launcher probed empty SATA ports'
grep -Fq 'alpenglow.live=1' "${TMP_DIR}/args" || fail 'diskless launcher requires state'
grep -Fq 'pci=lastbus=0' "${TMP_DIR}/args" || fail 'single-bus launcher probed absent PCI buses'
if grep -qx -- '-initrd' "${TMP_DIR}/args"; then fail 'launcher loaded Fast twice'; fi
KERNEL_CMDLINE='console=ttyS0 pci=lastbus=3' standalone
grep -Fxq 'console=ttyS0 pci=lastbus=3' "${TMP_DIR}/args" || fail 'launcher changed custom kernel arguments'
rm "${TMP_DIR}/build/native/.kernel-fast.ok" "${TMP_DIR}/build/native/initramfs.cpio.gz"
QEMU_ACCEL=kvm standalone
grep -qx 'host' "${TMP_DIR}/args" || fail 'standalone KVM boot hid host CPU features'
grep -q '^virtio-net-pci,' "${TMP_DIR}/args" || fail 'launcher NIC lacks a built-in driver'
grep -Fqx "${TMP_DIR}/build/native/initramfs.cpio.lz4" "${TMP_DIR}/args" || fail 'launcher missed LZ4'

graphical() (
  export PATH="${TMP_DIR}/bin:${PATH}" FAKE_QEMU_ARGS="${TMP_DIR}/args" FAKE_QEMU_MODE=login-exit
  require_cmd() { command -v "$1" >/dev/null; }
  OUT_DIR=${TMP_DIR}/build/native
  KERNEL_IMAGE=$OUT_DIR/vmlinuz INITRAMFS=$OUT_DIR/initramfs.cpio.lz4 KERNEL_VIRT_STAMP=$OUT_DIR/.kernel-virtio-gpu.ok
  GRAPHICAL=1 EFI=0 BOOT_MODE=diskless QEMU_MACHINE=q35,sata=off ACCEL=tcg MEMORY_MB=4096 QEMU_CPU=
  DISPLAY=$1 WAYLAND_DISPLAY='' QEMU_DISPLAY=$2
  . "${ROOT_DIR}/scripts/lib/qemu-boot-x86_64.sh"
  qemu_boot_x86_64 >/dev/null
)
graphical :0 ''
grep -qx gtk "${TMP_DIR}/args" || fail 'graphical boot hid an available display'
graphical '' ''
grep -qx none "${TMP_DIR}/args" || fail 'headless host cannot open a local window'
graphical :0 sdl
grep -qx sdl "${TMP_DIR}/args" || fail 'graphical boot ignored the selected display'

expect_ok bench-boot-aarch64.sh success hvf
grep -qx 'virt,accel=hvf' "${TMP_DIR}/args" || fail 'aarch64 HVF was not passed to QEMU'
expect_ok bench-boot-aarch64.sh success kvm
grep -qx 'virt,accel=kvm' "${TMP_DIR}/args" || fail 'aarch64 KVM was not passed to QEMU'
if run bench-boot-aarch64.sh success invalid; then
  fail 'unsupported aarch64 accelerator should fail'
fi
grep -q 'unsupported aarch64 accelerator' "${TMP_DIR}/output" || fail 'unsupported accelerator message'
[ ! -s "${TMP_DIR}/args" ] || fail 'unsupported accelerator launched QEMU'

printf 'test-bench-boot: ok\n'
