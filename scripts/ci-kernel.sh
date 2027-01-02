#!/bin/sh
# CI: Alpenglow kernel configs against the real Linux tree.
#   ci-kernel.sh config  — graft patches/series, check per-profile options survive
#                          olddefconfig, compile fs/bcachefs only (every push)
#   ci-kernel.sh build   — full potato (minimal profile) bzImage, no initramfs, no boot
# Env: KERNEL_SRC_DIR (default /tmp/linux-ci), JOBS (default nproc), CC (e.g. "ccache gcc").
set -eu

MODE="${1:?config|build}"
REPO_ROOT="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
KCFG="${REPO_ROOT}/system/backends/appliance/kernel"
KERNEL_VER="$(grep -E '^KERNEL_VERSION="\$\{KERNEL_VERSION:-' "${REPO_ROOT}/scripts/boot-native.sh" | sed -n 's/.*KERNEL_VERSION:-\([0-9.]*\).*/\1/p')"
WORK="${KERNEL_SRC_DIR:-/tmp/linux-ci}"
JOBS="${JOBS:-$(nproc)}"
CC="${CC:-${CROSS_COMPILE:-}gcc}"

fail() { printf 'ci-kernel: %s\n' "$1" >&2; exit 1; }

mkdir -p "${WORK}"
cd "${WORK}"
if [ ! -d "linux-${KERNEL_VER}" ]; then
  tarball="linux-${KERNEL_VER}.tar.xz"
  fetched=0
  for url in \
    "https://cdn.kernel.org/pub/linux/kernel/v7.x/${tarball}" \
    "https://mirrors.edge.kernel.org/pub/linux/kernel/v7.x/${tarball}"
  do
    if curl -fsSL --retry 5 --retry-all-errors --retry-delay 2 "${url}" -o linux.tar.xz; then
      fetched=1
      break
    fi
  done
  [ "${fetched}" = "1" ] || fail "failed to download ${tarball}"
  tar -xf linux.tar.xz
  rm -f linux.tar.xz
fi
cd "linux-${KERNEL_VER}"
sh "${KCFG}/patches/apply.sh" .

# Match the boot builders' fragment order, without scripts/config re-enables,
# so a fragment that olddefconfig drops shows up here.
configure() {
  cat "${KCFG}/alpenglow-qemu-minimal.config" "${KCFG}/lz4.config" "${KCFG}/virt.config" > .config
  case "$1" in
    minimal) cat "${KCFG}/strip-down.config" "${KCFG}/minimal.config" "${KCFG}/efi.config" >> .config ;;
    desktop) cat "${KCFG}/efi.config" "${KCFG}/desktop.config" >> .config ;;
    fast) cat "${KCFG}/fast.config" >> .config ;;
  esac
  make ARCH=x86_64 CC="${CC}" olddefconfig >/dev/null
  want_y "$1" NO_HZ_IDLE HIGH_RES_TIMERS KVM_GUEST PARAVIRT_CLOCK PREEMPT PREEMPT_DYNAMIC
  grep -qx 'CONFIG_NR_CPUS=64' .config || fail "$1: expected up to 64 CPUs"
}
want_y() {
  profile="$1"; shift
  for opt in "$@"; do
    grep -q "^CONFIG_${opt}=y$" .config || fail "${profile}: CONFIG_${opt} not =y after olddefconfig"
  done
}

case "${MODE}" in
  config)
    for profile in minimal desktop; do
      configure "${profile}"
      want_y "${profile}" SWAP BLK_DEV BLK_DEV_SD VIRTIO_BLK ATA_PIIX SATA_AHCI BLK_DEV_NVME ZRAM BCACHEFS_FS NETDEVICES VIRTIO_NET
      want_y "${profile}" PCI_MSI DEFAULT_BBR DEFAULT_FQ
      ! grep -qx 'CONFIG_NTSYNC=y' .config || fail "${profile}: NTSYNC is for the hardware desktop only"
      # readme "Security": no loadable modules, so there is nothing to sign.
      ! grep -q '^CONFIG_MODULES=y$' .config || fail "${profile}: CONFIG_MODULES must stay off"
    done
    want_y desktop USB_STORAGE USB_XHCI_HCD
    cat "${KCFG}/desktop-hardware.config" >> .config
    make ARCH=x86_64 CC="${CC}" olddefconfig >/dev/null
    want_y hardware DRM_AMDGPU DRM_AMD_DC DRM_I915 DRM_XE DRM_NOUVEAU HIDRAW HID_STEAM JOYSTICK_XPAD INPUT_UINPUT \
      E1000E IGC R8169 USB_RTL8152 IA32_EMULATION COMPAT_32BIT_TIME FUTEX NTSYNC SYSVIPC IPC_NS USER_NS SECCOMP_FILTER TMPFS_XATTR \
      MT7921E RTW88 RTW88_8822CE ATH11K ATH11K_PCI MMC MMC_BLOCK MMC_SDHCI MMC_SDHCI_PCI \
      SUSPEND RTC_CLASS X86_PLATFORM_DEVICES AMD_PMC SPI \
      SND_SOC_AMD_ACP5x SND_SOC_AMD_VANGOGH_MACH SND_SOC_AMD_ACP_COMMON SND_SOC_AMD_SOF_MACH \
      SND_SOC_SOF_AMD_TOPLEVEL SND_SOC_SOF_AMD_VANGOGH HID_MULTITOUCH IIO BMI323_I2C
    grep -qx '# CONFIG_HIBERNATION is not set' .config || fail "hardware: hibernation must stay off"
    configure fast
    for opt in SWAP ZRAM BCACHEFS_FS DRM IA32_EMULATION COMPAT_32BIT_TIME NTSYNC \
      MT7921E MMC SUSPEND AMD_PMC; do
      ! grep -q "^CONFIG_${opt}=y$" .config || fail "fast: CONFIG_${opt} must stay off"
    done
    configure minimal
    ./scripts/config --disable OBJTOOL --disable STACK_VALIDATION --disable UNWINDER_ORC
    make ARCH=x86_64 CC="${CC}" olddefconfig >/dev/null
    make -j"${JOBS}" ARCH=x86_64 CC="${CC}" fs/bcachefs/ >/dev/null
    printf 'ci-kernel: config ok (bcachefs compiled for minimal)\n'
    ;;
  build)
    configure minimal
    ./scripts/config --disable OBJTOOL --disable STACK_VALIDATION --disable UNWINDER_ORC \
      --set-str INITRAMFS_SOURCE ""
    make ARCH=x86_64 CC="${CC}" olddefconfig >/dev/null
    want_y potato SWAP BLK_DEV BLK_DEV_SD ZRAM BCACHEFS_FS NETDEVICES VIRTIO_NET
    KBUILD_BUILD_TIMESTAMP=0 KBUILD_BUILD_USER=ci KBUILD_BUILD_HOST=ci \
      make -j"${JOBS}" ARCH=x86_64 CC="${CC}" bzImage >/dev/null
    printf 'ci-kernel: potato bzImage %s bytes\n' "$(stat -c%s arch/x86/boot/bzImage)"
    ;;
  *) fail "unknown mode: ${MODE}" ;;
esac
