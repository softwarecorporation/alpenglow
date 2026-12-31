#!/bin/sh
# Benchmark Alpenglow boot times in QEMU.
set -eu

ROOT_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
KERNEL="${ROOT_DIR}/build/native/vmlinuz"
OUT_DIR="${ROOT_DIR}/build/native"
# Different editions leave different codecs in the same output directory.
INITRAMFS="${OUT_DIR}/initramfs.cpio.lz4"
for file in "${OUT_DIR}/initramfs.cpio.zst" "${OUT_DIR}/initramfs.cpio.gz"; do
  if [ -f "$file" ] && { [ ! -f "$INITRAMFS" ] || [ "$file" -nt "$INITRAMFS" ]; }; then
    INITRAMFS="$file"
  fi
done
if [ "${FAST:-0}" = 1 ] && [ -r /dev/kvm ] && [ -w /dev/kvm ]; then
  ACCEL="${ACCEL:-kvm}"
fi
ACCEL="${ACCEL:-tcg}"
MEMORY_MB="${MEMORY_MB:-2048}"
SMP="${SMP:-2}"
MACHINE="${MACHINE:-q35}"
CPU="${CPU:-}"

fail() { echo "bench: $1" >&2; exit 1; }
[ -f "${KERNEL}" ] || fail "kernel not found at ${KERNEL}"
[ -f "${INITRAMFS}" ] || fail "initramfs not found at ${INITRAMFS}"

echo "==> Booting Alpenglow in QEMU (${SMP} vCPU, ${MEMORY_MB}MB, ${ACCEL}) and timing boot phases..."

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT INT TERM
OUTFILE="${TMP_DIR}/serial.log"

set --
if [ "${ACCEL}" = kvm ]; then CPU="${CPU:-host}"; fi
if [ -n "$CPU" ]; then set -- -cpu "$CPU"; fi
embedded=0
for stamp in "${OUT_DIR}/.kernel-fast.ok" "${OUT_DIR}/.kernel-minimal.ok" "${OUT_DIR}/.kernel-desktop.ok"; do
  if [ -f "$stamp" ] && [ ! "$stamp" -ot "$KERNEL" ] && [ ! "$stamp" -ot "$INITRAMFS" ]; then
    embedded=1
    break
  fi
done
if [ "$embedded" = 0 ]; then set -- "$@" -initrd "$INITRAMFS"; fi

# Measure the host interval from VM launch to the serial login marker.
TOTAL_MS="$(python3 "${ROOT_DIR}/scripts/lib/time-qemu-login.py" "$OUTFILE" qemu-system-x86_64 \
  -machine "${MACHINE},accel=${ACCEL}" \
  "$@" \
  -m "${MEMORY_MB}" \
  -smp "${SMP}" \
  -nographic \
  -no-reboot \
  -boot order=n \
  -device e1000,romfile=,netdev=net0 -netdev user,id=net0 \
  -kernel "${KERNEL}" \
  -append "quiet console=ttyS0,115200 init=/init")"

# Check which boot markers were reached.
has_marker() { grep -q "$1" "${OUTFILE}" 2>/dev/null; }

echo ""
echo "=== Boot Time Benchmarks ==="
echo "  Wall clock: ${TOTAL_MS}ms"
printf "  Total (VM launch to login):    %5sms\n" "${TOTAL_MS}"
has_marker 'Alpenglow boot' && echo "  marker: Alpenglow boot"
has_marker 'mount-filesystems' && echo "  marker: mount-filesystems"
has_marker 'shell-ttyS0' && echo "  marker: shell-ttyS0"
has_marker 'login:' && echo "  marker: login"

# Parse memory from serial log. Newer kernels print "Memory: XK/YK available"
# at boot; /proc/meminfo lines are not echoed to the console by default.
MEM_LINE="$(grep -o 'Memory: [0-9]*K/[0-9]*K available' "${OUTFILE}" 2>/dev/null | head -1)"
MEM_TOTAL="?"
MEM_FREE="?"
if [ -n "${MEM_LINE}" ]; then
  MEM_FREE="$(echo "${MEM_LINE}" | awk -F'[ /K]' '{print $2"K"}')"
  MEM_TOTAL="$(echo "${MEM_LINE}" | awk -F'[ /]' '{print $3}')"
fi

# Count files with the codec that produced the selected archive.
case "$INITRAMFS" in
  *.lz4) codec=lz4 ;;
  *.zst) codec=zstd ;;
  *.gz) codec=gzip ;;
esac
INITRAMFS_FILES="$("$codec" -dc "$INITRAMFS" 2>/dev/null | cpio -t 2>/dev/null | awk 'END { print NR ? NR : "?" }')"

echo ""
echo "=== Resource Metrics ==="
echo "  initramfs: $(du -sh "${INITRAMFS}" 2>/dev/null | awk '{print $1}' || echo "?")"
echo "  initramfs files: ${INITRAMFS_FILES}"
echo "  kernel:    $(du -shL "${KERNEL}" 2>/dev/null | awk '{print $1}' || echo "?")"
echo "  memory:    ${MEM_TOTAL} total, ${MEM_FREE} free"

echo ""
echo "bench: ok"
