//! Verification must read the device, not the page cache of what was just written. Needs root
//! and losetup, so CI runs this explicitly under sudo and fails if setup is unavailable.

#![cfg(target_os = "linux")]

use alpenglow_installer::{install_image_verified, verify_written};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::Command;

struct LoopDevice(PathBuf);

impl LoopDevice {
    fn attach(backing: &std::path::Path) -> Option<Self> {
        let output = Command::new("losetup")
            .args(["-f", "--show"])
            .arg(backing)
            .output()
            .ok()?;
        output.status.success().then(|| {
            Self(PathBuf::from(
                String::from_utf8_lossy(&output.stdout).trim().to_string(),
            ))
        })
    }
}

impl Drop for LoopDevice {
    fn drop(&mut self) {
        let _ = Command::new("losetup").arg("-d").arg(&self.0).status();
    }
}

#[test]
#[ignore = "requires root and a disposable Linux loop device"]
fn verification_notices_corruption_on_the_device_behind_the_page_cache() {
    let dir = tempfile::tempdir().unwrap();
    let backing = dir.path().join("backing.img");
    fs::write(&backing, vec![0u8; 16 * 1024 * 1024]).unwrap();
    let device = LoopDevice::attach(&backing).expect("could not set up a disposable loop device");

    // udev/blkid often keep a block device open; the kernel then keeps its page cache across our
    // writer closing, so a read-back would see what we wrote rather than what the media holds.
    let _holder = File::open(&device.0).unwrap();

    let data: Vec<u8> = (0..8 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
    let source = dir.path().join("source.img");
    fs::write(&source, &data).unwrap();
    install_image_verified(&source, &device.0, false, |_| {}).unwrap();

    // Flip one byte of the backing store without going through the loop device.
    let offset = 5 * 1024 * 1024;
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&backing)
        .unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    let mut byte = [0u8; 1];
    file.read_exact(&mut byte).unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.write_all(&[byte[0] ^ 0xFF]).unwrap();
    file.sync_all().unwrap();

    let digest = Sha256::digest(&data);
    let err = verify_written(&device.0, data.len() as u64, &digest, |_| {}).unwrap_err();
    assert!(err.to_string().contains("differs from the image"), "{err}");
}

#[test]
#[ignore = "requires sgdisk, root and a disposable Linux loop device"]
fn confirmed_install_moves_the_verified_backup_to_the_end_of_the_disk() {
    use alpenglow_installer::{
        gpt::GptOutcome, inspect_install_disk, install_image_to_disk_verified, InstallPhase,
    };

    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("release.img");
    File::create(&image).unwrap().set_len(8 << 20).unwrap();
    assert!(Command::new("sgdisk")
        .args(["-o", "-n", "1:2048:8191"])
        .arg(&image)
        .status()
        .unwrap()
        .success());
    let compressed = dir.path().join("release.img.zst");
    fs::write(
        &compressed,
        zstd::stream::encode_all(File::open(&image).unwrap(), 1).unwrap(),
    )
    .unwrap();
    let backing = dir.path().join("target.img");
    File::create(&backing).unwrap().set_len(16 << 20).unwrap();
    let device = LoopDevice::attach(&backing).expect("could not set up a disposable loop device");
    let disk = inspect_install_disk(&device.0).unwrap();
    let name = device.0.file_name().unwrap().to_str().unwrap();

    // Corrupt sector zero alone. Neither the GPT headers nor their CRCs cover it.
    let before = fs::read(&device.0).unwrap();
    let mut mbr = [0; 512];
    File::open(&image).unwrap().read_exact(&mut mbr).unwrap();
    let mut editor = OpenOptions::new().write(true).open(&image).unwrap();
    editor.write_all(&[0; 512]).unwrap();
    let error = install_image_to_disk_verified(&image, &disk, name, |_| {
        panic!("an invalid MBR must not start a write")
    })
    .unwrap_err();
    assert!(error.to_string().contains("protective MBR"), "{error}");
    assert_eq!(fs::read(&device.0).unwrap(), before);
    editor.rewind().unwrap();
    editor.write_all(&mbr).unwrap();

    for (source, offset) in [(&image, 512), (&compressed, 0)] {
        // Change the same inode without changing its length just after preflight.
        let mut changed = false;
        let installed = install_image_to_disk_verified(source, &disk, name, |progress| {
            if progress.phase == InstallPhase::Writing && progress.written == 0 {
                let mut editor = OpenOptions::new().write(true).open(source).unwrap();
                editor.seek(SeekFrom::Start(offset)).unwrap();
                editor.write_all(&[0; 8]).unwrap();
                changed = true;
            }
        })
        .unwrap();
        assert!(changed);
        assert_eq!(
            installed,
            (
                8 << 20,
                GptOutcome::Moved {
                    from_lba: 16383,
                    to_lba: 32767
                }
            )
        );
        let check = Command::new("sgdisk")
            .arg("-v")
            .arg(&device.0)
            .output()
            .unwrap();
        let report = String::from_utf8_lossy(&check.stdout);
        // sgdisk can recover from the other GPT copy and report success with a warning.
        assert!(
            check.status.success()
                && check.stderr.is_empty()
                && report.contains("No problems found"),
            "{}: {report}\n{}",
            source.display(),
            String::from_utf8_lossy(&check.stderr)
        );
    }
}
