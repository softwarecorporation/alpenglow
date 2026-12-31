#!/bin/sh
# QEMU boot for the native appliance backend.
# Expects build/native/vmlinuz and the matching initramfs.
set -eu

ROOT_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")/../../../.." && pwd)"
. "${ROOT_DIR}/scripts/lib/qemu-boot-x86_64.sh"

# Accept QEMU_DIR as optional arg for compatibility with CI callers.
QEMU_DIR="${1:-${ROOT_DIR}/build/native}"
KERNEL="${QEMU_DIR}/vmlinuz"
INITRAMFS="$(qemu_native_initramfs "$QEMU_DIR")"
MEMORY_MB="${QEMU_MEMORY_MB:-${MEMORY_MB:-2048}}"
ACCEL="${QEMU_ACCEL:-${ACCEL:-tcg}}"
HEADLESS="${QEMU_HEADLESS:-${HEADLESS:-0}}"
EFI="${QEMU_EFI:-${EFI:-0}}"
VNC="${QEMU_VNC:-}"
MACHINE=q35,sata=off
KERNEL_CMDLINE="${KERNEL_CMDLINE:-$(qemu_diskless_cmdline "$MACHINE" 'quiet console=ttyS0,115200 init=/init')}"

if [ -z "${MEMORY_MB}" ]; then
  echo "ERROR: MEMORY_MB must not be empty." >&2; exit 1
fi
case "${MEMORY_MB}" in
  *[!0-9]*) echo "ERROR: MEMORY_MB must be purely numeric." >&2; exit 1 ;;
esac

if [ -z "${HEADLESS}" ]; then
  echo "ERROR: HEADLESS must not be empty." >&2; exit 1
fi
case "${HEADLESS}" in
  *[!0-9]*) echo "ERROR: HEADLESS must be numeric (0 or 1)." >&2; exit 1 ;;
esac

if [ -z "${EFI}" ]; then
  echo "ERROR: EFI must not be empty." >&2; exit 1
fi
case "${EFI}" in
  *[!0-9]*) echo "ERROR: EFI must be numeric (0 or 1)." >&2; exit 1 ;;
esac

case "${ACCEL}" in
  *[\`\$\|\&\;\<\>\\]*) echo "ERROR: ACCEL contains invalid shell metacharacters." >&2; exit 1 ;;
esac

case "${VNC}" in
  *[\`\$\|\&\;\<\>\\]*) echo "ERROR: VNC contains invalid shell metacharacters." >&2; exit 1 ;;
esac

case "${KERNEL_CMDLINE}" in
  *[\`\$\|\&\;\<\>\\]*)
    echo "ERROR: KERNEL_CMDLINE contains potentially unsafe shell metacharacters." >&2
    exit 1
    ;;
esac

command -v qemu-system-x86_64 >/dev/null 2>&1 || { echo "missing qemu-system-x86_64"; exit 1; }
[ -f "${KERNEL}" ] || { echo "missing kernel: ${KERNEL}"; exit 1; }
[ -f "${INITRAMFS}" ] || { echo "missing initramfs: ${INITRAMFS}"; exit 1; }

set -- qemu-system-x86_64 -machine "${MACHINE},accel=${ACCEL}" -m "${MEMORY_MB}" -smp 2 -no-reboot \
  -device virtio-net-pci,romfile=,netdev=net0 -netdev user,id=net0
if [ "${ACCEL}" = kvm ]; then QEMU_CPU="${QEMU_CPU:-host}"; fi
if [ -n "${QEMU_CPU:-}" ]; then set -- "$@" -cpu "${QEMU_CPU}"; fi

if [ "${HEADLESS}" = "1" ]; then
  set -- "$@" -nographic
elif [ -n "${VNC}" ]; then
  set -- "$@" -display none -vnc "${VNC}"
  set -- "$@" -device virtio-gpu-pci -device virtio-keyboard-pci -device virtio-mouse-pci
else
  set -- "$@" --display default
  set -- "$@" -device virtio-gpu-pci -device virtio-keyboard-pci -device virtio-mouse-pci
fi

# Find OVMF firmware for EFI boot
OVMF=""
if [ "${EFI}" = "1" ]; then
  for p in /usr/share/OVMF/OVMF_CODE.fd /usr/share/edk2/x64/OVMF_CODE.4m.fd \
    /usr/local/share/qemu/edk2-x86_64-code.fd /opt/homebrew/share/qemu/edk2-x86_64-code.fd; do
    [ -f "$p" ] && { OVMF="$p"; break; }
  done
fi

set -- "$@" -kernel "${KERNEL}" -append "${KERNEL_CMDLINE}"
if ! qemu_initramfs_embedded "${QEMU_DIR}" "${INITRAMFS}"; then
  set -- "$@" -initrd "${INITRAMFS}"
fi

if [ -n "${OVMF}" ]; then
  # Try OVMF + kernel EFI stub. If firmware fails (e.g. EFI stub missing), fall through.
  if "$@" -bios "${OVMF}" 2>/dev/null; then
    exit 0
  fi
fi

# SeaBIOS / direct kernel boot (no EFI stub or OVMF unavailable)
exec "$@"
