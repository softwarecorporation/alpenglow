# Alpenglow

> [!WARNING]
> Desktop images and graphical features are unstable, testing-only, and still under active development.

General-purpose musl Linux distribution. dinit init, Oil packages.
**Boots to login in &lt;1s** on native virt (x86_64 KVM or aarch64 HVF).

Root model:
- **Immutable rootfs** — initramfs loads the complete OS into RAM from an erofs or squashfs image
- **Persistent state** — `/home`, package state, browser profiles, caches, and logs stay on disk under bcachefs-backed `/state`
- **Desktop** — a build profile layered on the immutable model, not a separate root-on-disk mode

```sh
scripts/boot-native.sh           # build + boot initramfs (QEMU)
system/backends/appliance/scripts/qemu.sh   # boot existing build
```

Platform support:
- x86_64 — `main` branch (primary target)
- aarch64 — `arch/aarch64` branch — generic UEFI disk and installer ISO for UTM, ARM servers, and UEFI-capable boards
- riscv64 — `arch/riscv64` branch — QEMU virt, OpenSBI
- Rockchip RK3566 — `board/rk3566` branch — PINE64 Quartz64

## Downloads

GitHub releases publish testing-only, unstable images under active development: live installer ISOs and compressed disk images for each edition and architecture.

| Asset | Use |
|-------|-----|
| `.iso` | Live installer. Boot it to try Alpenglow, then install from the TUI or desktop installer. |
| `.img.zst` | Compressed disk image for direct flashing or scripted installs. |
| `-wsl.tar` | WSL import rootfs for `wsl --import`. |

Release asset names use:

```sh
alpenglow-VERSION-EDITION-ARCH.iso
alpenglow-VERSION-EDITION-ARCH.img.zst
alpenglow-VERSION-standard-x86_64-wsl.tar
```

WSL import:

```powershell
wsl --import Alpenglow C:\WSL\Alpenglow alpenglow-VERSION-standard-x86_64-wsl.tar
wsl -d Alpenglow
```

Standard live ISOs use the terminal installer:

```sh
alpenglow-install --tui /run/alpenglow/alpenglow.img.zst /dev/sdX
```

Desktop live ISOs boot Alpenglowed and open the graphical installer against the same bundled image at `/run/alpenglow/alpenglow.img.zst`.

Aarch64 desktop assets use a GPT disk with a FAT32 EFI System Partition and a bcachefs state partition. They boot on generic ARM64 UEFI firmware, including UTM. Non-UEFI boards need their own firmware, device tree, and boot chain before using the same disk image.

## Quick Start

```sh
# Initramfs (diskless) mode — build + boot in QEMU
./scripts/boot-native.sh

# Custom kernel
KERNEL_BUILD=1 ./scripts/boot-native.sh
```

## Design

| Layer | Choice | Notes |
|-------|--------|-------|
| Init | dinit | Parallel dependency graph, both modes |
| Userland | toybox (838KB), oksh | Static musl for the core. The x86_64 desktop and live installer share Cage’s dynamic musl runtime for Wayland and Vulkan. |
| Package mgr | Oil | APK-compatible, standalone binary |
| Kernel | Tracks kernel.org latest stable, CONFIG_RUST=y | Appliance kernels have CONFIG_MODULES off, so the out-of-tree `alpenglow_core.ko` (system/kernel-modules) is a separate artifact that they cannot load |
| Kernel ctrl | kernelctl (Zig, 89KB) | Static, µs-scale startup |
| Network | netd (Zig), udhcpc, iwd | Zero-external-deps netd |
| Root FS | erofs/squashfs immutable image loaded into RAM. bcachefs for `/home` and mutable state |
| Desktop | Wayland + Smithay target via [Alpenglowed](https://github.com/softwarecorporation/alpenglowed) | Default graphical session. [Soliloquy](https://github.com/softwarecorporation/soliloquy) `sold` is an optional session for the internet role |
| Security | Landlock, no loadable kernel modules, immutable RAM root, locked root, key-only SSH | AppArmor and module signing are not shipped: kernels are built without module support, and AppArmor would need a parser and profiles the image does not carry |
| Audio | ALSA + PipeWire |
| Kernel | kernel.org latest stable with CONFIG_RUST=y |

## Project Layout

```
system/
  backends/
    appliance/          Primary profile (kernel configs, dinit services, scripts)
  alpenglow-ctl/        Multicall kernel/net/pressure/zram daemons (Zig)
  kernelctl-zig/        Deprecated build shim → alpenglow-ctl
  netd-zig/             Deprecated build shim → alpenglow-ctl
  oil/                  Package manager (Rust, APK-compatible)
  kernel-modules/       Rust kernel modules (alpenglow_core, alpenglow_bootstat)
  init/                 Zig init (4.8KB static, initramfs fallback)
scripts/                Build, CI, benchmark scripts
docs/                   Architecture, build, install docs
```

Kernel configs live at `system/backends/appliance/kernel/`.

## Editions

Public SKUs: `fast` (zero-overhead: FAST kernel, Zig init, no `/state` compression, snapshots or kernel policy), `potato` (small general-purpose OS), `desktop`, `internet`. Default is `potato`. `minimal` is an alias for `potato`. `standard` is `potato` plus toolchain. Matrix, aliases, and asset names: [docs/editions-and-roles.md](docs/editions-and-roles.md).

## Performance

### Diskless x86_64 startup and timers

Potato reached the serial login prompt in **365 ms** without an unused SATA controller, down from 697 ms. This is a direct kernel boot. ISO and disk boots still use their storage controllers and include bootloader time.

The [2026-12-31 run](https://github.com/softwarecorporation/alpenglow/actions/runs/52938896083) used Linux 7.4, QEMU 10.2.1 with KVM, four virtual CPUs, and 1 GiB of RAM. Each row compares two settings on the same kernel and RAM root. Values are medians and ranges across five interleaved boots per setting.

| Measurement | Control | With the change |
|---|---:|---:|
| Launch to login, empty SATA ports vs. no controller | 697 ms (659–727) | 365 ms (338–382) |
| Secondary CPU startup, KVM clock off vs. on | 184 ms (183–186) | 5.1 ms (5.0–9.0) |
| Four CPU workers, two vs. four CPUs online | 131 ms (131–133) | 67.5 ms (66.9–68.1) |
| Idle local timer interrupts per second | 2,000.03 (2,000.03–2,000.04) | 13.4 (12.4–15.4) |
| Elapsed time for a 100 µs sleep | 1,000 µs (999.8–1,000) | 164 µs (163–165) |
| 95th percentile lateness at 120 Hz | 954 µs (945–963) | 98 µs (93–135) |

The last three rows compare periodic, low-resolution timers with tickless idle and high-resolution timers on two CPUs. They measure interrupts and wakeups, not game frame rates. The times for 50 shell launches overlapped. These gains do not multiply.

To repeat the comparison on a Linux host with KVM, build Potato and run `python3 scripts/bench-kernel.py build/native/vmlinuz build/native/initramfs.cpio.lz4 --accel kvm`. The probe runs from a separate archive in memory and leaves both build files unchanged.

### Earlier software emulation results

`fast` vs `potato` measured 2026-10-28 (x86_64 kernels, QEMU TCG on an arm64 Mac, `scripts/bench-boot.sh`, n=12): `fast` median **2590 ms** to login, 5891072 B kernel with embedded initramfs, 37 MB used at login; `potato` median **3335 ms**, 9528320 B, 42 MB. Details and `/state` compression/snapshot costs: [docs/editions-and-roles.md](docs/editions-and-roles.md).

Public SKUs measured 2026-08-26 on a Cloud Agent (Linux 6.12.94+ x86_64, QEMU 8.2.2 **TCG**; nested KVM serial was empty and discarded). Full table: [docs/editions-and-roles.md](docs/editions-and-roles.md).

| SKU | Boot to login | Kernel | Initramfs |
|-----|---------------|--------|-----------|
| `potato` | **1017 ms** (`scripts/bench-boot.sh` `ACCEL=tcg MACHINE=pc`; q35 1018 ms) | 8610816 B | 3718491 B |
| FAST slim (same guest; now the `fast` SKU) | **1017 ms** median (`1016 / 1017 / 1017` pc embedded; q35 `1118 / 1017 / 1017`; `MEMORY_MB=512` `1018 / 1017 / 1016`) | 7222272 B | 2313448 B |
| `desktop` | not booted (needs Docker for alpenglowed) | not built | not built |
| `internet` | not booted (minimal kernel not rebuilt) | — | 3716444 B compose, no `sold` |

FAST slim is the potato/`FAST=1` compose with Zig `/init` (4912 B) and unused copies omitted. The 1017 ms potato boot already used that Zig `/init` (then dinit getty). Nested KVM serial was 0 bytes. RAM at login was not sampled. Historical 0.6s / 1.15s rows below are ultramarine **KVM** `FAST=1` / `BUILD_PROFILE` boots from 2026-07, not these SKU numbers.

### Oil and apk (aarch64 QEMU TCG)

| Metric | Oil | apk |
|---|---:|---:|
| Cold index refresh median | 1.845 s | 2.057 s |
| Cached `search busybox` median | 0.641 s | 1.458 s |
| Binary size | 2.15 MiB | 67.6 KiB |
| Index cache | 1.78 MiB | 2.46 MiB |

Three cold runs before the cache-format change on an Alpine 3.21 aarch64 guest under QEMU TCG (not hardware or HVF). Oil's gzip cache is 5.5x smaller than its prior 9.90 MiB raw cache. Package installation was excluded because `hello` was unavailable to both commands in this guest. Not re-run on 2026-08-25.

### Historical boot (ultramarine QEMU KVM, 2026-07 — not public SKU names)

These rows are old `BUILD_PROFILE` / `FAST=1` image boots on ultramarine (KVM, x86_64). They are **not** potato / desktop / internet SKU boots from 2026-08-25. Kept as history only.

| Image (historical name) | Boot | Initramfs | Kernel | RAM at target |
|----|------|-----------|--------|----------|
| Alpenglow `FAST=1` (Zig init) | 0.6s | 1.4K | 4.4MB | ~17MB |
| Alpenglow `BUILD_PROFILE=standard` | 1.15s | 22MB | 6.0MB | ~87MB |
| Alpenglow `BUILD_PROFILE=desktop` + Alpenglowed | 1.98s | 66MB | 6.0MB | ~253MB |
| Alpine Linux virt | 1.3s | 8.7MB | 6.5MB | ~58MB |
| Void Linux | 2.5s | 12MB | 7MB | ~80MB |
| Ubuntu Server | 15s | 40MB | 12MB | ~200MB |
| Fedora GNOME (installed root) | 7.44s | 34MB | 18MB | ~705MB |
| Manjaro XFCE (installed root) | 7.44s | 24MB | 16MB | ~477MB |
| Ubuntu GNOME (installed root) | 35.32s | 63MB | 15MB | ~198MB |

Alpenglow historical rows were five-run medians on ultramarine with KVM, 4096MB RAM, 2 vCPU. Desktop used `BUILD_PROFILE=desktop KERNEL_PROFILE=desktop GRAPHICAL=1 GRAPHICS_BACKEND=software QEMU_DISPLAY=none` (223MB rootfs, 66MB zstd initramfs, 6.0MB kernel). Fedora / Manjaro / Ubuntu desktop rows were installed package-manager roots, not live ISOs.

| Former Debian graphics payload (historical) | Size | Includes |
|--------------------------|------|----------|
| `GRAPHICS_BACKEND=software` | 175MB | lavapipe, LLVM, Z3 |
| `GRAPHICS_BACKEND=hardware` | 69MB | Intel, virtio, nouveau, gfxstream ICDs; no lavapipe/LLVM/Z3 |

The x86_64 desktop now shares Alpine libraries between Cage, Alpenglowed, the greeter and the live installer. `GRAPHICS_BACKEND=software` (default) uses Lavapipe. `hardware` selects Intel, Nouveau and virtio Vulkan drivers; Alpine does not supply the old Debian gfxstream driver. Neither bundle is part of the default `fast` image.

Desktop runtime does not ship the system LLVM/Clang compiler toolchain; use `BUILD_PROFILE=standard` (the `standard` alias) for that. `COMPILER=inauguration` selects the `../inauguration` compiler track for compiler-capable images, but it does not remove lavapipe's Mesa LLVM dependency from the graphical runtime.

### Binary size (static musl)

| Tool | Lang | Size | Notes |
|------|------|------|----------------|
| alpenglow-ctl (multicall) | Zig | 163032 B | measured 2026-08-25, Zig 0.16.0 `-Drelease=true` x86_64-linux-musl (kernelctl/netd/zram/pressure are one binary) |
| alpenglow-kernelctl | Zig | 161408 B | measured 2026-08-25, aarch64-linux-musl |
| init | Zig | 4912 B | measured 2026-08-25, `-O ReleaseSmall` x86_64 and aarch64 |
| dinit | C++ | 1.6MB | not re-measured 2026-08-25 |
| toybox | C | 838KB | not re-measured 2026-08-25 |
| alpenglow_core.ko | Rust | 9.2K | not re-measured 2026-08-25 |

## Root And Desktop Model

Alpenglow has one root model:

**Immutable rootfs** — boot from initramfs, load the OS into RAM, and keep state on a persistent bcachefs partition. `/home`, browser profiles, package state, logs, and caches bind from `/state`; the system image stays immutable. Target: potato, desktop, and internet builds; `fast` boots diskless with no optional `/state` features.

**Packages** — `oil install` puts packages under `/opt/oil`, which images bind from `/state/oil`, so installs (and Oil's database) survive reboots and are covered by `/state` snapshots. `oil system sync` repairs missing files and interrupted installs using the recorded package version. If the index no longer carries that version, sync reports the failure instead of upgrading. Packages are verified against Alpine's signing keys; `OIL_INSECURE_NO_VERIFY=1` is only for unsigned local packages.

**Upgrading Oil** — If you still have `~/.oil/installed.json` and no inventory under `/opt/oil`, review a trusted copy and remove entries for other destinations. Run `oil system import-inventory FILE` on that copy, then `oil system sync`. The import requires a file owned by the inventory owner with no group or other write access. It discards old paths, marks packages for repair, and refuses to overwrite an existing inventory.

**First boot** — root ships locked. The first console login sets its password, kept on `/state`. SSH (dropbear) is key-only. On potato and internet, add keys to `/root/.ssh/authorized_keys`; it and the host keys live on `/state` once it is mounted; the desktop image refuses root over SSH and reads `~/.ssh` instead.

**Desktop** — `BUILD_PROFILE=desktop` adds the graphical stack and [Alpenglowed](https://github.com/softwarecorporation/alpenglowed) desktop environment on top of the immutable rootfs model. It is separate from `standard`; it is not a normal root-on-disk mode. Alpenglowed is a Wayland client on Cage. Smithay `--compositor` is experimental and is not built into the image.

## Services

| Service | Status | Appliance | Desktop | Managed by |
|---------|--------|-----------|---------|------------|
| SSH (dropbear) | ✅ | ✅ | ✅ | dinit |
| NTP (chronyd) | ✅ | ✅ | ✅ | dinit |
| DNS cache (dnsmasq) | ✅ | ✅ | ✅ | dinit |
| Logging (syslogd) | partial | not in x86 images yet | ✅ | dinit |
| DHCP networking | ✅ | ✅ | ✅ | dinit |
| WiFi (iwd) | ✅ | optional | ✅ | dinit |
| Wayland + Alpenglowed | ✅ | optional | ✅ | dinit |
| Audio (PipeWire) | ✅ | optional | ✅ | dinit |
| Package manager (Oil) | ✅ | ✅ | ✅ | dinit |
| Kernel policy (kernelctl) | ✅ | ✅ | ✅ | dinit |
| Root image mount | ✅ | ✅ | ✅ | initramfs |

## Status

QEMU boot is verified. Real hardware boot has also been tested on Orange Pi 3B and Mac mini 2012.

Release **v0.1.492+** consolidates kernelctl/netd/pressurectl/zramctl into `alpenglow-ctl`, drops the `alpenglow-install-tui` wrapper (`alpenglow-install --tui`), and adds GHA disk cleanup for aarch64 desktop releases.

See [AGENTS.md](AGENTS.md) for full milestone table and [docs/](docs/) for architecture docs.
