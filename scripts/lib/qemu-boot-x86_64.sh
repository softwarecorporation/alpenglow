#!/bin/sh
# QEMU x86_64 boot for boot-native.sh / build/native artifacts.
# Expects KERNEL_IMAGE, INITRAMFS, OUT_DIR, and boot-native env (EFI, GRAPHICAL, FAST, …).
set -eu

# Different editions leave different codecs in the same output directory.
qemu_native_initramfs() {
  newest="$1/initramfs.cpio.lz4"
  for file in "$1/initramfs.cpio.zst" "$1/initramfs.cpio.gz"; do
    if [ -f "$file" ] && { [ ! -f "$newest" ] || [ "$file" -nt "$newest" ]; }; then
      newest="$file"
    fi
  done
  printf '%s\n' "$newest"
}

qemu_initramfs_embedded() {
  # Only build-kernel-fast.sh embeds an archive. Ignore stamps left by an
  # older kernel or an older build of the same edition.
  [ "$2" = "$1/initramfs.cpio.lz4" ] || return 1
  for stamp in "$1/.kernel-fast.ok" "$1/.kernel-minimal.ok" "$1/.kernel-desktop.ok"; do
    if [ -f "$stamp" ] && [ ! "$stamp" -ot "$1/vmlinuz" ] && [ ! "$stamp" -ot "$2" ]; then
      return 0
    fi
  done
  return 1
}

qemu_diskless_cmdline() {
  # This fixed machine has only bus 0. Never limit discovery on other
  # topologies or on media that can also boot real hardware.
  if [ "$1" = q35,sata=off ]; then
    printf '%s alpenglow.live=1 pci=lastbus=0\n' "$2"
  else
    printf '%s alpenglow.live=1\n' "$2"
  fi
}

qemu_ovmf_code() {
  for p in /usr/share/OVMF/OVMF_CODE.fd /usr/share/OVMF/OVMF_CODE_4M.fd /usr/share/edk2/x64/OVMF_CODE.4m.fd /usr/local/share/qemu/edk2-x86_64-code.fd /opt/homebrew/share/qemu/edk2-x86_64-code.fd /opt/homebrew/Cellar/qemu/*/share/qemu/edk2-x86_64-code.fd; do
    [ -f "$p" ] && { printf '%s\n' "$p"; return 0; }
  done
  return 1
}

qemu_ovmf_vars() {
  for p in \
    "${1%CODE.fd}VARS.fd" \
    "${1%CODE_4M.fd}VARS_4M.fd" \
    "${1%CODE.4m.fd}VARS.4m.fd" \
    "$(dirname "$1")/edk2-x86_64-vars.fd" \
    "$(dirname "$1")/edk2-i386-vars.fd" \
    /opt/homebrew/share/qemu/edk2-x86_64-vars.fd \
    /usr/share/OVMF/OVMF_VARS.fd \
    /usr/share/OVMF/OVMF_VARS_4M.fd \
    /usr/share/edk2/x64/OVMF_VARS.4m.fd; do
    [ -f "$p" ] && { printf '%s\n' "$p"; return 0; }
  done
  return 1
}

qemu_boot_x86_64() {
  require_cmd qemu-system-x86_64
  echo "→ Booting Alpenglow..."
  echo "  kernel:    ${KERNEL_IMAGE}"
  echo "  initramfs: ${INITRAMFS}"
  echo "  mode:      ${BOOT_MODE}"
  echo "  efi:       ${EFI}"
  if [ "${GRAPHICAL}" = "1" ]; then
    echo "  display:   graphical (virtio-gpu)"
  fi
  echo "  (Ctrl-A X to quit)"
  echo ""

  if [ "${GRAPHICAL}" = "1" ]; then
  # Pick a display backend available on this host
    QEMU_DISPLAY="${QEMU_DISPLAY:-}"
    if [ -z "${QEMU_DISPLAY}" ]; then
      for backend in gtk sdl cocoa; do
        if timeout 2 qemu-system-x86_64 -display ${backend},show-cursor=off -M none </dev/null >/dev/null 2>&1; then
          QEMU_DISPLAY="${backend}"
          break
        fi
      done
    fi
    QEMU_DISPLAY="${QEMU_DISPLAY:-none}"
    QEMU_OPTS="-machine ${QEMU_MACHINE},accel=${ACCEL} -m ${MEMORY_MB} -smp 2 -no-reboot"
    if [ "${QEMU_DISPLAY}" = "none" ]; then
      QEMU_OPTS="${QEMU_OPTS} -display none"
    else
      QEMU_OPTS="${QEMU_OPTS} -display ${QEMU_DISPLAY}"
    fi
    if [ -f "${KERNEL_VIRT_STAMP}" ]; then
      QEMU_OPTS="${QEMU_OPTS} -device virtio-gpu-pci"
    else
      QEMU_OPTS="${QEMU_OPTS} -vga std"
    fi
    QEMU_OPTS="${QEMU_OPTS} -chardev stdio,id=char0,mux=on,signal=off -serial chardev:char0 -mon chardev=char0"
    KERNEL_CMDLINE="console=ttyS0 console=tty0 init=/init"
  else
    QEMU_OPTS="-machine ${QEMU_MACHINE},accel=${ACCEL} -m ${MEMORY_MB} -smp 2 -nographic -no-reboot"
    KERNEL_CMDLINE="quiet console=ttyS0 init=/init"
  fi

  # These VMs have no state disk, even when booting a release archive.
  set -- -kernel "${KERNEL_IMAGE}" -append "$(qemu_diskless_cmdline "$QEMU_MACHINE" "$KERNEL_CMDLINE")" \
    -boot order=n -device virtio-net-pci,romfile=,netdev=net0 -netdev user,id=net0
  if [ "${ACCEL}" = kvm ]; then QEMU_CPU="${QEMU_CPU:-host}"; fi
  if [ -n "${QEMU_CPU}" ]; then set -- "$@" -cpu "${QEMU_CPU}"; fi
  if [ "${KERNEL_IMAGE}" != "${OUT_DIR}/vmlinuz" ] || ! qemu_initramfs_embedded "${OUT_DIR}" "${INITRAMFS}"; then
    set -- "$@" -initrd "${INITRAMFS}"
  fi

  if [ "${EFI}" = "1" ]; then
  # UEFI boot via OVMF pflash (available, but measured slower than SeaBIOS)
    OVMF_CODE="$(qemu_ovmf_code || true)"
    if [ -n "${OVMF_CODE}" ]; then
      OVMF_VARS="${OUT_DIR}/ovmf-vars.fd"
      OVMF_VARS_TEMPLATE="$(qemu_ovmf_vars "${OVMF_CODE}" || true)"
      if [ -n "${OVMF_VARS_TEMPLATE}" ]; then
        cp "${OVMF_VARS_TEMPLATE}" "${OVMF_VARS}"
      elif [ ! -f "${OVMF_VARS}" ]; then
        cp "${OVMF_CODE}" "${OVMF_VARS}" 2>/dev/null || true
      fi
      exec qemu-system-x86_64 ${QEMU_OPTS} \
        -drive if=pflash,format=raw,readonly=on,file="${OVMF_CODE}" \
        -drive if=pflash,format=raw,file="${OVMF_VARS}" "$@"
    fi
    echo "  → OVMF not found, falling back to SeaBIOS"
  fi

  # Legacy BIOS boot
  exec qemu-system-x86_64 ${QEMU_OPTS} "$@"
}
