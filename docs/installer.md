# Installer (desktop base)

`alpenglow-install-gui` writes the Alpenglow disk image (`.img` or `.img.zst`) to a disk. It is
built with [crepuscularity](https://github.com/tschk/crepuscularity) (`view!` templates on
GPUI) and follows Calamares' page flow, trimmed to what an image-based installer can do:

| Page | What it does |
|------|--------------|
| Welcome | Requirement checks: image readable, disks present, running as root |
| Disk | Pick the target; disks in use are shown with the reason and cannot be chosen |
| Summary | Review the image, disk and erase warning. Type the exact device name, such as `vda`, to enable **Install**. |
| Install | Writes, then reads the disk back and checks it, with live progress |
| Finish | Result, and Restart |

Back and Quit are hidden while the image is being written.

The look is the repo's near-black mono theme with a slight Dracula accent.

The x86_64 and aarch64 desktop live ISOs start the wizard in Cage. The live boot service
links the packaged disk image to `/run/alpenglow/alpenglow.img.zst` after mounting `/run`.
The installed system starts its normal desktop without the live image or wizard.

## Safety

- **Choose a whole disk in the GUI.** A command-line target cannot preselect a disk. If the window
  cannot open, the GUI exits with an error and leaves the disk untouched. After you choose a disk,
  the installer opens it exclusively and checks its identity, including Linux `diskseq`, against
  your selection. It keeps the same device open through verification and GPT relocation.
- **In-use disks are refused.** `/proc/self/mountinfo` is resolved to whole disks through sysfs
  (partitions, device-mapper/RAID, multi-device filesystems). Any disk with a mounted filesystem
  is blocked, and so is the disk holding the installer image. The check runs again right before
  writing.
- **The installer writes the image it checked.** It makes a private compressed copy in the
  temporary directory. Leave enough space for that copy. Before writing, it checks the disk's
  logical sector size (512 bytes), the protective MBR, both GPT headers and entry tables,
  partition bounds, and the decompressed size against disk capacity. These checks do not
  authenticate the image.
- **The write is verified.** The image is hashed (SHA-256) while it is written, then the disk is
  re-read and compared. The page cache is dropped first (`posix_fadvise(DONTNEED)`, and
  `BLKFLSBUF` on block devices): udev/blkid often keep a device open, and then a naive read-back
  returns what was just written rather than what the media holds. `tests/loop_verify.rs` proves
  this on a real loop device and fails if the cache drop is removed.
- **The backup GPT moves to the end of a larger disk** after verification. `gpt.rs` checks the
  primary header and entry checksums and requires space beyond the image for the new backup.
  It leaves the old backup in place if there is too little extra space to move it safely.
- **"Done" means on the device**: the writer flushes and `fsync`s.

## Not in the base installer

Locale and keyboard pages are not planned for now. The **users** page and **partitioning** belong
to the desktop-full installer, and will be implemented directly in Rust (no blivet/libblockdev
dependency, to keep the live image lean).

## Testing without risking a disk

Never test against a real disk. Use a disposable Linux VM with a blank virtual disk and no
host disks attached. Run `alpenglow-install-gui image.img.zst` inside the VM. Select the blank
disk on **Disk** and type its name on **Summary**. The GUI does not list loop devices.

In CI, `rust-core` checks disk safety on disposable loop devices. `installer-gui` builds
and tests the GUI and checks the libraries in the live image. `installer-gui-aarch64` tests
the musl build under a headless compositor. The desktop QEMU workflow boots each architecture's
disk and live ISO under UEFI. It checks the live screenshot for the installer welcome page
and saves both guests' serial logs. The boot check does not write to an installation target.
