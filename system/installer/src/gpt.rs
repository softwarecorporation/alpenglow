//! Moves the backup GPT of a freshly written disk image to the end of the (larger) disk.
//!
//! A raw image carries its backup partition table at the end of the *image*. Written onto a
//! bigger disk that leaves the backup in the middle of the disk, which Linux warns about and
//! some firmware and tools reject. This is the same fix as `sgdisk -e`, and only that: it
//! touches headers, never partitions, and checks the primary header and entries before writing.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

const SECTOR: u64 = 512;
const SIGNATURE: &[u8; 8] = b"EFI PART";
const MIN_HEADER: usize = 92;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GptOutcome {
    /// The backup header and entries now live at the end of the disk.
    Moved {
        from_lba: u64,
        to_lba: u64,
    },
    AlreadyAtEnd,
    NotGpt,
    /// Left untouched, with the reason (damaged table, nowhere safe to put it, ...).
    Skipped(String),
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn le64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn put32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

/// CRC-32 of the header with its own checksum field treated as zero.
fn header_crc(header: &[u8]) -> u32 {
    let mut copy = header.to_vec();
    put32(&mut copy, 16, 0);
    crc32fast::hash(&copy)
}

fn skipped(reason: &str) -> io::Result<GptOutcome> {
    Ok(GptOutcome::Skipped(reason.to_string()))
}

fn read_sector<T: Read + Seek>(dev: &mut T, lba: u64) -> io::Result<[u8; SECTOR as usize]> {
    let mut sector = [0u8; SECTOR as usize];
    dev.seek(SeekFrom::Start(lba * SECTOR))?;
    dev.read_exact(&mut sector)?;
    Ok(sector)
}

fn protective_mbr(mbr: &[u8; SECTOR as usize], last: u64) -> bool {
    // Release images have a single protective partition, not a hybrid MBR.
    mbr[510..] == [0x55, 0xaa]
        && mbr[446 + 4] == 0xee
        && le32(mbr, 446 + 8) == 1
        && le32(mbr, 446 + 12) == last.min(u64::from(u32::MAX)) as u32
        && mbr[462..510].iter().all(|&byte| byte == 0)
}

fn header_size(header: &[u8]) -> Result<usize, &'static str> {
    if &header[..8] != SIGNATURE {
        return Err("missing GPT header");
    }
    let size = le32(header, 12) as usize;
    if !(MIN_HEADER..=SECTOR as usize).contains(&size) {
        return Err("unsupported GPT header size");
    }
    if header_crc(&header[..size]) != le32(header, 16) {
        return Err("the GPT header checksum is wrong");
    }
    Ok(size)
}

fn table_bytes(primary: &[u8]) -> Result<u64, &'static str> {
    if le64(primary, 24) != 1 {
        return Err("the primary GPT header is not at LBA 1");
    }
    let count = u64::from(le32(primary, 80));
    let size = u64::from(le32(primary, 84));
    if !(1..=4096).contains(&count) || !(128..=4096).contains(&size) || !size.is_multiple_of(8) {
        return Err("unsupported GPT entry layout");
    }
    Ok(count * size)
}

/// Validate both tables and the entire decompressed extent before erasing a disk.
/// Alpenglow release images have a backup table immediately before the final sector.
pub(crate) fn check_image(
    mut image: impl Read,
    capacity: u64,
    sector_size: u64,
) -> io::Result<u64> {
    let invalid = |reason| io::Error::new(io::ErrorKind::InvalidData, reason);
    if sector_size != SECTOR {
        return Err(invalid("the installer requires 512-byte logical sectors"));
    }
    let mut mbr = [0u8; SECTOR as usize];
    image.read_exact(&mut mbr)?;
    let mut primary = [0u8; SECTOR as usize];
    image.read_exact(&mut primary)?;
    let size = header_size(&primary).map_err(invalid)?;
    let bytes = table_bytes(&primary).map_err(invalid)?;
    let sectors = bytes.div_ceil(SECTOR);
    let entries_lba = le64(&primary, 72);
    let first = le64(&primary, 40);
    let last = le64(&primary, 48);
    let alternate = le64(&primary, 32);
    if !protective_mbr(&mbr, alternate) {
        return Err(invalid("invalid protective MBR"));
    }
    if alternate >= capacity / SECTOR {
        return Err(invalid("the entire GPT image must fit on the disk"));
    }
    if entries_lba < 2
        || entries_lba > first.saturating_sub(sectors)
        || first > last
        || last >= alternate.saturating_sub(sectors)
    {
        return Err(invalid("invalid GPT table or usable sector range"));
    }
    // All LBAs are now bounded by the open device's capacity. Stream past
    // payload bytes without buffering the image or trusting a zstd size hint.
    let skip = |reader: &mut dyn Read, len| -> io::Result<()> {
        if io::copy(&mut reader.take(len), &mut io::sink())? != len {
            return Err(invalid("the GPT image is truncated"));
        }
        Ok(())
    };
    skip(&mut image, (entries_lba - 2) * SECTOR)?;
    let mut entries = vec![0u8; bytes as usize];
    image.read_exact(&mut entries)?;
    if crc32fast::hash(&entries) != le32(&primary, 88) {
        return Err(invalid("the GPT entries checksum is wrong"));
    }
    let mut partitions = Vec::new();
    for entry in entries.chunks_exact(le32(&primary, 84) as usize) {
        if entry[..16].iter().all(|&byte| byte == 0) {
            continue;
        }
        let start = le64(entry, 32);
        let end = le64(entry, 40);
        if start < first || start > end || end > last {
            return Err(invalid(
                "a partition lies outside the image's usable sectors",
            ));
        }
        partitions.push((start, end));
    }
    partitions.sort_unstable();
    if partitions.is_empty() || partitions.windows(2).any(|pair| pair[0].1 >= pair[1].0) {
        return Err(invalid(
            "the GPT has no partitions or overlapping partitions",
        ));
    }
    let backup_lba = alternate - sectors;
    skip(&mut image, (backup_lba - entries_lba) * SECTOR - bytes)?;
    image.read_exact(&mut entries)?;
    if crc32fast::hash(&entries) != le32(&primary, 88) {
        return Err(invalid("the backup GPT entries checksum is wrong"));
    }
    skip(&mut image, sectors * SECTOR - bytes)?;
    let mut backup = [0u8; SECTOR as usize];
    image.read_exact(&mut backup)?;
    if header_size(&backup).map_err(invalid)? != size
        || le64(&backup, 24) != alternate
        || le64(&backup, 32) != 1
        || le64(&backup, 72) != backup_lba
        || backup[40..72] != primary[40..72]
        || backup[80..92] != primary[80..92]
        || image.read(&mut [0])? != 0
    {
        return Err(invalid("the backup GPT does not match the image"));
    }
    Ok((alternate + 1) * SECTOR)
}

/// Does the work on any seekable device of `disk_len` bytes. `image_len` is how many bytes the
/// image occupies; the new backup must start beyond it.
fn relocate_with_sync<T: Read + Write + Seek>(
    dev: &mut T,
    disk_len: u64,
    image_len: u64,
    sync_backup: impl FnOnce(&T) -> io::Result<()>,
) -> io::Result<GptOutcome> {
    if disk_len < 4 * SECTOR {
        return skipped("the disk is too small");
    }
    if image_len < 2 * SECTOR || image_len > disk_len {
        return skipped("the image cannot contain a complete GPT header on this disk");
    }
    let primary = read_sector(dev, 1)?;
    if &primary[0..8] != SIGNATURE {
        return Ok(GptOutcome::NotGpt);
    }
    let header_size = match header_size(&primary) {
        Ok(size) => size,
        Err(reason) => return skipped(reason),
    };
    let entries_len = match table_bytes(&primary) {
        Ok(bytes) => bytes,
        Err(reason) => return skipped(reason),
    };
    let alternate = le64(&primary, 32);
    let mut mbr = read_sector(dev, 0)?;
    if !protective_mbr(&mbr, alternate) {
        return skipped("invalid protective MBR");
    }
    let entries_lba = le64(&primary, 72);
    let entry_size = le32(&primary, 84) as u64;
    let entries_sectors = entries_len.div_ceil(SECTOR);
    // Never read stale sectors past the verified image or multiply an unchecked LBA.
    if entries_lba < 2 || entries_lba > (image_len / SECTOR).saturating_sub(entries_sectors) {
        return skipped("the primary GPT entries lie outside the image");
    }

    let mut entries = vec![0u8; entries_len as usize];
    dev.seek(SeekFrom::Start(entries_lba * SECTOR))?;
    dev.read_exact(&mut entries)?;
    if crc32fast::hash(&entries) != le32(&primary, 88) {
        return skipped("the GPT entries checksum is wrong");
    }

    let new_last = disk_len / SECTOR - 1;
    if alternate == new_last {
        return Ok(GptOutcome::AlreadyAtEnd);
    }
    if alternate > new_last {
        return skipped("the backup GPT lies beyond the end of this disk");
    }
    let new_entries_lba = new_last - entries_sectors;
    let new_last_usable = new_entries_lba - 1;
    let used_end = entries
        .chunks_exact(entry_size as usize)
        .filter(|entry| entry[..16].iter().any(|byte| *byte != 0))
        .map(|entry| le64(entry, 40))
        .max()
        .unwrap_or(0);
    if new_last_usable < used_end {
        return skipped("a partition would cross the new backup table");
    }
    if new_entries_lba * SECTOR < image_len {
        return skipped("the new backup table would overlap the written image");
    }

    // Backup first (the area is unused), then the primary in a single sector write.
    dev.seek(SeekFrom::Start(new_entries_lba * SECTOR))?;
    dev.write_all(&entries)?;
    let mut backup = primary[..header_size].to_vec();
    put64(&mut backup, 24, new_last);
    put64(&mut backup, 32, 1);
    put64(&mut backup, 48, new_last_usable);
    put64(&mut backup, 72, new_entries_lba);
    let crc = header_crc(&backup);
    put32(&mut backup, 16, crc);
    let mut backup_sector = [0u8; SECTOR as usize];
    backup_sector[..header_size].copy_from_slice(&backup);
    dev.seek(SeekFrom::Start(new_last * SECTOR))?;
    dev.write_all(&backup_sector)?;
    // The primary must not reference a backup that is still only in the write cache.
    sync_backup(dev)?;

    let mut updated = primary;
    put64(&mut updated, 32, new_last);
    put64(&mut updated, 48, new_last_usable);
    let crc = header_crc(&updated[..header_size]);
    put32(&mut updated, 16, crc);
    dev.seek(SeekFrom::Start(SECTOR))?;
    dev.write_all(&updated)?;

    // The protective MBR should cover the disk (capped at what 32 bits can hold).
    let covered = new_last.min(u64::from(u32::MAX)) as u32;
    put32(&mut mbr, 446 + 12, covered);
    dev.seek(SeekFrom::Start(0))?;
    dev.write_all(&mbr)?;

    // Keep the stale backup: its unvalidated location can point into a partition.
    dev.flush()?;
    Ok(GptOutcome::Moved {
        from_lba: alternate,
        to_lba: new_last,
    })
}

pub(crate) fn logical_sector_size(file: &File) -> io::Result<u64> {
    // Logical sector size is 512 for regular files. Never assume that for a block device.
    if !crate::is_block_device(&file.metadata()?) {
        return Ok(SECTOR);
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(io::Error::other("block device safety requires Linux"))
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        const BLKSSZGET: u32 = 0x1268;
        let mut size: libc::c_int = 0;
        // SAFETY: BLKSSZGET writes one int to the provided pointer on this open descriptor.
        let result = unsafe { libc::ioctl(file.as_raw_fd(), BLKSSZGET as _, &mut size) };
        if result != 0 || size <= 0 {
            return Err(io::Error::other("could not determine the disk sector size"));
        }
        Ok(size as u64)
    }
}

/// Moves the backup GPT on the still-open, verified target to the end of the disk, then syncs.
pub(crate) fn relocate_backup_gpt(file: &mut File, image_len: u64) -> io::Result<GptOutcome> {
    let disk_len = file.seek(SeekFrom::End(0))?;
    let outcome = relocate_with_sync(file, disk_len, image_len, File::sync_all)?;
    file.sync_all()?;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const ENTRIES: u64 = 128;
    const ENTRY_SIZE: u64 = 128;
    const ENTRY_SECTORS: u64 = ENTRIES * ENTRY_SIZE / SECTOR;

    fn relocate_in(
        disk: &mut Cursor<&mut Vec<u8>>,
        len: u64,
        image_len: u64,
    ) -> io::Result<GptOutcome> {
        relocate_with_sync(disk, len, image_len, |_| Ok(()))
    }

    /// A valid GPT disk of `sectors` sectors with two partitions, written the way sgdisk lays it
    /// out (protective MBR, primary at LBA 1/2, backup entries then header at the end).
    fn build_gpt(sectors: u64) -> Vec<u8> {
        let mut disk = vec![0u8; (sectors * SECTOR) as usize];
        let last = sectors - 1;
        let mut entries = vec![0u8; (ENTRIES * ENTRY_SIZE) as usize];
        for (index, (first, end)) in [(2048u64, 4095u64), (4096, sectors - 40)]
            .iter()
            .enumerate()
        {
            let entry = &mut entries[index * ENTRY_SIZE as usize..][..ENTRY_SIZE as usize];
            entry[..16].copy_from_slice(&[
                0xAF, 0x3D, 0xC6, 0x0F, 0x83, 0x84, 0x72, 0x47, 0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47,
                0x7D, 0xE4,
            ]);
            entry[16..32].copy_from_slice(&[index as u8 + 1; 16]);
            put64(entry, 32, *first);
            put64(entry, 40, *end);
        }
        let make_header = |my: u64, alt: u64, entries_lba: u64| {
            let mut header = vec![0u8; 92];
            header[..8].copy_from_slice(SIGNATURE);
            put32(&mut header, 8, 0x0001_0000);
            put32(&mut header, 12, 92);
            put64(&mut header, 24, my);
            put64(&mut header, 32, alt);
            put64(&mut header, 40, 34);
            put64(&mut header, 48, last - ENTRY_SECTORS - 1);
            header[56..72].copy_from_slice(&[0x11; 16]);
            put64(&mut header, 72, entries_lba);
            put32(&mut header, 80, ENTRIES as u32);
            put32(&mut header, 84, ENTRY_SIZE as u32);
            put32(&mut header, 88, crc32fast::hash(&entries));
            let crc = header_crc(&header);
            put32(&mut header, 16, crc);
            header
        };
        // Protective MBR.
        disk[446 + 4] = 0xEE;
        put32(&mut disk, 446 + 8, 1);
        put32(&mut disk, 446 + 12, last as u32);
        disk[510] = 0x55;
        disk[511] = 0xAA;
        let primary = make_header(1, last, 2);
        disk[SECTOR as usize..][..92].copy_from_slice(&primary);
        disk[(2 * SECTOR) as usize..][..entries.len()].copy_from_slice(&entries);
        let backup_entries = last - ENTRY_SECTORS;
        disk[(backup_entries * SECTOR) as usize..][..entries.len()].copy_from_slice(&entries);
        let backup = make_header(last, 1, backup_entries);
        disk[(last * SECTOR) as usize..][..92].copy_from_slice(&backup);
        disk
    }

    /// Independent check of a whole disk: both headers valid, pointing at each other, entries
    /// identical and checksummed, last usable LBA consistent.
    fn assert_valid_gpt(disk: &[u8]) {
        let sectors = disk.len() as u64 / SECTOR;
        let last = sectors - 1;
        let sector = |lba: u64| &disk[(lba * SECTOR) as usize..][..SECTOR as usize];
        let primary = sector(1);
        let backup = sector(last);
        for (name, header, my, alt) in [("primary", primary, 1, last), ("backup", backup, last, 1)]
        {
            assert_eq!(&header[..8], SIGNATURE, "{name} signature");
            assert_eq!(header_crc(&header[..92]), le32(header, 16), "{name} crc");
            assert_eq!(le64(header, 24), my, "{name} my_lba");
            assert_eq!(le64(header, 32), alt, "{name} alternate");
            assert_eq!(
                le64(header, 48),
                last - ENTRY_SECTORS - 1,
                "{name} last usable"
            );
        }
        let entries_at =
            |lba: u64| &disk[(lba * SECTOR) as usize..][..(ENTRIES * ENTRY_SIZE) as usize];
        let primary_entries = entries_at(le64(primary, 72));
        let backup_entries = entries_at(le64(backup, 72));
        assert_eq!(le64(backup, 72), last - ENTRY_SECTORS);
        assert_eq!(primary_entries, backup_entries);
        assert_eq!(crc32fast::hash(primary_entries), le32(primary, 88));
        assert_eq!(crc32fast::hash(backup_entries), le32(backup, 88));
    }

    fn enlarge(image: &[u8], sectors: u64) -> Vec<u8> {
        let mut disk = image.to_vec();
        disk.resize((sectors * SECTOR) as usize, 0);
        disk
    }

    #[test]
    fn preflight_requires_a_complete_raw_or_compressed_image_that_fits() {
        let image = build_gpt(8192);
        let len = image.len() as u64;
        assert_eq!(check_image(&image[..], len, SECTOR).unwrap(), len);
        assert!(check_image(&image[..], len - 1, SECTOR).is_err());
        assert!(check_image(&image[..], len, 4096).is_err());
        for data in [
            &image[..],
            &image[..image.len() / 2],
            &image[..image.len() - 1],
        ] {
            let compressed = zstd::stream::encode_all(data, 1).unwrap();
            let reader = zstd::stream::Decoder::new(&compressed[..]).unwrap();
            if data.len() == image.len() {
                assert_eq!(check_image(reader, len * 2, SECTOR).unwrap(), len);
            } else {
                assert!(check_image(reader, len * 2, SECTOR).is_err());
                assert!(check_image(data, len * 2, SECTOR).is_err());
            }
        }
        assert!(check_image(image.as_slice().chain(&[1][..]), len * 2, SECTOR).is_err());
    }

    #[test]
    fn invalid_protective_mbr_stops_preflight_and_relocation() {
        let mut image = build_gpt(8192);
        let len = image.len() as u64;
        for offset in [450, 454, 458, 466, 510, 511] {
            image[offset] ^= 1;
            let error = check_image(&image[..], len, SECTOR).unwrap_err();
            assert!(error.to_string().contains("protective MBR"));
            let mut disk = enlarge(&image, 9000);
            let before = disk.clone();
            let outcome = relocate_in(&mut Cursor::new(&mut disk), 9000 * SECTOR, len).unwrap();
            assert!(matches!(outcome, GptOutcome::Skipped(_)));
            assert_eq!(disk, before);
            image[offset] ^= 1;
        }
    }

    #[test]
    fn preflight_checks_both_headers_and_both_entry_tables() {
        let mut image = build_gpt(8192);
        for lba in [1, 2, 8191 - ENTRY_SECTORS, 8191] {
            let offset = (lba * SECTOR + 40) as usize;
            image[offset] ^= 1;
            let err = check_image(&image[..], image.len() as u64, SECTOR).unwrap_err();
            assert!(err.to_string().contains("checksum"), "LBA {lba}: {err}");
            image[offset] ^= 1;
        }
    }

    #[test]
    fn preflight_rejects_invalid_partitions_even_with_valid_checksums() {
        for (start, end) in [(33, 4095), (4095, 4094), (2048, 4096), (2048, 8191)] {
            let mut image = build_gpt(8192);
            for (header_lba, entries_lba) in [(1, 2), (8191, 8191 - ENTRY_SECTORS)] {
                let entries = &mut image[(entries_lba * SECTOR) as usize..][..16384];
                put64(entries, 32, start);
                put64(entries, 40, end);
                let entries_crc = crc32fast::hash(entries);
                let header = &mut image[(header_lba * SECTOR) as usize..][..MIN_HEADER];
                put32(header, 88, entries_crc);
                let crc = header_crc(header);
                put32(header, 16, crc);
            }
            assert_valid_gpt(&image);
            assert!(check_image(&image[..], image.len() as u64, SECTOR).is_err());
        }
    }

    #[test]
    fn failed_backup_sync_keeps_the_original_partition_tables_intact() {
        let image = build_gpt(8192);
        let mut disk = enlarge(&image, 9000);
        let error = relocate_with_sync(
            &mut Cursor::new(&mut disk),
            9000 * SECTOR,
            image.len() as u64,
            |cursor| {
                let bytes = cursor.get_ref();
                assert_eq!(&bytes[8999 * 512..][..8], SIGNATURE);
                assert_eq!(
                    &bytes[(8999 - 32) * 512..8999 * 512],
                    &image[1024..34 * 512]
                );
                Err(io::Error::other("backup sync failed"))
            },
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "backup sync failed");
        assert_eq!(&disk[..image.len()], image);
    }

    #[test]
    fn moves_the_backup_to_the_end_of_a_larger_disk() {
        let image = build_gpt(8192);
        assert_valid_gpt(&image);
        let image_len = image.len() as u64;
        let mut disk = enlarge(&image, 32768);
        let before_entries = disk[(2 * SECTOR) as usize..][..16384].to_vec();
        let outcome = {
            let mut cursor = Cursor::new(&mut disk);
            relocate_in(&mut cursor, 32768 * SECTOR, image_len).unwrap()
        };
        assert_eq!(
            outcome,
            GptOutcome::Moved {
                from_lba: 8191,
                to_lba: 32767
            }
        );
        assert_valid_gpt(&disk);
        // Partitions are untouched.
        assert_eq!(&disk[(2 * SECTOR) as usize..][..16384], &before_entries[..]);
        // The protective MBR now spans the disk.
        assert_eq!(le32(&disk, 446 + 12), 32767);
        // The stale backup is retained; valid new headers do not require erasing it.
        let old_start = ((8191 - ENTRY_SECTORS) * SECTOR) as usize;
        assert_eq!(
            disk[old_start..(8192 * SECTOR) as usize],
            image[old_start..]
        );
    }

    #[test]
    fn a_second_run_changes_nothing() {
        let image = build_gpt(8192);
        let mut disk = enlarge(&image, 20000);
        let len = disk.len() as u64;
        relocate_in(&mut Cursor::new(&mut disk), len, image.len() as u64).unwrap();
        let after_first = disk.clone();
        let outcome = relocate_in(&mut Cursor::new(&mut disk), len, image.len() as u64).unwrap();
        assert_eq!(outcome, GptOutcome::AlreadyAtEnd);
        assert_eq!(disk, after_first);
    }

    #[test]
    fn alternate_header_pointer_inside_a_partition_never_erases_payload() {
        let mut image = build_gpt(8192);
        let alternate = 6000;
        let payload =
            ((alternate - ENTRY_SECTORS) * SECTOR) as usize..((alternate + 1) * SECTOR) as usize;
        image[payload.clone()].fill(0xa5);
        image[(alternate * SECTOR) as usize..][..8].copy_from_slice(SIGNATURE);
        let header = &mut image[SECTOR as usize..][..MIN_HEADER];
        put64(header, 32, alternate);
        let crc = header_crc(header);
        put32(header, 16, crc);
        put32(&mut image, 446 + 12, alternate as u32);
        let before = image[payload.clone()].to_vec();
        let mut disk = enlarge(&image, 16384);
        let outcome = relocate_in(
            &mut Cursor::new(&mut disk),
            16384 * SECTOR,
            image.len() as u64,
        )
        .unwrap();
        assert_eq!(
            outcome,
            GptOutcome::Moved {
                from_lba: alternate,
                to_lba: 16383,
            }
        );
        assert_valid_gpt(&disk);
        assert_eq!(disk[payload], before);
    }

    #[test]
    fn an_image_that_already_fills_the_disk_is_left_alone() {
        let image = build_gpt(8192);
        let mut disk = image.clone();
        let outcome = relocate_in(
            &mut Cursor::new(&mut disk),
            image.len() as u64,
            image.len() as u64,
        )
        .unwrap();
        assert_eq!(outcome, GptOutcome::AlreadyAtEnd);
        assert_eq!(disk, image);
    }

    #[test]
    fn non_gpt_data_is_reported_and_untouched() {
        let mut disk = vec![0x5Au8; (4096 * SECTOR) as usize];
        let before = disk.clone();
        let len = disk.len() as u64;
        let outcome = relocate_in(&mut Cursor::new(&mut disk), len, 1024).unwrap();
        assert_eq!(outcome, GptOutcome::NotGpt);
        assert_eq!(disk, before);
    }

    #[test]
    fn a_damaged_header_or_entries_table_is_never_modified() {
        let image = build_gpt(8192);
        // Flip a bit in the primary header (breaks its checksum) ...
        let mut bad_header = enlarge(&image, 20000);
        bad_header[(SECTOR + 40) as usize] ^= 1;
        // ... and in the entries (breaks the entries checksum).
        let mut bad_entries = enlarge(&image, 20000);
        bad_entries[(2 * SECTOR + 3) as usize] ^= 1;
        for mut disk in [bad_header, bad_entries] {
            let before = disk.clone();
            let len = disk.len() as u64;
            let outcome =
                relocate_in(&mut Cursor::new(&mut disk), len, image.len() as u64).unwrap();
            assert!(matches!(outcome, GptOutcome::Skipped(_)), "{outcome:?}");
            assert_eq!(disk, before);
        }
    }

    #[test]
    fn refuses_when_the_new_backup_would_overlap_the_image() {
        let image = build_gpt(8192);
        // Only 20 sectors bigger than the image: the new backup (33 sectors) cannot fit beyond it.
        let mut disk = enlarge(&image, 8192 + 20);
        let before = disk.clone();
        let len = disk.len() as u64;
        let outcome = relocate_in(&mut Cursor::new(&mut disk), len, image.len() as u64).unwrap();
        assert!(matches!(outcome, GptOutcome::Skipped(_)), "{outcome:?}");
        assert_eq!(disk, before);
    }

    #[test]
    fn refuses_a_disk_smaller_than_the_backup_location() {
        let image = build_gpt(8192);
        let mut disk = image[..(4096 * SECTOR) as usize].to_vec();
        let before = disk.clone();
        let len = disk.len() as u64;
        let outcome = relocate_in(&mut Cursor::new(&mut disk), len, len).unwrap();
        assert!(matches!(outcome, GptOutcome::Skipped(_)), "{outcome:?}");
        assert_eq!(disk, before);
    }

    #[test]
    fn old_gpt_data_beyond_the_verified_image_is_ignored() {
        let image = build_gpt(8192);
        let mut disk = enlarge(&image, 16384);
        let before = disk.clone();
        let len = disk.len() as u64;
        for written in [SECTOR, 2 * SECTOR] {
            let outcome = relocate_in(&mut Cursor::new(&mut disk), len, written).unwrap();
            assert!(matches!(outcome, GptOutcome::Skipped(_)), "{outcome:?}");
            assert_eq!(disk, before);
        }
    }

    #[test]
    fn works_on_a_regular_file_target() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disk.img");
        let image = build_gpt(4096);
        let disk = enlarge(&image, 10000);
        std::fs::write(&path, &disk).unwrap();
        let mut file = File::options().read(true).write(true).open(&path).unwrap();
        let outcome = relocate_backup_gpt(&mut file, image.len() as u64).unwrap();
        assert_eq!(
            outcome,
            GptOutcome::Moved {
                from_lba: 4095,
                to_lba: 9999
            }
        );
        assert_valid_gpt(&std::fs::read(&path).unwrap());
    }
}
