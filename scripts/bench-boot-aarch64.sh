#!/bin/sh
# Benchmark Alpenglow aarch64 boot in QEMU (macOS arm64 HVF target).
# Expects build/cross/aarch64/{vmlinuz,initramfs.cpio.gz} from build-aarch64.sh.
set -eu

ROOT_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
BUILD_OUT="${ROOT_DIR}/build/cross/aarch64"
KERNEL="${BUILD_OUT}/vmlinuz"
INITRAMFS="${INITRAMFS:-${BUILD_OUT}/initramfs-proper.cpio.lz4}"
[ -f "${INITRAMFS}" ] || INITRAMFS="${BUILD_OUT}/initramfs-proper.cpio.gz"
[ -f "${INITRAMFS}" ] || INITRAMFS="${BUILD_OUT}/initramfs.cpio.gz"

MEMORY_MB="${MEMORY_MB:-512}"
SMP="${SMP:-2}"
ACCEL="${ACCEL:-hvf}"
MACHINE="${MACHINE:-virt}"
CPU="${CPU:-}"

fail() { echo "bench: $1" >&2; exit 1; }
case "${ACCEL}" in
  tcg|hvf|kvm) ;;
  *) fail "unsupported aarch64 accelerator: ${ACCEL} (expected tcg, hvf, or kvm)" ;;
esac
[ -f "${KERNEL}" ] || fail "kernel not found at ${KERNEL}"
[ -f "${INITRAMFS}" ] || fail "initramfs not found at ${INITRAMFS}"

echo "==> Booting Alpenglow aarch64 in QEMU (${SMP} vCPU, ${MEMORY_MB}MB, ${ACCEL}) and timing boot..."

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT INT TERM
OUTFILE="${TMP_DIR}/serial.log"

set --
stamp="${BUILD_OUT}/.kernel-aarch64.ok"
if [ ! -f "$stamp" ] || [ "$stamp" -ot "$KERNEL" ] || [ "$stamp" -ot "$INITRAMFS" ]; then
  set -- -initrd "$INITRAMFS"
fi

# Measure the host interval from VM launch to the serial login marker.
TOTAL_MS="$(python3 "${ROOT_DIR}/scripts/lib/time-qemu-login.py" "$OUTFILE" qemu-system-aarch64 \
  -M "${MACHINE},accel=${ACCEL}" \
  -cpu "${CPU:-max}" \
  -m "${MEMORY_MB}" \
  -smp "${SMP}" \
  -nographic \
  -no-reboot \
  -kernel "${KERNEL}" \
  "$@" -append "console=ttyAMA0,115200 init=/init quiet")"

echo ""
echo "=== Boot Time Benchmarks ==="
echo "  Total (VM launch to login):    ${TOTAL_MS}ms"

echo "  marker: login"
echo ""
echo "bench: ok"
