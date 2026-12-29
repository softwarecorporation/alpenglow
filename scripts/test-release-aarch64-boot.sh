#!/bin/sh
# Boot the shipped media, not a host kernel with a separately supplied initrd.
set -eu

if [ "$#" -ne 2 ] || [ ! -s "$1" ] || [ ! -s "$2" ]; then
  echo "usage: ALPENGLOW_EDITION=fast|potato|internet $0 disk.img.zst live.iso" >&2
  exit 2
fi
case "${ALPENGLOW_EDITION:-}" in
  fast|potato|internet) ;;
  *) echo 'expected an aarch64 appliance edition' >&2; exit 2 ;;
esac

firmware=${AARCH64_EFI_FIRMWARE:-}
if [ -z "$firmware" ]; then
  for firmware in /usr/share/qemu-efi-aarch64/QEMU_EFI.fd /usr/share/AAVMF/AAVMF_CODE.fd; do
    [ ! -s "$firmware" ] || break
  done
fi
[ -s "$firmware" ] || { echo "missing aarch64 UEFI firmware: $firmware" >&2; exit 1; }
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT HUP INT TERM
zstd -dc -- "$1" > "$tmp/disk.img"

boot() {
  medium=$1
  shift
  log="$tmp/$medium.log"
  status=0
  timeout 180 qemu-system-aarch64 -machine virt -cpu cortex-a72 -m 2048 -smp 2 \
    -bios "$firmware" -display none -monitor none -serial stdio -no-reboot -nic none \
    "$@" > "$log" 2>&1 || status=$?
  if [ "$status" -ne 124 ] || grep -Fq 'Kernel panic' "$log" ||
     ! grep -Fq '[  OK  ] boot' "$log" || ! grep -Fq 'login:' "$log" ||
     { [ "$medium" = iso ] && ! grep -Fq '[  OK  ] live-installer' "$log"; } ||
     { [ "$ALPENGLOW_EDITION" != fast ] && ! grep -Fq '[  OK  ] state-mount' "$log"; }; then
    echo "aarch64 $ALPENGLOW_EDITION $medium did not reach login (QEMU status: $status)" >&2
    tail -n 150 "$log" >&2
    exit 1
  fi
  echo "aarch64 $ALPENGLOW_EDITION $medium: UEFI boot reached dinit and serial login"
}

boot disk -drive "if=virtio,format=raw,snapshot=on,file=$tmp/disk.img"
boot iso -device virtio-scsi-pci,id=scsi \
  -drive "if=none,id=live,media=cdrom,format=raw,readonly=on,file=$2" \
  -device scsi-cd,drive=live,bus=scsi.0
