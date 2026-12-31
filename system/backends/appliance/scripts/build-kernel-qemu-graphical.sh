#!/bin/sh
# Build x86_64 bzImage with virtio-gpu for QEMU graphical boot (Docker; works on macOS hosts).
# Usage: build-kernel-qemu-graphical.sh <out-dir> <alpenglow-repo-root>
set -eu

OUT_DIR="${1:?out-dir}"
ROOT_DIR="${2:?repo root}"
OUT_DIR="$(CDPATH='' cd -- "${OUT_DIR}" && pwd)"
ROOT_DIR="$(CDPATH='' cd -- "${ROOT_DIR}" && pwd)"
BACKEND="${ROOT_DIR}/system/backends/appliance"
# Default tracks scripts/boot-native.sh so a kernel bump only has one source of truth.
BOOT_NATIVE="${ROOT_DIR}/scripts/boot-native.sh"
KERNEL_VERSION="${KERNEL_VERSION:-$(grep -E '^KERNEL_VERSION="\$\{KERNEL_VERSION:-' "${BOOT_NATIVE}" | sed -n 's/.*KERNEL_VERSION:-\([0-9.]*\).*/\1/p')}"
KERNEL_TAR="linux-${KERNEL_VERSION}"
VMLINUZ="${OUT_DIR}/vmlinuz"
STAMP="${OUT_DIR}/.kernel-virtio-gpu.ok"
GRAPHICS_BACKEND="${GRAPHICS_BACKEND:-software}"

if [ "${KERNEL_BUILD:-0}" != "1" ] && [ -f "${VMLINUZ}" ] && grep -Fqx "${GRAPHICS_BACKEND}" "${STAMP}" 2>/dev/null; then
  echo "  kernel: ${VMLINUZ} (cached)"
  exit 0
fi

echo "→ Building kernel in Docker (Linux ${KERNEL_VERSION} + virtio-gpu)..."

docker run --rm --platform linux/amd64 \
  -e GRAPHICS_BACKEND="${GRAPHICS_BACKEND}" \
  -v "${OUT_DIR}:/out" \
  -v "${BACKEND}/kernel:/kcfg:ro" \
  debian:bookworm-slim sh -c '
    set -e
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    apt-get install -y -qq build-essential bc bison flex libssl-dev libelf-dev \
      libncurses-dev dwarves rsync kmod wget xz-utils ca-certificates lz4 >/dev/null
    cd /out
    if [ ! -d "'"${KERNEL_TAR}"'" ]; then
      wget -q "https://cdn.kernel.org/pub/linux/kernel/v7.x/'"${KERNEL_TAR}"'.tar.xz" -O k.tar.xz
      tar -xf k.tar.xz
    fi
    cd "'"${KERNEL_TAR}"'"
    sh /kcfg/patches/apply.sh .
    cp /kcfg/alpenglow-qemu-minimal.config .config
    cat /kcfg/lz4.config /kcfg/virt.config /kcfg/efi.config /kcfg/desktop.config >> .config
    if [ "${GRAPHICS_BACKEND}" = hardware ]; then
      cat /kcfg/desktop-hardware.config >> .config
    fi
    if [ "${KERNEL_UNCOMPRESSED:-0}" = "1" ]; then
      cat /kcfg/uncompressed.config >> .config 2>/dev/null || true
    fi
    if [ "${KERNEL_FASTINIT:-0}" = "1" ]; then
      cat /kcfg/fastinit.config >> .config 2>/dev/null || true
    fi
    make ARCH=x86_64 olddefconfig
    ./scripts/config --disable OBJTOOL --disable STACK_VALIDATION --disable UNWINDER_ORC 2>/dev/null || true
    make ARCH=x86_64 olddefconfig
    for option in EFI_STUB DRM_VIRTIO_GPU INPUT_EVDEV VIRTIO_INPUT VIRTIO_BLK BCACHEFS_FS \
        INOTIFY_USER PACKET RFKILL CRYPTO_USER_API_HASH CRYPTO_USER_API_SKCIPHER; do
      grep -qx "CONFIG_${option}=y" .config || { echo "missing built-in ${option}" >&2; exit 1; }
    done
    echo "→ kernel compile (first run: 10–20 min)..."
    make -j"$(nproc)" ARCH=x86_64 bzImage
    cp arch/x86/boot/bzImage /out/vmlinuz
    echo "${GRAPHICS_BACKEND}" > /out/.kernel-virtio-gpu.ok
  '

echo "  kernel: ${VMLINUZ}"
