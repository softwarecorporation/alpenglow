pub mod gpt;
pub mod inuse;
mod tui;
pub mod wizard;

use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

#[derive(Debug)]
pub enum InstallError {
    Io(io::Error),
    InvalidTarget(String),
    Verify(String),
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InstallError::Io(err) => write!(f, "{err}"),
            InstallError::InvalidTarget(msg) => write!(f, "{msg}"),
            InstallError::Verify(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for InstallError {}

impl From<io::Error> for InstallError {
    fn from(err: io::Error) -> Self {
        InstallError::Io(err)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallRequest {
    pub source: PathBuf,
    pub target: PathBuf,
    pub allow_regular_file: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskIdentity {
    pub path: PathBuf,
    pub model: String,
    pub size_bytes: u64,
    pub removable: bool,
    kernel_name: String,
    device: u64,
    inode: u64,
    rdev: u64,
    diskseq: u64,
}

impl DiskIdentity {
    pub fn matches_confirmation(&self, confirmation: &str) -> bool {
        self.path.file_name().and_then(|name| name.to_str()) == Some(confirmation)
    }
}

#[cfg(target_os = "linux")]
fn disk_identity(path: &Path, metadata: &fs::Metadata) -> Result<DiskIdentity, InstallError> {
    use std::os::unix::fs::MetadataExt;
    if !is_block_device(metadata) {
        return Err(InstallError::InvalidTarget("not a block device".into()));
    }
    let sysfs = PathBuf::from(format!(
        "/sys/dev/block/{}:{}",
        libc::major(metadata.rdev()),
        libc::minor(metadata.rdev())
    ));
    if sysfs.join("partition").exists() {
        return Err(InstallError::InvalidTarget(
            "select a whole disk, not a partition".into(),
        ));
    }
    let number = |name: &str| -> Result<u64, InstallError> {
        let value = fs::read_to_string(sysfs.join(name))?;
        value.trim().parse().map_err(|_| {
            InstallError::InvalidTarget(format!("invalid {name} for {}", path.display()))
        })
    };
    let model = fs::read_to_string(sysfs.join("device/model"))
        .map(|value| value.trim().to_string())
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "Unknown model".into());
    let size_bytes = number("size")?
        .checked_mul(512)
        .ok_or_else(|| InstallError::InvalidTarget("disk size overflow".into()))?;
    let removable = match number("removable")? {
        0 => false,
        1 => true,
        _ => return Err(InstallError::InvalidTarget("invalid removable flag".into())),
    };
    Ok(DiskIdentity {
        path: path.to_path_buf(),
        model,
        size_bytes,
        removable,
        kernel_name: inuse::disk_name(&sysfs)
            .ok_or_else(|| InstallError::InvalidTarget(inuse::InUse::Unknown.label()))?,
        device: metadata.dev(),
        inode: metadata.ino(),
        rdev: metadata.rdev(),
        diskseq: number("diskseq")?,
    })
}

#[cfg(not(target_os = "linux"))]
fn disk_identity(_path: &Path, _metadata: &fs::Metadata) -> Result<DiskIdentity, InstallError> {
    Err(InstallError::InvalidTarget(
        "disk identity requires Linux".into(),
    ))
}

pub fn inspect_install_disk(path: &Path) -> Result<DiskIdentity, InstallError> {
    disk_identity(path, &fs::metadata(path)?)
}

enum InstallTarget<'a> {
    Path(&'a Path, bool),
    Confirmed(&'a DiskIdentity, &'a str),
}

pub fn install_image_to_disk(
    source: &Path,
    disk: &DiskIdentity,
    confirmation: &str,
) -> Result<u64, InstallError> {
    install_image_inner(
        source,
        InstallTarget::Confirmed(disk, confirmation),
        is_zstd_path(source),
        false,
        |_| {},
    )
    .map(|(bytes, _)| bytes)
}

/// Keep the confirmed device exclusively open through read-back and GPT relocation.
pub fn install_image_to_disk_verified(
    source: &Path,
    disk: &DiskIdentity,
    confirmation: &str,
    on_progress: impl FnMut(InstallProgress),
) -> Result<(u64, gpt::GptOutcome), InstallError> {
    let (bytes, mut output) = install_image_inner(
        source,
        InstallTarget::Confirmed(disk, confirmation),
        is_zstd_path(source),
        true,
        on_progress,
    )?;
    let outcome = gpt::relocate_backup_gpt(&mut output, bytes)?;
    Ok((bytes, outcome))
}

pub fn default_live_source() -> PathBuf {
    PathBuf::from("/run/alpenglow/alpenglow.img.zst")
}

pub fn parse_install_args<I, T>(args: I) -> (PathBuf, Option<PathBuf>)
where
    I: IntoIterator<Item = T>,
    T: Into<PathBuf>,
{
    let mut args = args.into_iter();
    let source = args
        .next()
        .map(Into::into)
        .unwrap_or_else(default_live_source);
    let target = args.next().map(Into::into);
    (source, target)
}

/// Parses installer argv: optional `--tui`, then optional source and target paths.
pub fn parse_installer_args<I>(args: I) -> (bool, Option<String>, PathBuf, Option<PathBuf>)
where
    I: IntoIterator<Item = OsString>,
{
    let mut tui = false;
    let mut confirm: Option<String> = None;
    let mut positionals = Vec::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--tui" {
            tui = true;
        } else if arg == "--confirm" {
            // The name the operator already read from the disk prompt. An empty
            // value, or one that is not that disk, writes nothing.
            let Some(name) = args.next() else {
                return (tui, Some(String::new()), default_live_source(), None);
            };
            confirm = Some(name.to_string_lossy().into_owned());
        } else {
            positionals.push(arg);
        }
    }
    let (source, target) = parse_install_args(positionals);
    (tui, confirm, source, target)
}

/// Shared installer entry (`alpenglow-install --tui` enables the TUI).
pub fn run_installer<I>(args: I) -> i32
where
    I: IntoIterator<Item = OsString>,
{
    run_installer_with_confirmation(args, tui::confirm_installation)
}

pub fn run_installer_with_confirmation<I, F>(args: I, confirm: F) -> i32
where
    I: IntoIterator<Item = OsString>,
    F: FnOnce(&Path, &DiskIdentity) -> Result<Option<String>, String>,
{
    let (tui, supplied, source, target) = parse_installer_args(args);
    let Some(target) = target else {
        eprintln!(
            "usage: alpenglow-install [--tui] [--confirm DISK] <source.img|source.img.zst> <target-disk>"
        );
        return 2;
    };
    let result = if tui || supplied.is_some() {
        let disk = match inspect_install_disk(&target) {
            Ok(disk) => disk,
            Err(error) => {
                eprintln!("invalid installation disk: {error}");
                return 1;
            }
        };
        let confirmed = match supplied {
            Some(name) => Ok(if name.is_empty() { None } else { Some(name) }),
            None => confirm(&source, &disk),
        };
        match confirmed {
            Ok(Some(confirmation)) => {
                // Read the written bytes back and move the backup GPT, same as the GUI.
                install_image_to_disk_verified(&source, &disk, &confirmation, |_| {})
                    .map(|(bytes, _)| bytes)
            }
            Ok(None) => {
                println!("Installation cancelled; no data written.");
                return 0;
            }
            Err(error) => {
                eprintln!("installer ui failed: {error}");
                return 1;
            }
        }
    } else {
        install_image_maybe_compressed(&source, &target, false)
    };
    match result {
        Ok(bytes) => {
            println!("wrote {bytes} bytes to {}", target.display());
            0
        }
        Err(err) => {
            eprintln!("install failed: {err}");
            1
        }
    }
}

pub fn validate_target(target: &Path, allow_regular_file: bool) -> Result<(), InstallError> {
    target_metadata(target, allow_regular_file).map(|_| ())
}

fn target_metadata(
    target: &Path,
    allow_regular_file: bool,
) -> Result<Option<fs::Metadata>, InstallError> {
    if allow_regular_file && !target.exists() {
        return Ok(None);
    }
    let metadata = fs::metadata(target)?;
    if metadata.is_file() && allow_regular_file {
        return Ok(Some(metadata));
    }
    if is_block_device(&metadata) {
        return Ok(Some(metadata));
    }
    Err(InstallError::InvalidTarget(format!(
        "refusing to write image to non-block-device target: {}",
        target.display()
    )))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallPhase {
    Writing,
    Verifying,
}

/// Bytes handled so far in the current phase and, when known, the expected total (plain image
/// size, or the decompressed size recorded in a zstd frame header). While verifying, the total
/// is always known: it is what was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstallProgress {
    pub phase: InstallPhase,
    pub written: u64,
    pub total: Option<u64>,
}

impl InstallProgress {
    /// Whole percent complete, clamped to 100; `None` when the total is unknown.
    pub fn percent(&self) -> Option<u8> {
        let total = self.total.filter(|total| *total > 0)?;
        Some((self.written.min(total).saturating_mul(100) / total) as u8)
    }
}

const COPY_BUFFER: usize = 1 << 20;
const PROGRESS_STEP: u64 = 4 << 20;

/// Decompressed size of a zstd file when its first frame header records it.
fn zstd_content_size(file: &mut File) -> io::Result<Option<u64>> {
    let mut header = [0u8; 18];
    let read = file.read(&mut header)?;
    file.seek(SeekFrom::Start(0))?;
    Ok(zstd::zstd_safe::get_frame_content_size(&header[..read])
        .ok()
        .flatten())
}

fn is_zstd_path(source: &Path) -> bool {
    source.extension().and_then(|ext| ext.to_str()) == Some("zst")
}

/// Copies `source` onto `target`, decompressing a `.zst` source, and reports progress. Flushes
/// and syncs so a successful return means the data reached the device.
pub fn install_image_with_progress<F>(
    source: &Path,
    target: &Path,
    allow_regular_file: bool,
    on_progress: F,
) -> Result<u64, InstallError>
where
    F: FnMut(InstallProgress),
{
    install_image_inner(
        source,
        InstallTarget::Path(target, allow_regular_file),
        is_zstd_path(source),
        false,
        on_progress,
    )
    .map(|(bytes, _)| bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Asks the kernel to forget cached pages of `file`, so a read-back comes from the device and
/// not from the data we just wrote. On a block device the buffer cache is flushed as well.
#[cfg(target_os = "linux")]
fn drop_cached_pages(file: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    const BLKFLSBUF: u32 = 0x1261;
    let fd = file.as_raw_fd();
    // The cache hint is best effort, but a device must be flushed before claiming verification.
    unsafe {
        libc::posix_fadvise(fd, 0, 0, libc::POSIX_FADV_DONTNEED);
    }
    if is_block_device(&file.metadata()?) && unsafe { libc::ioctl(fd, BLKFLSBUF as _, 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Re-reads the first `len` bytes of `target` (after dropping cached pages) and checks their
/// SHA-256 against `expected`.
pub fn verify_written<F>(
    target: &Path,
    len: u64,
    expected: &[u8],
    on_progress: F,
) -> Result<(), InstallError>
where
    F: FnMut(InstallProgress),
{
    verify_open_file(&mut File::open(target)?, len, expected, on_progress)
}

fn verify_open_file(
    file: &mut File,
    len: u64,
    expected: &[u8],
    mut on_progress: impl FnMut(InstallProgress),
) -> Result<(), InstallError> {
    #[cfg(target_os = "linux")]
    drop_cached_pages(file)?;
    file.seek(SeekFrom::Start(0))?;
    let verifying = |done| InstallProgress {
        phase: InstallPhase::Verifying,
        written: done,
        total: Some(len),
    };
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; COPY_BUFFER];
    let mut done = 0u64;
    let mut reported = 0u64;
    on_progress(verifying(done));
    while done < len {
        let want = (len - done).min(buffer.len() as u64) as usize;
        let read = file.read(&mut buffer[..want])?;
        if read == 0 {
            return Err(InstallError::Verify(format!(
                "Verification failed: the disk ended after {done} of {len} bytes."
            )));
        }
        hasher.update(&buffer[..read]);
        done += read as u64;
        if done - reported >= PROGRESS_STEP {
            reported = done;
            on_progress(verifying(done));
        }
    }
    let actual = hasher.finalize();
    on_progress(verifying(done));
    if actual.as_slice() != expected {
        return Err(InstallError::Verify(format!(
            "Verification failed: the data on the disk differs from the image (expected {}, read {}). The disk may be faulty.",
            hex(&expected[..expected.len().min(6)]),
            hex(&actual[..6])
        )));
    }
    Ok(())
}

/// Like [`install_image_with_progress`], then re-reads the disk and checks it against the image.
pub fn install_image_verified<F>(
    source: &Path,
    target: &Path,
    allow_regular_file: bool,
    on_progress: F,
) -> Result<u64, InstallError>
where
    F: FnMut(InstallProgress),
{
    install_image_inner(
        source,
        InstallTarget::Path(target, allow_regular_file),
        is_zstd_path(source),
        true,
        on_progress,
    )
    .map(|(bytes, _)| bytes)
}

pub fn install_image(
    source: &Path,
    target: &Path,
    allow_regular_file: bool,
) -> Result<u64, InstallError> {
    install_image_inner(
        source,
        InstallTarget::Path(target, allow_regular_file),
        false,
        false,
        |_| {},
    )
    .map(|(bytes, _)| bytes)
}

pub fn install_image_maybe_compressed(
    source: &Path,
    target: &Path,
    allow_regular_file: bool,
) -> Result<u64, InstallError> {
    install_image_with_progress(source, target, allow_regular_file, |_| {})
}

fn install_image_inner(
    source: &Path,
    target: InstallTarget<'_>,
    mut compressed: bool,
    verify: bool,
    mut on_progress: impl FnMut(InstallProgress),
) -> Result<(u64, File), InstallError> {
    let (target, allow_regular_file, expected_disk) = match target {
        InstallTarget::Path(path, allow) => (path, allow, None),
        InstallTarget::Confirmed(disk, confirmation) => {
            if !disk.matches_confirmation(confirmation) {
                return Err(InstallError::InvalidTarget(
                    "device name does not match".into(),
                ));
            }
            (disk.path.as_path(), false, Some(disk))
        }
    };
    let target_metadata = target_metadata(target, allow_regular_file)?;
    let mut input = File::open(source)?;
    let source_metadata = input.metadata()?;
    if !source_metadata.is_file() {
        return Err(InstallError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source must be a regular image file",
        )));
    }
    let is_block = target_metadata.as_ref().is_some_and(is_block_device);
    let mut options = OpenOptions::new();
    options.write(true).read(verify);
    if target_metadata.is_none() && allow_regular_file {
        options.create_new(true);
    }
    #[cfg(target_os = "linux")]
    if is_block || !allow_regular_file {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_EXCL);
    }
    #[cfg(not(target_os = "linux"))]
    if is_block {
        return Err(InstallError::InvalidTarget(
            "block device safety requires Linux".into(),
        ));
    }
    let mut output = options.open(target)?;
    let output_metadata = output.metadata()?;
    if let Some(expected) = expected_disk {
        if disk_identity(target, &output_metadata)? != *expected {
            return Err(InstallError::InvalidTarget(
                "disk identity changed; select it again".into(),
            ));
        }
        if verify {
            // Match the open device, not a /dev alias that could have changed since selection.
            if let Some(reason) = inuse::disks_in_use(source)?.get(&expected.kernel_name) {
                return Err(InstallError::InvalidTarget(reason.label()));
            }
        }
    }
    if is_block_device(&output_metadata) != is_block
        || (!is_block && !(allow_regular_file && output_metadata.is_file()))
    {
        return Err(InstallError::InvalidTarget(
            "target changed during validation".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Some(expected) = &target_metadata {
            if (expected.dev(), expected.ino(), expected.rdev())
                != (
                    output_metadata.dev(),
                    output_metadata.ino(),
                    output_metadata.rdev(),
                )
            {
                return Err(InstallError::InvalidTarget(
                    "target changed during validation".into(),
                ));
            }
        }
        if (source_metadata.dev(), source_metadata.ino())
            == (output_metadata.dev(), output_metadata.ino())
        {
            return Err(InstallError::InvalidTarget(
                "source and target are the same file or device".into(),
            ));
        }
    }
    let image_size = if is_block {
        let capacity = output.seek(SeekFrom::End(0))?;
        output.seek(SeekFrom::Start(0))?;
        // Only the confirmed GUI install promises a bootable GPT layout.
        // The generic copy and verification APIs also accept arbitrary raw data.
        let image_size = if verify && expected_disk.is_some() {
            let sector_size = gpt::logical_sector_size(&output)?;
            // An open source descriptor still permits in-place edits. Validate and write
            // the same anonymous snapshot. Keep it compressed on the live system's tmpfs.
            let mut snapshot = tempfile::tempfile()?;
            let mut original = Read::by_ref(&mut input).take(source_metadata.len());
            if compressed {
                io::copy(&mut original, &mut snapshot)?;
            } else {
                if source_metadata.len() > capacity {
                    return Err(InstallError::InvalidTarget(
                        "the image exceeds the disk size".into(),
                    ));
                }
                zstd::stream::copy_encode(&mut original, &mut snapshot, 1)?;
                compressed = true;
            }
            if original.limit() != 0
                || input.read(&mut [0])? != 0
                || input.metadata()?.modified()? != source_metadata.modified()?
            {
                return Err(InstallError::Io(io::Error::other(
                    "source image changed during preflight",
                )));
            }
            snapshot.rewind()?;
            input = snapshot;
            gpt::check_image(
                zstd::stream::Decoder::new(&mut input)?,
                capacity,
                sector_size,
            )?
        } else if compressed {
            io::copy(
                &mut zstd::stream::Decoder::new(&mut input)?,
                &mut io::sink(),
            )?
        } else {
            input.seek(SeekFrom::End(0))?
        };
        input.seek(SeekFrom::Start(0))?;
        if image_size == 0 {
            return Err(InstallError::InvalidTarget("the image is empty".into()));
        }
        if image_size > capacity {
            return Err(InstallError::InvalidTarget(format!(
                "image requires {image_size} bytes but target has {capacity} bytes"
            )));
        }
        Some(image_size)
    } else {
        output.set_len(0)?;
        None
    };
    let total = match image_size {
        Some(size) => Some(size),
        None if compressed => zstd_content_size(&mut input)?,
        None => Some(source_metadata.len()),
    };
    let mut input: Box<dyn Read> = if compressed {
        Box::new(BufReader::new(zstd::stream::Decoder::new(input)?))
    } else {
        Box::new(BufReader::new(input))
    };
    // A frame header is only a progress hint. Bound device writes by the full preflight pass.
    let mut bounded = input.by_ref().take(image_size.unwrap_or(u64::MAX));
    let mut writer = BufWriter::new(&mut output);
    let mut hasher = verify.then(Sha256::new);
    let writing = |written| InstallProgress {
        phase: InstallPhase::Writing,
        written,
        total,
    };
    let mut buffer = vec![0u8; COPY_BUFFER];
    let mut written = 0u64;
    let mut reported = 0u64;
    on_progress(writing(written));
    loop {
        let read = bounded.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        writer.write_all(&buffer[..read])?;
        if let Some(hasher) = hasher.as_mut() {
            hasher.update(&buffer[..read]);
        }
        written += read as u64;
        if written - reported >= PROGRESS_STEP {
            reported = written;
            on_progress(writing(written));
        }
    }
    if let Some(expected) = image_size {
        let mut extra = [0u8; 1];
        if written != expected || input.read(&mut extra)? != 0 {
            return Err(InstallError::Io(io::Error::other(
                "source image changed during installation",
            )));
        }
    }
    writer.flush()?;
    drop(writer);
    output.sync_all()?;
    on_progress(writing(written));
    if let Some(hasher) = hasher {
        verify_open_file(&mut output, written, &hasher.finalize(), on_progress)?;
    }
    Ok((written, output))
}

#[cfg(unix)]
fn is_block_device(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::FileTypeExt;
    metadata.file_type().is_block_device()
}

#[cfg(not(unix))]
fn is_block_device(_metadata: &fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::{tempdir, NamedTempFile};

    #[test]
    fn test_default_live_source() {
        assert_eq!(
            default_live_source(),
            PathBuf::from("/run/alpenglow/alpenglow.img.zst")
        );
    }

    #[test]
    fn test_parse_install_args_zero_args() {
        let args: Vec<&str> = vec![];
        let (source, target) = parse_install_args(args);
        assert_eq!(source, default_live_source());
        assert_eq!(target, None);
    }

    #[test]
    fn test_parse_install_args_one_arg() {
        let args = vec!["custom_source.img"];
        let (source, target) = parse_install_args(args);
        assert_eq!(source, PathBuf::from("custom_source.img"));
        assert_eq!(target, None);
    }

    #[test]
    fn test_parse_install_args_two_args() {
        let args = vec!["custom_source.img", "/dev/nvme0n1"];
        let (source, target) = parse_install_args(args);
        assert_eq!(source, PathBuf::from("custom_source.img"));
        assert_eq!(target, Some(PathBuf::from("/dev/nvme0n1")));
    }

    #[test]
    fn test_parse_install_args_three_args() {
        let args = vec!["custom_source.img", "/dev/nvme0n1", "extra_arg"];
        let (source, target) = parse_install_args(args);
        assert_eq!(source, PathBuf::from("custom_source.img"));
        assert_eq!(target, Some(PathBuf::from("/dev/nvme0n1")));
    }

    #[test]
    fn test_validate_target_new_file_allowed() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("new_file.img");

        let result = validate_target(&target, true);
        assert!(result.is_ok());
    }

    #[test]
    fn test_validate_target_existing_file_allowed() {
        let file = NamedTempFile::new().unwrap();
        let target = file.path();

        let result = validate_target(target, true);
        assert!(result.is_ok());
    }

    #[test]
    fn test_validate_target_existing_file_not_allowed() {
        let file = NamedTempFile::new().unwrap();
        let target = file.path();

        let result = validate_target(target, false);
        assert!(result.is_err());
        match result {
            Err(InstallError::InvalidTarget(msg)) => {
                assert!(msg.contains("refusing to write image to non-block-device target"));
            }
            _ => panic!("Expected InvalidTarget error"),
        }
    }

    #[test]
    fn test_validate_target_not_found_not_allowed() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("non_existent.img");

        let result = validate_target(&target, false);
        assert!(result.is_err());
        match result {
            Err(InstallError::Io(err)) => {
                assert_eq!(err.kind(), io::ErrorKind::NotFound);
            }
            _ => panic!("Expected Io error"),
        }
    }

    #[test]
    fn test_parse_installer_args_empty() {
        let args: Vec<OsString> = vec![];
        let (tui, confirm, source, target) = parse_installer_args(args);
        assert_eq!(tui, false);
        assert_eq!(confirm, None);
        assert_eq!(source, default_live_source());
        assert_eq!(target, None);
    }

    #[test]
    fn test_parse_installer_args_tui_only() {
        let args: Vec<OsString> = vec![OsString::from("--tui")];
        let (tui, confirm, source, target) = parse_installer_args(args);
        assert_eq!(tui, true);
        assert_eq!(confirm, None);
        assert_eq!(source, default_live_source());
        assert_eq!(target, None);
    }

    #[test]
    fn test_parse_installer_args_source_only() {
        let args: Vec<OsString> = vec![OsString::from("source.img")];
        let (tui, confirm, source, target) = parse_installer_args(args);
        assert_eq!(tui, false);
        assert_eq!(confirm, None);
        assert_eq!(source, PathBuf::from("source.img"));
        assert_eq!(target, None);
    }

    #[test]
    fn test_parse_installer_args_tui_and_source() {
        let args: Vec<OsString> = vec![OsString::from("--tui"), OsString::from("source.img")];
        let (tui, confirm, source, target) = parse_installer_args(args);
        assert_eq!(tui, true);
        assert_eq!(confirm, None);
        assert_eq!(source, PathBuf::from("source.img"));
        assert_eq!(target, None);
    }

    #[test]
    fn test_parse_installer_args_tui_source_target() {
        let args: Vec<OsString> = vec![
            OsString::from("--tui"),
            OsString::from("source.img"),
            OsString::from("/dev/sda"),
        ];
        let (tui, confirm, source, target) = parse_installer_args(args);
        assert_eq!(tui, true);
        assert_eq!(confirm, None);
        assert_eq!(source, PathBuf::from("source.img"));
        assert_eq!(target, Some(PathBuf::from("/dev/sda")));
    }

    #[test]
    fn test_parse_installer_args_source_tui_target() {
        let args: Vec<OsString> = vec![
            OsString::from("source.img"),
            OsString::from("--tui"),
            OsString::from("/dev/sda"),
        ];
        let (tui, confirm, source, target) = parse_installer_args(args);
        assert_eq!(tui, true);
        assert_eq!(confirm, None);
        assert_eq!(source, PathBuf::from("source.img"));
        assert_eq!(target, Some(PathBuf::from("/dev/sda")));
    }

    #[test]
    fn test_parse_installer_args_confirm_names_the_disk() {
        let args: Vec<OsString> = vec![
            OsString::from("--confirm"),
            OsString::from("vda"),
            OsString::from("source.img.zst"),
            OsString::from("/dev/vda"),
        ];
        let (tui, confirm, source, target) = parse_installer_args(args);
        assert_eq!(tui, false);
        assert_eq!(confirm.as_deref(), Some("vda"));
        assert_eq!(source, PathBuf::from("source.img.zst"));
        assert_eq!(target, Some(PathBuf::from("/dev/vda")));
    }

    #[test]
    fn test_parse_installer_args_confirm_without_a_name_writes_nothing() {
        let args: Vec<OsString> = vec![
            OsString::from("--confirm"),
            OsString::from("source.img"),
            OsString::from("/dev/vda"),
        ];
        let (tui, confirm, source, target) = parse_installer_args(vec![OsString::from("--confirm")]);
        assert_eq!(tui, false);
        assert_eq!(confirm.as_deref(), Some(""));
        assert_eq!(source, default_live_source());
        assert_eq!(target, None);
        let (tui, confirm, source, target) = parse_installer_args(args);
        assert_eq!(tui, false);
        assert_eq!(confirm.as_deref(), Some("source.img"));
        assert_eq!(source, PathBuf::from("/dev/vda"));
        assert_eq!(target, None);
    }

    #[test]
    fn test_run_installer_no_args() {
        let args: Vec<OsString> = vec![];
        assert_eq!(run_installer(args), 2);
    }

    #[test]
    fn test_run_installer_tui_no_target() {
        let args: Vec<OsString> = vec![OsString::from("--tui")];
        assert_eq!(
            run_installer_with_confirmation(args, |_, _| unreachable!()),
            2
        );
    }

    #[test]
    fn test_run_installer_fail_invalid_target() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.img");
        std::fs::write(&source, b"testdata").unwrap();

        let args: Vec<OsString> = vec![
            OsString::from(source.to_string_lossy().to_string()),
            OsString::from("/dev/null_does_not_exist_xyz"),
        ];
        assert_eq!(run_installer(args), 1);
    }
}
