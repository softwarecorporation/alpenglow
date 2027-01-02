use alpenglow_installer::{
    default_live_source, install_image, install_image_maybe_compressed, parse_install_args,
    parse_installer_args, validate_target, InstallError,
};
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires two disposable loop devices; run scripts/test-installer-disk-safety.sh"]
fn confirmed_disk_identity_is_checked_before_writing() {
    use alpenglow_installer::{
        inspect_install_disk, install_image_to_disk, install_image_to_disk_verified,
    };
    use std::io::Read;
    use std::os::unix::fs::symlink;

    let first = PathBuf::from(std::env::var_os("ALPENGLOW_TEST_DISK").unwrap());
    let second = PathBuf::from(std::env::var_os("ALPENGLOW_TEST_OTHER_DISK").unwrap());
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img");
    let alias = dir.path().join("chosen-disk");
    fs::write(&source, b"confirmed image").unwrap();
    symlink(&first, &alias).unwrap();
    let identity = inspect_install_disk(&alias).unwrap();
    let read_prefix = |disk: &PathBuf| {
        let mut bytes = [0; 15];
        fs::File::open(disk)
            .unwrap()
            .read_exact(&mut bytes)
            .unwrap();
        bytes
    };
    let first_before = read_prefix(&first);
    let second_before = read_prefix(&second);

    assert!(install_image_to_disk(&source, &identity, "wrong-name").is_err());
    assert!(install_image_to_disk_verified(&source, &identity, "wrong-name", |_| {}).is_err());
    assert_eq!(read_prefix(&first), first_before);
    fs::remove_file(&alias).unwrap();
    symlink(&second, &alias).unwrap();
    let error = install_image_to_disk(&source, &identity, "chosen-disk").unwrap_err();
    assert!(
        error.to_string().contains("disk identity changed"),
        "{error}"
    );
    let error =
        install_image_to_disk_verified(&source, &identity, "chosen-disk", |_| {}).unwrap_err();
    assert!(
        error.to_string().contains("disk identity changed"),
        "{error}"
    );
    assert_eq!(read_prefix(&second), second_before);

    fs::remove_file(&alias).unwrap();
    symlink(&first, &alias).unwrap();
    let error = install_image_to_disk_verified(&source, &identity, "chosen-disk", |_| {
        panic!("a truncated image must not start a write")
    })
    .unwrap_err();
    assert!(
        matches!(error, InstallError::Io(ref err) if err.kind() == std::io::ErrorKind::UnexpectedEof)
    );
    assert_eq!(read_prefix(&first), first_before);

    // The unverified copy API still accepts raw data without a partition table.
    assert_eq!(
        install_image_to_disk(&source, &identity, "chosen-disk").unwrap(),
        15
    );
    assert_eq!(&read_prefix(&first), b"confirmed image");

    let tui_source = dir.path().join("tui-source.img");
    fs::write(&tui_source, b"tui image bytes").unwrap();
    let args = || {
        [
            OsString::from("--tui"),
            tui_source.clone().into_os_string(),
            first.clone().into_os_string(),
        ]
    };
    for answer in [
        Ok(None),
        Ok(Some("wrong".into())),
        Err("UI unavailable".into()),
    ] {
        let before = read_prefix(&first);
        let cancelled = answer == Ok(None);
        let status = alpenglow_installer::run_installer_with_confirmation(args(), |_, disk| {
            assert_eq!(disk.path, first);
            assert_eq!(read_prefix(&first), before);
            answer
        });
        assert_eq!(status, if cancelled { 0 } else { 1 });
        assert_eq!(read_prefix(&first), before);
    }

    let status =
        alpenglow_installer::run_installer_with_confirmation(args(), |confirmed_source, disk| {
            assert_eq!(confirmed_source, tui_source);
            assert_eq!(disk.path, first);
            Ok(Some(
                first.file_name().unwrap().to_string_lossy().into_owned(),
            ))
        });
    assert_eq!(status, 0);
    assert_eq!(&read_prefix(&first), b"tui image bytes");

    let before = read_prefix(&second);
    let status = alpenglow_installer::run_installer_with_confirmation(
        [
            OsString::from("--tui"),
            tui_source.clone().into_os_string(),
            alias.clone().into_os_string(),
        ],
        |_, _| {
            fs::remove_file(&alias).unwrap();
            symlink(&second, &alias).unwrap();
            Ok(Some("chosen-disk".into()))
        },
    );
    assert_eq!(status, 1);
    assert_eq!(read_prefix(&second), before);
}

#[cfg(all(feature = "gui", target_os = "linux"))]
#[test]
fn unavailable_display_fails_without_using_a_command_line_target() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img");
    let target = dir.path().join("target.img");
    fs::write(&source, b"new image").unwrap();
    fs::write(&target, b"keep target").unwrap();

    let mut gui = std::process::Command::new(env!("CARGO_BIN_EXE_alpenglow-install-gui"));
    gui.env_remove("ZED_HEADLESS")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .args([&source, &target]);
    for display in [None, Some(dir.path().join("missing-wayland-socket"))] {
        if let Some(socket) = display {
            gui.env("WAYLAND_DISPLAY", socket);
        }
        let output = gui.output().unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{error}");
        assert!(error.contains("Failed to open installer window"), "{error}");
        assert!(!error.contains("install failed:"), "{error}");
        assert_eq!(fs::read(&target).unwrap(), b"keep target");
    }
}

#[test]
fn tui_rejects_invalid_targets_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img");
    let regular_target = dir.path().join("target.img");
    let missing_target = dir.path().join("missing.img");
    fs::write(&source, b"new image").unwrap();
    fs::write(&regular_target, b"keep target").unwrap();

    for target in [&regular_target, &missing_target] {
        let status = alpenglow_installer::run_installer_with_confirmation(
            [
                OsString::from("--tui"),
                source.clone().into_os_string(),
                target.clone().into_os_string(),
            ],
            |_, _| panic!("invalid targets must be rejected before confirmation"),
        );
        assert_eq!(status, 1);
    }
    assert_eq!(fs::read(&regular_target).unwrap(), b"keep target");
    assert!(!missing_target.exists());
}

#[test]
fn rejects_non_device_targets_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("disk.img");
    fs::write(&target, []).unwrap();
    let err = validate_target(&target, false).unwrap_err();
    assert!(err.to_string().contains("refusing"));
}

#[test]
fn copies_image_when_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img");
    let target = dir.path().join("target.img");
    fs::write(&source, b"alpenglow").unwrap();
    install_image(&source, &target, true).unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"alpenglow");
}

#[test]
fn rejects_source_as_target_without_truncating_it() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img");
    let alias = dir.path().join("alias.img");
    fs::write(&source, b"keep this image").unwrap();
    fs::hard_link(&source, &alias).unwrap();
    assert!(install_image(&source, &alias, true).is_err());
    assert_eq!(fs::read(&source).unwrap(), b"keep this image");
}

#[test]
fn plain_auto_install_copies_image_when_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img");
    let target = dir.path().join("target.img");
    fs::write(&source, b"alpenglow").unwrap();
    install_image_maybe_compressed(&source, &target, true).unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"alpenglow");
}

#[test]
fn zst_auto_install_decompresses_image_when_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img.zst");
    let target = dir.path().join("target.img");

    // Valid zstd compressed payload for "alpenglow-compressed-test"
    let zst_data: &[u8] = &[
        0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x58, 0xc9, 0x00, 0x00, 0x61, 0x6c, 0x70, 0x65, 0x6e, 0x67,
        0x6c, 0x6f, 0x77, 0x2d, 0x63, 0x6f, 0x6d, 0x70, 0x72, 0x65, 0x73, 0x73, 0x65, 0x64, 0x2d,
        0x74, 0x65, 0x73, 0x74, 0xc6, 0x62, 0xe6, 0x26,
    ];
    fs::write(&source, zst_data).unwrap();

    install_image_maybe_compressed(&source, &target, true).unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"alpenglow-compressed-test");
}

#[test]
fn zst_auto_install_fails_on_invalid_zst() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img.zst");
    let target = dir.path().join("target.img");

    // Invalid zstd payload
    fs::write(&source, b"not-a-zst-file").unwrap();

    let err = install_image_maybe_compressed(&source, &target, true).unwrap_err();
    assert!(err.to_string().contains("Unknown frame descriptor"));
}

#[test]
fn zst_auto_install_fails_on_invalid_target() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img.zst");
    let target = dir.path().join("target.img");
    fs::write(&target, []).unwrap();

    let err = install_image_maybe_compressed(&source, &target, false).unwrap_err();
    match err {
        InstallError::InvalidTarget(msg) => {
            assert!(msg.contains("refusing to write image to non-block-device target"));
        }
        _ => panic!("expected InvalidTarget error"),
    }
}

#[test]
fn zst_auto_install_fails_on_missing_source() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("missing.img.zst");
    let target = dir.path().join("target.img");

    let err = install_image_maybe_compressed(&source, &target, true).unwrap_err();
    match err {
        InstallError::Io(e) => {
            assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
        }
        _ => panic!("expected IO error"),
    }
}

#[test]
fn zst_auto_install_fails_on_target_open() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img.zst");

    // Valid zstd compressed payload for "alpenglow-compressed-test"
    let zst_data: &[u8] = &[
        0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x58, 0xc9, 0x00, 0x00, 0x61, 0x6c, 0x70, 0x65, 0x6e, 0x67,
        0x6c, 0x6f, 0x77, 0x2d, 0x63, 0x6f, 0x6d, 0x70, 0x72, 0x65, 0x73, 0x73, 0x65, 0x64, 0x2d,
        0x74, 0x65, 0x73, 0x74, 0xc6, 0x62, 0xe6, 0x26,
    ];
    fs::write(&source, zst_data).unwrap();

    let target = dir.path().join("missing_dir").join("target.img");

    let err = install_image_maybe_compressed(&source, &target, true).unwrap_err();
    match err {
        InstallError::Io(e) => {
            assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
        }
        _ => panic!("expected IO error"),
    }
}

#[test]
fn install_args_default_to_live_source() {
    let (source, target) = parse_install_args(Vec::<&str>::new());
    assert_eq!(source, default_live_source());
    assert_eq!(target, None);
}

#[test]
fn install_args_accept_source_and_target() {
    let (source, target) = parse_install_args(["source.img.zst", "/dev/vda"]);
    assert_eq!(source, PathBuf::from("source.img.zst"));
    assert_eq!(target, Some(PathBuf::from("/dev/vda")));
}

#[test]
fn installer_args_strip_tui_flag() {
    let (tui, confirm, source, target) = parse_installer_args([
        OsString::from("--tui"),
        OsString::from("a.img"),
        OsString::from("/dev/vdb"),
    ]);
    assert!(tui);
    assert_eq!(confirm, None);
    assert_eq!(source, PathBuf::from("a.img"));
    assert_eq!(target, Some(PathBuf::from("/dev/vdb")));
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

#[test]
fn progress_reports_monotonic_bytes_and_finishes_at_the_total() {
    use alpenglow_installer::{install_image_with_progress, InstallProgress};
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img");
    let target = dir.path().join("target.img");
    let data = pattern(9 * 1024 * 1024 + 123);
    fs::write(&source, &data).unwrap();

    let mut seen: Vec<InstallProgress> = Vec::new();
    let written =
        install_image_with_progress(&source, &target, true, |progress| seen.push(progress))
            .unwrap();

    assert_eq!(written, data.len() as u64);
    assert_eq!(fs::read(&target).unwrap(), data);
    assert!(
        seen.len() >= 3,
        "expected several updates, got {}",
        seen.len()
    );
    assert!(seen.iter().all(|p| p.total == Some(data.len() as u64)));
    assert!(seen
        .windows(2)
        .all(|pair| pair[0].written <= pair[1].written));
    assert_eq!(seen.first().unwrap().written, 0);
    let last = seen.last().unwrap();
    assert_eq!(last.written, data.len() as u64);
    assert_eq!(last.percent(), Some(100));
}

#[test]
fn progress_knows_the_decompressed_size_when_the_frame_records_it() {
    use alpenglow_installer::install_image_with_progress;
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img.zst");
    let target = dir.path().join("target.img");
    let data = pattern(5 * 1024 * 1024);
    // One-shot compression stores the content size in the frame header.
    fs::write(&source, zstd::bulk::compress(&data, 3).unwrap()).unwrap();

    let mut last = None;
    install_image_with_progress(&source, &target, true, |progress| last = Some(progress)).unwrap();

    assert_eq!(fs::read(&target).unwrap(), data);
    let last = last.unwrap();
    assert_eq!(last.total, Some(data.len() as u64));
    assert_eq!(last.percent(), Some(100));
}

#[test]
fn progress_total_is_unknown_for_streamed_zstd_but_the_data_is_intact() {
    use alpenglow_installer::install_image_with_progress;
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img.zst");
    let target = dir.path().join("target.img");
    let data = pattern(3 * 1024 * 1024);
    // Streaming compression cannot know the size up front.
    fs::write(&source, zstd::encode_all(&data[..], 3).unwrap()).unwrap();

    let mut last = None;
    install_image_with_progress(&source, &target, true, |progress| last = Some(progress)).unwrap();

    assert_eq!(fs::read(&target).unwrap(), data);
    let last = last.unwrap();
    assert_eq!(last.total, None);
    assert_eq!(last.percent(), None);
    assert_eq!(last.written, data.len() as u64);
}

#[test]
fn progress_install_still_refuses_non_block_targets_and_missing_sources() {
    use alpenglow_installer::install_image_with_progress;
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img");
    let target = dir.path().join("target.img");
    fs::write(&source, b"alpenglow").unwrap();
    fs::write(&target, b"untouched").unwrap();
    let err = install_image_with_progress(&source, &target, false, |_| {}).unwrap_err();
    assert!(err.to_string().contains("refusing"));
    assert_eq!(fs::read(&target).unwrap(), b"untouched");

    let err = install_image_with_progress(&dir.path().join("nope.img"), &target, true, |_| {})
        .unwrap_err();
    assert!(err.to_string().contains("No such file"));
}

#[test]
fn plain_install_of_a_zst_named_file_stays_a_raw_copy() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("raw.img.zst");
    let target = dir.path().join("target.img");
    fs::write(&source, b"not actually compressed").unwrap();
    install_image(&source, &target, true).unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"not actually compressed");
}

#[test]
fn percent_clamps_and_handles_zero_totals() {
    use alpenglow_installer::{InstallPhase, InstallProgress};
    let progress = |written, total| InstallProgress {
        phase: InstallPhase::Writing,
        written,
        total,
    };
    assert_eq!(progress(0, Some(100)).percent(), Some(0));
    assert_eq!(progress(50, Some(100)).percent(), Some(50));
    assert_eq!(progress(500, Some(100)).percent(), Some(100));
    assert_eq!(progress(10, Some(0)).percent(), None);
    assert_eq!(progress(10, None).percent(), None);
}

#[test]
fn verified_install_writes_then_verifies_and_reports_both_phases() {
    use alpenglow_installer::{install_image_verified, InstallPhase, InstallProgress};
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img");
    let target = dir.path().join("target.img");
    let data = pattern(6 * 1024 * 1024 + 7);
    fs::write(&source, &data).unwrap();

    let mut seen: Vec<InstallProgress> = Vec::new();
    let written = install_image_verified(&source, &target, true, |p| seen.push(p)).unwrap();

    assert_eq!(written, data.len() as u64);
    assert_eq!(fs::read(&target).unwrap(), data);
    let first_verify = seen
        .iter()
        .position(|p| p.phase == InstallPhase::Verifying)
        .expect("a verifying phase");
    assert!(seen[..first_verify]
        .iter()
        .all(|p| p.phase == InstallPhase::Writing));
    assert!(seen[first_verify..]
        .iter()
        .all(|p| p.phase == InstallPhase::Verifying));
    let last = seen.last().unwrap();
    assert_eq!(last.written, data.len() as u64);
    assert_eq!(last.total, Some(data.len() as u64));
    assert_eq!(last.percent(), Some(100));
}

#[cfg(unix)]
#[test]
fn verification_uses_the_written_file_even_if_the_target_path_changes() {
    use alpenglow_installer::{install_image_verified, InstallPhase};
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img");
    let target = dir.path().join("target.img");
    let original = dir.path().join("original.img");
    fs::write(&source, b"verified image").unwrap();

    install_image_verified(&source, &target, true, |progress| {
        if progress.phase == InstallPhase::Writing && progress.percent() == Some(100) {
            fs::rename(&target, &original).unwrap();
            fs::write(&target, b"replacement").unwrap();
        }
    })
    .unwrap();

    assert_eq!(fs::read(&original).unwrap(), b"verified image");
    assert_eq!(fs::read(&target).unwrap(), b"replacement");
}

#[test]
fn verified_install_of_zstd_checks_the_decompressed_bytes() {
    use alpenglow_installer::install_image_verified;
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img.zst");
    let target = dir.path().join("target.img");
    let data = pattern(2 * 1024 * 1024);
    fs::write(&source, zstd::encode_all(&data[..], 3).unwrap()).unwrap();
    install_image_verified(&source, &target, true, |_| {}).unwrap();
    assert_eq!(fs::read(&target).unwrap(), data);
}

fn digest_of(data: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).to_vec()
}

#[test]
fn verification_detects_a_flipped_byte() {
    use alpenglow_installer::verify_written;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("disk.img");
    let data = pattern(3 * 1024 * 1024);
    fs::write(&target, &data).unwrap();
    verify_written(&target, data.len() as u64, &digest_of(&data), |_| {}).unwrap();

    let mut corrupted = data.clone();
    corrupted[2_000_000] ^= 0x01;
    fs::write(&target, &corrupted).unwrap();
    let err = verify_written(&target, data.len() as u64, &digest_of(&data), |_| {}).unwrap_err();
    assert!(err.to_string().contains("differs from the image"), "{err}");
}

#[test]
fn verification_detects_a_disk_that_is_too_short() {
    use alpenglow_installer::verify_written;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("disk.img");
    let data = pattern(1024 * 1024);
    fs::write(&target, &data[..data.len() - 100]).unwrap();
    let err = verify_written(&target, data.len() as u64, &digest_of(&data), |_| {}).unwrap_err();
    assert!(err.to_string().contains("ended after"), "{err}");
}

#[test]
fn verification_ignores_whatever_follows_the_image_on_a_larger_disk() {
    use alpenglow_installer::verify_written;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("disk.img");
    let data = pattern(1024 * 1024);
    let mut disk = data.clone();
    disk.extend_from_slice(&[0xAA; 4096]);
    fs::write(&target, &disk).unwrap();
    verify_written(&target, data.len() as u64, &digest_of(&data), |_| {}).unwrap();
}

#[test]
fn zst_auto_install_fails_on_unopenable_target() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.img.zst");
    let target = dir.path().join("target_dir");

    // Valid zstd compressed payload for "alpenglow-compressed-test"
    let zst_data: &[u8] = &[
        0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x58, 0xc9, 0x00, 0x00, 0x61, 0x6c, 0x70, 0x65, 0x6e, 0x67,
        0x6c, 0x6f, 0x77, 0x2d, 0x63, 0x6f, 0x6d, 0x70, 0x72, 0x65, 0x73, 0x73, 0x65, 0x64, 0x2d,
        0x74, 0x65, 0x73, 0x74, 0xc6, 0x62, 0xe6, 0x26,
    ];
    fs::write(&source, zst_data).unwrap();

    // A directory target is neither a regular file nor a block device
    fs::create_dir(&target).unwrap();

    let err = install_image_maybe_compressed(&source, &target, true).unwrap_err();
    assert!(err
        .to_string()
        .contains("refusing to write image to non-block-device target"));
}
