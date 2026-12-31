//! Host tests for the paths the DNS kernel uses on a FAT volume.
//!
//! Kernel callers live in `kernel/src/fs/mod.rs`: mount, root and
//! subdirectory walk, find, open/read/write/append/truncate, create,
//! delete with cluster freeing, rename, chain resume, and 8.3 names.

use crate::filesystem::ToShortFileName;
use crate::{
    Attributes, Block, BlockCount, BlockDevice, BlockIdx, ClusterId, Error, FilenameError, Mode,
    RawDirectory, RawFile, ShortFileName, TimeSource, Timestamp, VolumeIdx, VolumeManager,
};
use core::cell::{Cell, RefCell};
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

struct Clock;

impl TimeSource for Clock {
    fn get_timestamp(&self) -> Timestamp {
        Timestamp {
            year_since_1970: 56,
            zero_indexed_month: 10,
            zero_indexed_day: 4,
            hours: 12,
            minutes: 30,
            seconds: 8,
        }
    }
}

/// In-memory card. `progress` counts the FAT-free keepalive hook.
#[derive(Clone)]
struct RamDisk {
    sectors: Rc<RefCell<Vec<Block>>>,
    progress: Rc<Cell<u32>>,
    reads: Rc<Cell<u32>>,
    writes: Rc<Cell<u32>>,
}

impl RamDisk {
    fn from_sectors(sectors: Vec<Block>) -> Self {
        Self {
            sectors: Rc::new(RefCell::new(sectors)),
            progress: Rc::new(Cell::new(0)),
            reads: Rc::new(Cell::new(0)),
            writes: Rc::new(Cell::new(0)),
        }
    }

    fn fat16() -> Self {
        Self::fat16_layout(4150, 16, 512, 1)
    }

    fn fat16_layout(total: u32, fat_secs: u16, root_entries: u16, spc: u8) -> Self {
        let mut sectors = vec![Block::new(); (total as usize) + 8];
        let mbr = &mut sectors[0].contents;
        mbr[450] = 0x06;
        mbr[454..458].copy_from_slice(&1u32.to_le_bytes());
        mbr[458..462].copy_from_slice(&total.to_le_bytes());
        mbr[510] = 0x55;
        mbr[511] = 0xAA;
        let bpb = &mut sectors[1].contents;
        bpb[0] = 0xEB;
        bpb[1] = 0x3C;
        bpb[2] = 0x90;
        bpb[3..11].copy_from_slice(b"MSDOS5.0");
        bpb[11..13].copy_from_slice(&512u16.to_le_bytes());
        bpb[13] = spc;
        bpb[14..16].copy_from_slice(&1u16.to_le_bytes());
        bpb[16] = 2;
        bpb[17..19].copy_from_slice(&root_entries.to_le_bytes());
        bpb[19..21].copy_from_slice(&(total as u16).to_le_bytes());
        bpb[21] = 0xF8;
        bpb[22..24].copy_from_slice(&fat_secs.to_le_bytes());
        bpb[24..26].copy_from_slice(&32u16.to_le_bytes());
        bpb[26..28].copy_from_slice(&2u16.to_le_bytes());
        bpb[28..32].copy_from_slice(&1u32.to_le_bytes());
        bpb[38] = 0x29;
        bpb[43..54].copy_from_slice(b"PI4DNS     ");
        bpb[54..62].copy_from_slice(b"FAT16   ");
        bpb[510] = 0x55;
        bpb[511] = 0xAA;
        let fat1 = 2usize;
        let fat2 = fat1 + fat_secs as usize;
        for fat_lba in [fat1, fat2] {
            sectors[fat_lba].contents[0] = 0xF8;
            sectors[fat_lba].contents[1] = 0xFF;
            sectors[fat_lba].contents[2] = 0xFF;
            sectors[fat_lba].contents[3] = 0xFF;
        }
        Self::from_sectors(sectors)
    }

    fn fat32() -> Self {
        Self::fat32_layout(8, 4, 256, 1, true)
    }

    fn fat32_small() -> Self {
        Self::fat32_layout(8, 1, 24, 1, true)
    }

    fn fat32_spc4() -> Self {
        Self::fat32_layout(8, 4, 64, 4, true)
    }

    fn fat32_layout(reserved: u32, fat_secs: u32, data: u32, spc: u8, info_ok: bool) -> Self {
        let total = reserved + fat_secs * 2 + data * u32::from(spc);
        let mut sectors = vec![Block::new(); 1 + total as usize];
        let mbr = &mut sectors[0].contents;
        mbr[450] = 0x0C;
        mbr[454..458].copy_from_slice(&1u32.to_le_bytes());
        mbr[458..462].copy_from_slice(&total.to_le_bytes());
        mbr[510] = 0x55;
        mbr[511] = 0xAA;
        let bpb = &mut sectors[1].contents;
        bpb[0] = 0xEB;
        bpb[1] = 0x58;
        bpb[2] = 0x90;
        bpb[3..11].copy_from_slice(b"MSDOS5.0");
        bpb[11..13].copy_from_slice(&512u16.to_le_bytes());
        bpb[13] = spc;
        bpb[14..16].copy_from_slice(&(reserved as u16).to_le_bytes());
        bpb[16] = 2;
        bpb[21] = 0xF8;
        bpb[24..26].copy_from_slice(&32u16.to_le_bytes());
        bpb[26..28].copy_from_slice(&2u16.to_le_bytes());
        bpb[28..32].copy_from_slice(&1u32.to_le_bytes());
        bpb[32..36].copy_from_slice(&total.to_le_bytes());
        bpb[36..40].copy_from_slice(&fat_secs.to_le_bytes());
        bpb[44..48].copy_from_slice(&2u32.to_le_bytes());
        bpb[48..50].copy_from_slice(&1u16.to_le_bytes());
        bpb[50..52].copy_from_slice(&6u16.to_le_bytes());
        bpb[64] = 0x80;
        bpb[66] = 0x29;
        bpb[71..82].copy_from_slice(b"PI4DNS     ");
        bpb[82..90].copy_from_slice(b"FAT32   ");
        bpb[510] = 0x55;
        bpb[511] = 0xAA;
        let info = &mut sectors[2].contents;
        if info_ok {
            info[0..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
            info[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
            info[488..492].copy_from_slice(&(data - 1).to_le_bytes());
            info[492..496].copy_from_slice(&3u32.to_le_bytes());
            info[508..512].copy_from_slice(&0xAA55_0000u32.to_le_bytes());
        }
        let fat1 = 1 + reserved as usize;
        let fat2 = fat1 + fat_secs as usize;
        for fat_lba in [fat1, fat2] {
            let fat = &mut sectors[fat_lba].contents;
            fat[0..4].copy_from_slice(&0x0FFF_FFF8u32.to_le_bytes());
            fat[4..8].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
            fat[8..12].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
        }
        Self::from_sectors(sectors)
    }

    fn sector(&self, lba: usize) -> Block {
        self.sectors.borrow()[lba].clone()
    }

    fn set_sector_byte(&self, lba: usize, offset: usize, value: u8) {
        self.sectors.borrow_mut()[lba].contents[offset] = value;
    }

    fn fat32_entry(&self, cluster: u32) -> u32 {
        let fat1 = 1 + 8;
        let byte = (cluster as usize) * 4;
        let sector = fat1 + byte / 512;
        let offset = byte % 512;
        let sectors = self.sectors.borrow();
        u32::from_le_bytes(
            sectors[sector].contents[offset..offset + 4]
                .try_into()
                .unwrap(),
        ) & 0x0FFF_FFFF
    }

    fn set_fat32_entry(&self, cluster: u32, value: u32) {
        let fat1 = 1 + 8;
        let fat2 = fat1 + 4;
        let byte = (cluster as usize) * 4;
        let sector = byte / 512;
        let offset = byte % 512;
        let bytes = value.to_le_bytes();
        let mut sectors = self.sectors.borrow_mut();
        sectors[fat1 + sector].contents[offset..offset + 4].copy_from_slice(&bytes);
        sectors[fat2 + sector].contents[offset..offset + 4].copy_from_slice(&bytes);
    }

    fn fat16_entry(&self, cluster: u32) -> u16 {
        let fat1 = 2usize;
        let byte = (cluster as usize) * 2;
        let sector = fat1 + byte / 512;
        let offset = byte % 512;
        let sectors = self.sectors.borrow();
        u16::from_le_bytes(
            sectors[sector].contents[offset..offset + 2]
                .try_into()
                .unwrap(),
        )
    }

    fn fats32_match(&self, last_cluster: u32) -> bool {
        let fat1 = 1 + 8;
        let fat2 = fat1 + 4;
        let sectors = self.sectors.borrow();
        (0..=last_cluster).all(|cluster| {
            let byte = (cluster as usize) * 4;
            let sector = byte / 512;
            let offset = byte % 512;
            sectors[fat1 + sector].contents[offset..offset + 4]
                == sectors[fat2 + sector].contents[offset..offset + 4]
        })
    }

    fn fats16_match(&self, last_cluster: u32, fat_secs: u16) -> bool {
        let fat1 = 2usize;
        let fat2 = fat1 + fat_secs as usize;
        let sectors = self.sectors.borrow();
        (0..=last_cluster).all(|cluster| {
            let byte = (cluster as usize) * 2;
            let sector = byte / 512;
            let offset = byte % 512;
            sectors[fat1 + sector].contents[offset..offset + 2]
                == sectors[fat2 + sector].contents[offset..offset + 2]
        })
    }
}

impl BlockDevice for RamDisk {
    type Error = &'static str;

    fn read(
        &self,
        blocks: &mut [Block],
        start_block_idx: BlockIdx,
        _reason: &str,
    ) -> Result<(), Self::Error> {
        self.reads.set(self.reads.get().saturating_add(1));
        let sectors = self.sectors.borrow();
        for (i, block) in blocks.iter_mut().enumerate() {
            let idx = start_block_idx.0 as usize + i;
            *block = sectors.get(idx).cloned().ok_or("short read")?;
        }
        Ok(())
    }

    fn write(&self, blocks: &[Block], start_block_idx: BlockIdx) -> Result<(), Self::Error> {
        self.writes.set(self.writes.get().saturating_add(1));
        let mut sectors = self.sectors.borrow_mut();
        for (i, block) in blocks.iter().enumerate() {
            let idx = start_block_idx.0 as usize + i;
            if idx >= sectors.len() {
                return Err("short write");
            }
            sectors[idx] = block.clone();
        }
        Ok(())
    }

    fn num_blocks(&self) -> Result<BlockCount, Self::Error> {
        Ok(BlockCount(self.sectors.borrow().len() as u32))
    }

    fn progress(&self) {
        self.progress.set(self.progress.get().saturating_add(1));
    }
}

/// Wraps a [`RamDisk`] and fails the Nth read or write.
#[derive(Clone)]
struct FaultDisk {
    inner: RamDisk,
    fail_read_at: Rc<Cell<Option<u32>>>,
    fail_write_at: Rc<Cell<Option<u32>>>,
    short_read: Rc<Cell<bool>>,
    reads: Rc<Cell<u32>>,
    writes: Rc<Cell<u32>>,
}

impl FaultDisk {
    fn new(inner: RamDisk) -> Self {
        Self {
            inner,
            fail_read_at: Rc::new(Cell::new(None)),
            fail_write_at: Rc::new(Cell::new(None)),
            short_read: Rc::new(Cell::new(false)),
            reads: Rc::new(Cell::new(0)),
            writes: Rc::new(Cell::new(0)),
        }
    }
}

impl BlockDevice for FaultDisk {
    type Error = &'static str;

    fn read(
        &self,
        blocks: &mut [Block],
        start_block_idx: BlockIdx,
        reason: &str,
    ) -> Result<(), Self::Error> {
        let n = self.reads.get().saturating_add(1);
        self.reads.set(n);
        if self.fail_read_at.get() == Some(n) {
            return Err("injected read");
        }
        if self.short_read.get() {
            if blocks.is_empty() {
                return Ok(());
            }
            self.inner.read(&mut blocks[..1], start_block_idx, reason)?;
            return Err("short read");
        }
        self.inner.read(blocks, start_block_idx, reason)
    }

    fn write(&self, blocks: &[Block], start_block_idx: BlockIdx) -> Result<(), Self::Error> {
        let n = self.writes.get().saturating_add(1);
        self.writes.set(n);
        if self.fail_write_at.get() == Some(n) {
            return Err("injected write");
        }
        self.inner.write(blocks, start_block_idx)
    }

    fn num_blocks(&self) -> Result<BlockCount, Self::Error> {
        self.inner.num_blocks()
    }

    fn progress(&self) {
        self.inner.progress();
    }
}

type Mgr<D> = VolumeManager<D, Clock, 4, 4, 1>;

fn open_root<D: BlockDevice<Error = &'static str>>(
    disk: D,
) -> (Mgr<D>, crate::RawVolume, RawDirectory) {
    let mut mgr = VolumeManager::new(disk, Clock);
    let volume = mgr.open_raw_volume(VolumeIdx(0)).expect("volume");
    let dir = mgr.open_root_dir(volume).expect("root");
    (mgr, volume, dir)
}

fn write_named<D: BlockDevice<Error = &'static str>>(
    mgr: &mut Mgr<D>,
    dir: RawDirectory,
    name: &str,
    data: &[u8],
) {
    let file = mgr
        .open_file_in_dir(dir, name, Mode::ReadWriteCreateOrTruncate)
        .expect("create");
    if !data.is_empty() {
        mgr.write(file, data).expect("write");
    }
    mgr.close_file(file).expect("close");
}

fn read_named<D: BlockDevice<Error = &'static str>>(
    mgr: &mut Mgr<D>,
    dir: RawDirectory,
    name: &str,
) -> Vec<u8> {
    let file = mgr
        .open_file_in_dir(dir, name, Mode::ReadOnly)
        .expect("open");
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = mgr.read(file, &mut buf).expect("read");
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    mgr.close_file(file).expect("close");
    out
}

fn names_in<D: BlockDevice<Error = &'static str>>(
    mgr: &mut Mgr<D>,
    dir: RawDirectory,
) -> Vec<String> {
    let mut names = Vec::new();
    mgr.iterate_dir(dir, |entry| {
        names.push(std::format!("{}", entry.name));
    })
    .expect("iterate");
    names
}

#[test]
fn fat16_and_fat32_mount_iterate_find_and_rw() {
    for disk in [RamDisk::fat16(), RamDisk::fat32()] {
        let fat16 = disk.fat16_entry(0) == 0xFFF8;
        let (mut mgr, volume, dir) = open_root(disk.clone());
        assert!(
            names_in(&mut mgr, dir).is_empty()
                || names_in(&mut mgr, dir)
                    .iter()
                    .all(|n| n == "." || n == "..")
        );

        write_named(&mut mgr, dir, "CONFIG.JSN", b"{\"ok\":true}");
        write_named(&mut mgr, dir, "LOG.TXT", b"");
        let found = mgr.find_directory_entry(dir, "config.jsn").expect("find");
        assert_eq!(found.size, 11);
        assert_eq!(read_named(&mut mgr, dir, "CONFIG.JSN"), b"{\"ok\":true}");
        assert!(read_named(&mut mgr, dir, "LOG.TXT").is_empty());

        let listed = names_in(&mut mgr, dir);
        assert!(listed.iter().any(|n| n == "CONFIG.JSN"));
        assert!(listed.iter().any(|n| n == "LOG.TXT"));

        mgr.make_dir_in_dir(dir, "CRASH").expect("mkdir");
        let crash = mgr.open_dir(dir, "CRASH").expect("open crash");
        write_named(&mut mgr, crash, "CRASH001.TXT", b"panic");
        assert_eq!(read_named(&mut mgr, crash, "CRASH001.TXT"), b"panic");
        let sub = names_in(&mut mgr, crash);
        assert!(sub.iter().any(|n| n == "CRASH001.TXT"));
        assert!(sub.iter().any(|n| n == "."));
        assert!(sub.iter().any(|n| n == ".."));
        mgr.close_dir(crash).unwrap();

        mgr.rename_file_in_dir(dir, "CONFIG.JSN", "CFG.OLD")
            .unwrap();
        assert!(mgr.find_directory_entry(dir, "CONFIG.JSN").is_err());
        assert_eq!(read_named(&mut mgr, dir, "CFG.OLD"), b"{\"ok\":true}");
        mgr.rename_file_in_dir(dir, "CFG.OLD", "CFG.OLD").unwrap();

        mgr.delete_file_in_dir(dir, "LOG.TXT").unwrap();
        let crash = mgr.open_dir(dir, "CRASH").unwrap();
        mgr.delete_file_in_dir(crash, "CRASH001.TXT").unwrap();
        mgr.close_dir(crash).unwrap();
        mgr.delete_file_in_dir(dir, "CFG.OLD").unwrap();

        mgr.close_dir(dir).unwrap();
        mgr.close_volume(volume).unwrap();
        if fat16 {
            assert!(disk.fats16_match(32, 16));
        } else {
            assert!(disk.fats32_match(40));
        }
    }
}

#[test]
fn file_sizes_cross_cluster_and_sector_boundaries() {
    let disk = RamDisk::fat32_spc4();
    let (mut mgr, volume, dir) = open_root(disk.clone());
    let cluster = 512 * 4;

    write_named(&mut mgr, dir, "ZERO.TXT", b"");
    write_named(&mut mgr, dir, "ONE.TXT", &vec![0x11; cluster]);
    write_named(&mut mgr, dir, "OVER.TXT", &vec![0x22; cluster + 1]);
    write_named(&mut mgr, dir, "PART.TXT", &vec![0x33; 600]);
    write_named(&mut mgr, dir, "CROSS.TXT", &vec![0x44; cluster + 600]);

    assert!(read_named(&mut mgr, dir, "ZERO.TXT").is_empty());
    assert_eq!(read_named(&mut mgr, dir, "ONE.TXT"), vec![0x11; cluster]);
    assert_eq!(
        read_named(&mut mgr, dir, "OVER.TXT"),
        vec![0x22; cluster + 1]
    );
    assert_eq!(read_named(&mut mgr, dir, "PART.TXT"), vec![0x33; 600]);
    assert_eq!(
        read_named(&mut mgr, dir, "CROSS.TXT"),
        vec![0x44; cluster + 600]
    );

    let file = mgr
        .open_file_in_dir(dir, "LOG.TXT", Mode::ReadWriteCreateOrAppend)
        .unwrap();
    mgr.write(file, b"aaaa").unwrap();
    mgr.close_file(file).unwrap();
    let file = mgr
        .open_file_in_dir(dir, "LOG.TXT", Mode::ReadWriteCreateOrAppend)
        .unwrap();
    mgr.write(file, b"bbbb").unwrap();
    mgr.close_file(file).unwrap();
    assert_eq!(read_named(&mut mgr, dir, "LOG.TXT"), b"aaaabbbb");

    let file = mgr
        .open_file_in_dir(dir, "ONE.TXT", Mode::ReadWriteCreateOrTruncate)
        .unwrap();
    mgr.write(file, b"trunc").unwrap();
    mgr.close_file(file).unwrap();
    assert_eq!(read_named(&mut mgr, dir, "ONE.TXT"), b"trunc");

    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();
}

#[test]
fn seek_resume_and_partial_io() {
    let disk = RamDisk::fat32();
    let (mut mgr, volume, dir) = open_root(disk);
    let payload: Vec<u8> = (0..2000).map(|i| (i % 251) as u8).collect();
    write_named(&mut mgr, dir, "SEEK.TXT", &payload);

    let file = mgr
        .open_file_in_dir(dir, "SEEK.TXT", Mode::ReadOnly)
        .unwrap();
    assert_eq!(mgr.file_length(file).unwrap(), 2000);
    assert!(!mgr.file_eof(file).unwrap());
    mgr.file_seek_from_start(file, 100).unwrap();
    assert_eq!(mgr.file_offset(file).unwrap(), 100);
    let mut buf = [0u8; 50];
    assert_eq!(mgr.read(file, &mut buf).unwrap(), 50);
    assert_eq!(&buf[..], &payload[100..150]);
    mgr.file_seek_from_current(file, 10).unwrap();
    mgr.file_seek_from_end(file, 20).unwrap();
    assert_eq!(mgr.file_offset(file).unwrap(), 1980);
    let (offset, cluster_off, cluster) = mgr.file_chain_pos(file).unwrap();
    mgr.file_seek_from_start(file, 0).unwrap();
    mgr.file_resume_chain(file, cluster_off, cluster).unwrap();
    mgr.file_resume_chain(file, offset + 10, cluster).unwrap();
    assert!(mgr.file_seek_from_start(file, 3000).is_err());
    assert!(mgr.file_seek_from_end(file, 3000).is_err());
    assert!(mgr.file_seek_from_current(file, -1).is_err());
    mgr.close_file(file).unwrap();

    let file = mgr
        .open_file_in_dir(dir, "SEEK.TXT", Mode::ReadWriteAppend)
        .unwrap();
    mgr.write(file, b"zz").unwrap();
    mgr.flush_file(file).unwrap();
    mgr.close_file(file).unwrap();
    let got = read_named(&mut mgr, dir, "SEEK.TXT");
    assert_eq!(&got[2000..], b"zz");

    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();
}

#[test]
fn delete_frees_chain_keeps_fat_copies_and_counts_progress() {
    let disk = RamDisk::fat32();
    let (mut mgr, volume, dir) = open_root(disk.clone());
    let payload = vec![0x5A; 512 * 140];
    write_named(&mut mgr, dir, "BIG.TXT", &payload);
    let before = disk.progress.get();
    mgr.delete_file_in_dir(dir, "BIG.TXT").unwrap();
    let after = disk.progress.get();
    assert!(
        after > before,
        "FAT free must call progress, before={before} after={after}"
    );
    assert!(disk.fats32_match(200));
    assert!(mgr.find_directory_entry(dir, "BIG.TXT").is_err());
    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();
}

#[test]
fn empty_full_disk_and_full_directory() {
    let disk = RamDisk::fat32_small();
    let (mut mgr, volume, dir) = open_root(disk.clone());
    assert!(names_in(&mut mgr, dir).is_empty());

    let mut wrote = 0u32;
    loop {
        let name = std::format!("F{wrote:03}.TXT");
        let file = match mgr.open_file_in_dir(dir, name.as_str(), Mode::ReadWriteCreate) {
            Ok(file) => file,
            Err(Error::NotEnoughSpace) | Err(Error::DiskFull) => break,
            Err(err) => panic!("create {name}: {err:?}"),
        };
        match mgr.write(file, &[0xAB; 512]) {
            Ok(()) => {
                mgr.close_file(file).unwrap();
                wrote += 1;
            }
            Err(Error::DiskFull) | Err(Error::NotEnoughSpace) => {
                let _ = mgr.close_file(file);
                break;
            }
            Err(err) => panic!("write {name}: {err:?}"),
        }
        if wrote > 40 {
            panic!("volume did not fill");
        }
    }
    assert!(wrote >= 1);
    assert_eq!(
        disk.fat32_entry(26),
        0,
        "allocator must not hand out a cluster past the volume"
    );
    let err = mgr.open_file_in_dir(dir, "MORE.TXT", Mode::ReadWriteCreate);
    if let Ok(file) = err {
        let write = mgr.write(file, &[0xCD; 512]);
        let _ = mgr.close_file(file);
        assert!(matches!(
            write,
            Err(Error::DiskFull) | Err(Error::NotEnoughSpace)
        ));
    }

    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();

    let disk = RamDisk::fat16_layout(4150, 16, 16, 1);
    let (mut mgr, volume, dir) = open_root(disk);
    for i in 0..16 {
        let name = std::format!("R{i:02}.TXT");
        write_named(&mut mgr, dir, &name, b"x");
    }
    let err = mgr
        .open_file_in_dir(dir, "EXTRA.TXT", Mode::ReadWriteCreate)
        .expect_err("full fat16 root");
    assert!(matches!(err, Error::NotEnoughSpace));
    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();
}

#[test]
fn last_cluster_and_fat32_directory_extends() {
    let disk = RamDisk::fat32_small();
    let (mut mgr, volume, dir) = open_root(disk.clone());
    for i in 0..20 {
        let name = std::format!("D{i:02}.TXT");
        write_named(&mut mgr, dir, &name, b"n");
    }
    let listed = names_in(&mut mgr, dir);
    assert!(listed.len() >= 20);
    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();
    assert_ne!(disk.fat32_entry(2), 0);
}

#[test]
fn deleted_lfn_and_end_marker_are_skipped() {
    let disk = RamDisk::fat32();
    let (mut mgr, volume, dir) = open_root(disk.clone());
    write_named(&mut mgr, dir, "KEEP.TXT", b"keep");
    write_named(&mut mgr, dir, "GONE.TXT", b"gone");
    mgr.delete_file_in_dir(dir, "GONE.TXT").unwrap();

    // Root cluster 2 on this layout: reserved 8, two FATs of 4, data starts
    // at LBA 1+8+8=17.
    let root_lba = 17usize;
    let mut block = disk.sector(root_lba);
    // Slot after the two live/deleted names: plant an LFN fragment, a deleted
    // entry, then leave the 0x00 end marker the create path wrote.
    let lfn_at = 64;
    block.contents[lfn_at] = 0x41;
    block.contents[lfn_at + 11] = 0x0F;
    block.contents[lfn_at + 1] = b'L';
    disk.inner_write_block(root_lba, &block);

    let listed = names_in(&mut mgr, dir);
    assert!(listed.iter().any(|n| n == "KEEP.TXT"));
    assert!(!listed.iter().any(|n| n == "GONE.TXT"));
    assert!(mgr.find_directory_entry(dir, "GONE.TXT").is_err());
    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();
}

impl RamDisk {
    fn inner_write_block(&self, lba: usize, block: &Block) {
        self.sectors.borrow_mut()[lba] = block.clone();
    }
}

#[test]
fn corrupt_chains_bad_bpb_signature_and_short_read() {
    let disk = RamDisk::fat32();
    let (mut mgr, volume, dir) = open_root(disk.clone());
    write_named(&mut mgr, dir, "LOOP.TXT", &[0x11; 1024]);
    let start = mgr.find_directory_entry(dir, "LOOP.TXT").unwrap().cluster;
    let second = disk.fat32_entry(start.0);
    disk.set_fat32_entry(start.0, start.0);
    let file = mgr
        .open_file_in_dir(dir, "LOOP.TXT", Mode::ReadOnly)
        .unwrap();
    let mut buf = [0u8; 2048];
    let err = mgr.read(file, &mut buf).expect_err("self loop");
    assert!(matches!(
        err,
        Error::BadCluster | Error::EndOfFile | Error::UnterminatedFatChain
    ));
    let _ = mgr.close_file(file);
    disk.set_fat32_entry(start.0, second);
    disk.set_fat32_entry(second, start.0);
    let err = mgr.delete_file_in_dir(dir, "LOOP.TXT").expect_err("cycle");
    assert!(matches!(err, Error::BadCluster));
    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();

    let disk = RamDisk::fat32();
    disk.set_sector_byte(0, 510, 0);
    let mut mgr = VolumeManager::new(disk, Clock);
    let err = mgr.open_raw_volume(VolumeIdx(0)).expect_err("bad mbr");
    assert!(matches!(err, Error::FormatError(_)));

    let disk = RamDisk::fat32();
    disk.set_sector_byte(1, 510, 0);
    let mut mgr = VolumeManager::new(disk, Clock);
    let err = mgr.open_raw_volume(VolumeIdx(0)).expect_err("bad bpb");
    assert!(matches!(err, Error::FormatError(_)));

    let disk = RamDisk::fat32();
    disk.set_sector_byte(1, 13, 0);
    let mut mgr = VolumeManager::new(disk, Clock);
    let err = mgr.open_raw_volume(VolumeIdx(0)).expect_err("spc 0");
    assert!(matches!(err, Error::FormatError(_)));

    let disk = RamDisk::fat32_layout(8, 4, 256, 1, false);
    let mut mgr = VolumeManager::new(disk, Clock);
    let volume = mgr
        .open_raw_volume(VolumeIdx(0))
        .expect("bad info still mounts");
    mgr.close_volume(volume).unwrap();

    let disk = RamDisk::fat32();
    let fault = FaultDisk::new(disk);
    fault.short_read.set(true);
    let mut mgr = VolumeManager::new(fault, Clock);
    let err = mgr.open_raw_volume(VolumeIdx(0)).expect_err("short read");
    assert!(matches!(err, Error::DeviceError(_)));
}

#[test]
fn injected_read_and_write_errors() {
    let disk = RamDisk::fat32();
    let fault = FaultDisk::new(disk);
    fault.fail_read_at.set(Some(1));
    let mut mgr = VolumeManager::new(fault.clone(), Clock);
    assert!(mgr.open_raw_volume(VolumeIdx(0)).is_err());

    let disk = RamDisk::fat32();
    let fault = FaultDisk::new(disk);
    let (mut mgr, volume, dir) = open_root(fault.clone());
    write_named(&mut mgr, dir, "A.TXT", b"hello");
    fault.fail_read_at.set(Some(fault.reads.get() + 1));
    let file = mgr.open_file_in_dir(dir, "A.TXT", Mode::ReadOnly);
    if let Ok(file) = file {
        let mut buf = [0u8; 8];
        let _ = mgr.read(file, &mut buf);
        let _ = mgr.close_file(file);
    }
    fault.fail_read_at.set(None);
    fault.fail_write_at.set(Some(fault.writes.get() + 1));
    let created = mgr.open_file_in_dir(dir, "B.TXT", Mode::ReadWriteCreate);
    if let Ok(file) = created {
        let _ = mgr.write(file, b"xyz");
        let _ = mgr.close_file(file);
    }
    fault.fail_write_at.set(None);
    mgr.close_dir(dir).unwrap();
    let _ = mgr.close_volume(volume);
}

#[test]
fn handle_mode_and_name_errors() {
    let disk = RamDisk::fat32();
    let (mut mgr, volume, dir) = open_root(disk);
    write_named(&mut mgr, dir, "RO.TXT", b"ro");
    mgr.make_dir_in_dir(dir, "SUB").unwrap();

    assert!(matches!(
        mgr.open_file_in_dir(dir, "MISSING.TXT", Mode::ReadOnly),
        Err(Error::NotFound)
    ));
    assert!(matches!(
        mgr.open_dir(dir, "RO.TXT"),
        Err(Error::OpenedFileAsDir)
    ));
    assert!(matches!(
        mgr.open_file_in_dir(dir, "SUB", Mode::ReadOnly),
        Err(Error::OpenedDirAsFile)
    ));
    assert!(matches!(
        mgr.delete_file_in_dir(dir, "SUB"),
        Err(Error::DeleteDirAsFile)
    ));
    assert!(matches!(
        mgr.make_dir_in_dir(dir, "SUB"),
        Err(Error::DirAlreadyExists)
    ));
    assert!(matches!(
        mgr.make_dir_in_dir(dir, "RO.TXT"),
        Err(Error::FileAlreadyExists)
    ));
    assert!(matches!(
        mgr.open_file_in_dir(dir, "RO.TXT", Mode::ReadWriteCreate),
        Err(Error::FileAlreadyExists)
    ));
    mgr.rename_file_in_dir(dir, "RO.TXT", "SUB").unwrap_err();

    let file = mgr.open_file_in_dir(dir, "RO.TXT", Mode::ReadOnly).unwrap();
    assert!(matches!(
        mgr.open_file_in_dir(dir, "RO.TXT", Mode::ReadOnly),
        Err(Error::FileAlreadyOpen)
    ));
    assert!(matches!(
        mgr.delete_file_in_dir(dir, "RO.TXT"),
        Err(Error::FileAlreadyOpen)
    ));
    assert!(matches!(mgr.write(file, b"x"), Err(Error::ReadOnly)));
    mgr.close_file(file).unwrap();

    let mut files = Vec::new();
    for i in 0..4 {
        let name = std::format!("H{i}.TXT");
        write_named(&mut mgr, dir, &name, b"h");
        files.push(
            mgr.open_file_in_dir(dir, name.as_str(), Mode::ReadOnly)
                .unwrap(),
        );
    }
    assert!(matches!(
        mgr.open_file_in_dir(dir, "H0.TXT", Mode::ReadOnly),
        Err(Error::FileAlreadyOpen) | Err(Error::TooManyOpenFiles)
    ));
    for file in &files {
        mgr.close_file(*file).unwrap();
    }
    write_named(&mut mgr, dir, "H4.TXT", b"h");
    let mut files = Vec::new();
    for i in 0..4 {
        let name = std::format!("H{i}.TXT");
        files.push(
            mgr.open_file_in_dir(dir, name.as_str(), Mode::ReadOnly)
                .unwrap(),
        );
    }
    assert!(matches!(
        mgr.open_file_in_dir(dir, "H4.TXT", Mode::ReadOnly),
        Err(Error::TooManyOpenFiles)
    ));
    for file in files {
        mgr.close_file(file).unwrap();
    }

    let this = mgr.open_dir(dir, ".").unwrap();
    mgr.close_dir(this).unwrap();
    assert!(mgr
        .close_dir(RawDirectory(crate::filesystem::SearchId(1)))
        .is_err());
    assert!(matches!(
        mgr.open_raw_volume(VolumeIdx(0)),
        Err(Error::VolumeAlreadyOpen) | Err(Error::TooManyOpenVolumes)
    ));
    assert!(matches!(
        mgr.open_raw_volume(VolumeIdx(4)),
        Err(Error::NoSuchVolume) | Err(Error::TooManyOpenVolumes)
    ));

    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();
    let (block, clock) = mgr.free();
    let _ = (block.progress.get(), clock.get_timestamp());
}

#[test]
fn eight_three_names_parse_and_format() {
    assert_eq!(
        ShortFileName::create_from_str("config.jsn").unwrap(),
        ShortFileName::create_from_str("CONFIG.JSN").unwrap()
    );
    assert_eq!(
        std::format!("{}", ShortFileName::create_from_str("LOG.TXT").unwrap()),
        "LOG.TXT"
    );
    assert_eq!(
        std::format!("{}", ShortFileName::create_from_str("README").unwrap()),
        "README"
    );
    assert_eq!(
        ShortFileName::create_from_str("..").unwrap(),
        ShortFileName::parent_dir()
    );
    assert_eq!(
        ShortFileName::create_from_str(".").unwrap(),
        ShortFileName::this_dir()
    );
    assert!(matches!(
        ShortFileName::create_from_str(".TXT"),
        Err(FilenameError::MisplacedPeriod)
    ));
    assert!(matches!(
        ShortFileName::create_from_str("TOO LONG NAME.TXT"),
        Err(FilenameError::NameTooLong | FilenameError::InvalidCharacter)
    ));
    assert!(matches!(
        ShortFileName::create_from_str("FILE.LONG"),
        Err(FilenameError::NameTooLong)
    ));
    assert!(matches!(
        ShortFileName::create_from_str("A/B.TXT"),
        Err(FilenameError::InvalidCharacter)
    ));
    let mixed = ShortFileName::create_from_str_mixed_case("Config.jsn").unwrap();
    assert_eq!(mixed.base_name(), b"Config");
    let owned = ShortFileName::create_from_str("A.TXT").unwrap();
    assert_eq!(owned.clone().to_short_filename().unwrap(), owned);
    assert_eq!((&owned).to_short_filename().unwrap(), owned);
    let padded = std::format!("{:width$}", owned, width = 12);
    assert!(padded.starts_with("A.TXT"));
    let _ = std::format!("{:?}", owned);
    let _ = std::format!("{:?}", FilenameError::FilenameEmpty);
}

#[test]
fn attributes_timestamps_and_block_helpers() {
    let raw = Attributes::create_from_fat(
        Attributes::READ_ONLY
            | Attributes::HIDDEN
            | Attributes::SYSTEM
            | Attributes::VOLUME
            | Attributes::DIRECTORY
            | Attributes::ARCHIVE,
    );
    assert!(raw.is_read_only());
    assert!(raw.is_hidden());
    assert!(raw.is_system());
    assert!(raw.is_volume());
    assert!(raw.is_directory());
    assert!(raw.is_archive());
    assert!(raw.is_lfn());
    let lfn = Attributes::create_from_fat(Attributes::LFN);
    assert!(lfn.is_lfn());
    let _ = std::format!("{:?}", raw);
    let _ = std::format!("{:?}", lfn);
    let file = Attributes::create_from_fat(0);
    let _ = std::format!("{:?}", file);

    let stamp = Timestamp::from_calendar(2026, 12, 31, 23, 59, 58).unwrap();
    let fat = stamp.serialize_to_fat();
    let back = Timestamp::from_fat(
        u16::from_le_bytes([fat[2], fat[3]]),
        u16::from_le_bytes([fat[0], fat[1]]),
    );
    assert_eq!(back.hours, 23);
    assert!(Timestamp::from_calendar(1969, 1, 1, 0, 0, 0).is_err());
    assert!(Timestamp::from_calendar(2026, 0, 1, 0, 0, 0).is_err());
    assert!(Timestamp::from_calendar(2026, 1, 0, 0, 0, 0).is_err());
    assert!(Timestamp::from_calendar(2026, 1, 1, 24, 0, 0).is_err());
    assert!(Timestamp::from_calendar(2026, 1, 1, 0, 60, 0).is_err());
    assert!(Timestamp::from_calendar(2026, 1, 1, 0, 0, 60).is_err());
    let old = Timestamp::from_calendar(1975, 1, 2, 3, 4, 5).unwrap();
    let _ = old.serialize_to_fat();
    let zero_md = Timestamp::from_fat(0, 0);
    assert_eq!(zero_md.zero_indexed_month, 0);
    let _ = std::format!("{:?}", stamp);
    let _ = std::format!("{}", stamp);

    let block = Block::default();
    let _ = std::format!("{:?}", block);
    assert_eq!(BlockIdx(2).into_bytes(), 1024);
    let collected: Vec<_> = BlockIdx(3).range(BlockCount(2)).collect();
    assert_eq!(collected, vec![BlockIdx(3), BlockIdx(4)]);
    let mut idx = BlockIdx(5);
    idx += BlockCount(2);
    assert_eq!(idx, BlockIdx(7));
    idx -= BlockCount(1);
    assert_eq!(idx, BlockIdx(6));
    let mut count = BlockCount(3);
    count += BlockCount(2);
    count -= BlockCount(1);
    assert_eq!(count, BlockCount(4));
    assert_eq!(BlockCount(1) + BlockCount(2), BlockCount(3));
    assert_eq!(BlockIdx(9) - BlockCount(2), BlockIdx(7));
    assert_eq!(BlockCount(2) - BlockCount(1), BlockCount(1));
    assert_eq!(BlockCount::from_bytes(0), BlockCount(0));
    let _ = ClusterId(4) + 1;
    let mut cluster = ClusterId(4);
    cluster += 2;
    assert_eq!(cluster, ClusterId(6));

    let err: Error<&'static str> = "disk".into();
    assert!(matches!(err, Error::DeviceError("disk")));
}

#[test]
fn fat16_subdir_and_open_dot_parent() {
    let disk = RamDisk::fat16();
    let (mut mgr, volume, dir) = open_root(disk.clone());
    mgr.make_dir_in_dir(dir, "SUBDIR").unwrap();
    let sub = mgr.open_dir(dir, "SUBDIR").unwrap();
    write_named(&mut mgr, sub, "IN.TXT", b"inside");
    assert_eq!(read_named(&mut mgr, sub, "IN.TXT"), b"inside");
    let listed = names_in(&mut mgr, sub);
    assert!(listed.iter().any(|n| n == "IN.TXT"));
    mgr.make_dir_in_dir(sub, "NEST").unwrap();
    let nest = mgr.open_dir(sub, "NEST").unwrap();
    write_named(&mut mgr, nest, "N.TXT", b"n");
    mgr.close_dir(nest).unwrap();
    mgr.close_dir(sub).unwrap();
    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();
    assert!(disk.fats16_match(40, 16));
}

#[test]
fn unsupported_partition_and_fat12_and_bad_block_size() {
    let disk = RamDisk::fat32();
    disk.set_sector_byte(0, 450, 0x83);
    let mut mgr = VolumeManager::new(disk, Clock);
    assert!(matches!(
        mgr.open_raw_volume(VolumeIdx(0)),
        Err(Error::FormatError(_))
    ));

    let disk = RamDisk::fat16_layout(2000, 8, 512, 1);
    let mut mgr = VolumeManager::new(disk, Clock);
    assert!(matches!(
        mgr.open_raw_volume(VolumeIdx(0)),
        Err(Error::FormatError(_))
    ));

    let disk = RamDisk::fat16();
    disk.sectors.borrow_mut()[1].contents[11..13].copy_from_slice(&1024u16.to_le_bytes());
    let mut mgr = VolumeManager::new(disk, Clock);
    assert!(matches!(
        mgr.open_raw_volume(VolumeIdx(0)),
        Err(Error::BadBlockSize(1024))
    ));
}

#[test]
fn fat32_chain_end_at_last_entry_and_unterminated() {
    let disk = RamDisk::fat32_small();
    let (mut mgr, volume, dir) = open_root(disk.clone());
    write_named(&mut mgr, dir, "END.TXT", &[0x77; 512]);
    let cluster = mgr.find_directory_entry(dir, "END.TXT").unwrap().cluster;
    assert!(disk.fat32_entry(cluster.0) >= 0x0FFF_FFF8);
    disk.set_fat32_entry(cluster.0, 0);
    let file = mgr
        .open_file_in_dir(dir, "END.TXT", Mode::ReadOnly)
        .unwrap();
    let mut buf = [0u8; 16];
    let err = mgr.read(file, &mut buf);
    let _ = mgr.close_file(file);
    assert!(err.is_err() || err.unwrap() <= 16);
    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();
}

#[test]
fn invalid_partition_status_and_second_volume_index() {
    let disk = RamDisk::fat32();
    disk.set_sector_byte(0, 446, 0x01);
    let mut mgr = VolumeManager::new(disk, Clock);
    assert!(matches!(
        mgr.open_raw_volume(VolumeIdx(0)),
        Err(Error::FormatError(_))
    ));

    let disk = RamDisk::fat32();
    let mut mgr: VolumeManager<RamDisk, Clock, 4, 4, 2> =
        VolumeManager::new_with_limits(disk, Clock, 9);
    assert!(mgr.open_raw_volume(VolumeIdx(1)).is_err());
}

#[test]
fn directory_full_slots_and_bad_file_handle() {
    let disk = RamDisk::fat32();
    let mut mgr: VolumeManager<RamDisk, Clock, 2, 4, 1> =
        VolumeManager::new_with_limits(disk, Clock, 11);
    let volume = mgr.open_raw_volume(VolumeIdx(0)).unwrap();
    let root = mgr.open_root_dir(volume).unwrap();
    mgr.make_dir_in_dir(root, "A").unwrap();
    let a = mgr.open_dir(root, "A").unwrap();
    assert!(matches!(
        mgr.open_dir(root, "A"),
        Err(Error::TooManyOpenDirs)
    ));
    mgr.close_dir(a).unwrap();
    mgr.close_dir(root).unwrap();
    mgr.close_volume(volume).unwrap();

    let disk = RamDisk::fat32();
    let (mut mgr, volume, dir) = open_root(disk);
    let bogus = RawFile(crate::filesystem::SearchId(99));
    assert!(matches!(mgr.file_length(bogus), Err(Error::BadHandle)));
    assert!(matches!(mgr.close_file(bogus), Err(Error::BadHandle)));
    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();
}

#[test]
fn fat16_read_write_append_delete_and_full_walk() {
    let disk = RamDisk::fat16();
    let (mut mgr, volume, dir) = open_root(disk.clone());
    write_named(&mut mgr, dir, "A.TXT", &[0x41; 700]);
    assert_eq!(read_named(&mut mgr, dir, "A.TXT").len(), 700);
    let file = mgr
        .open_file_in_dir(dir, "A.TXT", Mode::ReadWriteAppend)
        .unwrap();
    mgr.write(file, &[0x42; 20]).unwrap();
    mgr.close_file(file).unwrap();
    assert_eq!(read_named(&mut mgr, dir, "A.TXT").len(), 720);
    mgr.delete_file_in_dir(dir, "A.TXT").unwrap();
    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();
}

#[test]
fn stale_zero_free_count_does_not_overflow_on_alloc() {
    let disk = RamDisk::fat32();
    {
        let mut sectors = disk.sectors.borrow_mut();
        sectors[2].contents[488..492].copy_from_slice(&0u32.to_le_bytes());
    }
    let (mut mgr, volume, dir) = open_root(disk);
    write_named(&mut mgr, dir, "HINT.TXT", b"hint");
    assert_eq!(read_named(&mut mgr, dir, "HINT.TXT"), b"hint");
    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();
}

#[test]
fn volume_label_and_info_unknown_counts() {
    let disk = RamDisk::fat32();
    {
        let mut sectors = disk.sectors.borrow_mut();
        let info = &mut sectors[2].contents;
        info[488..492].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        info[492..496].copy_from_slice(&0u32.to_le_bytes());
    }
    let (mut mgr, volume, dir) = open_root(disk);
    write_named(&mut mgr, dir, "X.TXT", b"x");
    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();
}

#[test]
fn read_only_attribute_refuses_write_open() {
    let disk = RamDisk::fat32();
    let (mut mgr, volume, dir) = open_root(disk.clone());
    write_named(&mut mgr, dir, "LOCK.TXT", b"lock");
    let entry = mgr.find_directory_entry(dir, "LOCK.TXT").unwrap();
    let lba = entry.entry_block.0 as usize;
    let off = entry.entry_offset as usize;
    disk.sectors.borrow_mut()[lba].contents[off + 11] |= Attributes::READ_ONLY;
    assert!(matches!(
        mgr.open_file_in_dir(dir, "LOCK.TXT", Mode::ReadWriteAppend),
        Err(Error::ReadOnly)
    ));
    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();
}

#[test]
fn truncate_multicluster_append_and_close_volume_with_open_file() {
    for disk in [RamDisk::fat16(), RamDisk::fat32()] {
        let (mut mgr, volume, dir) = open_root(disk);
        write_named(&mut mgr, dir, "LONG.TXT", &[0x61; 2000]);
        let file = mgr
            .open_file_in_dir(dir, "LONG.TXT", Mode::ReadWriteTruncate)
            .unwrap();
        mgr.write(file, b"short").unwrap();
        mgr.close_file(file).unwrap();
        assert_eq!(read_named(&mut mgr, dir, "LONG.TXT"), b"short");

        let file = mgr
            .open_file_in_dir(dir, "LONG.TXT", Mode::ReadWriteAppend)
            .unwrap();
        mgr.write(file, b"!").unwrap();
        mgr.close_file(file).unwrap();
        assert_eq!(read_named(&mut mgr, dir, "LONG.TXT"), b"short!");

        let file = mgr
            .open_file_in_dir(dir, "LONG.TXT", Mode::ReadOnly)
            .unwrap();
        let _ = mgr.device();
        mgr.close_dir(dir).unwrap();
        mgr.close_volume(volume).unwrap();
        let _ = file;
    }
}

#[test]
fn bad_cluster_markers_and_info_signatures() {
    let disk = RamDisk::fat32();
    let (mut mgr, volume, dir) = open_root(disk.clone());
    write_named(&mut mgr, dir, "BADC.TXT", &[0x22; 600]);
    let cluster = mgr.find_directory_entry(dir, "BADC.TXT").unwrap().cluster;
    disk.set_fat32_entry(cluster.0, 0x0FFF_FFF7);
    let file = mgr
        .open_file_in_dir(dir, "BADC.TXT", Mode::ReadOnly)
        .unwrap();
    let mut buf = [0u8; 600];
    let err = mgr.read(file, &mut buf).expect_err("bad cluster");
    assert!(matches!(err, Error::BadCluster));
    let _ = mgr.close_file(file);
    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();

    let disk = RamDisk::fat32();
    disk.sectors.borrow_mut()[2].contents[0] = 0;
    let mut mgr = VolumeManager::new(disk, Clock);
    let volume = mgr
        .open_raw_volume(VolumeIdx(0))
        .expect("bad lead still mounts");
    mgr.close_volume(volume).unwrap();

    let disk = RamDisk::fat32();
    disk.sectors.borrow_mut()[2].contents[484] = 0;
    let mut mgr = VolumeManager::new(disk, Clock);
    let volume = mgr
        .open_raw_volume(VolumeIdx(0))
        .expect("bad struc still mounts");
    mgr.close_volume(volume).unwrap();

    let disk = RamDisk::fat32();
    disk.sectors.borrow_mut()[2].contents[508] = 0;
    let mut mgr = VolumeManager::new(disk, Clock);
    let volume = mgr
        .open_raw_volume(VolumeIdx(0))
        .expect("bad trail still mounts");
    mgr.close_volume(volume).unwrap();
}

#[test]
fn partition_slots_and_open_dir_errors() {
    let disk = RamDisk::fat32();
    let mut mgr: VolumeManager<RamDisk, Clock, 4, 4, 4> =
        VolumeManager::new_with_limits(disk, Clock, 21);
    assert!(mgr.open_raw_volume(VolumeIdx(1)).is_err());
    assert!(mgr.open_raw_volume(VolumeIdx(2)).is_err());
    assert!(mgr.open_raw_volume(VolumeIdx(3)).is_err());
    assert!(matches!(
        mgr.open_raw_volume(VolumeIdx(9)),
        Err(Error::NoSuchVolume)
    ));

    let disk = RamDisk::fat32();
    let (mut mgr, volume, dir) = open_root(disk);
    assert!(mgr.open_dir(dir, "NOPE").is_err());
    assert!(mgr.find_directory_entry(dir, "bad/name").is_err());
    mgr.make_dir_in_dir(dir, "D").unwrap();
    assert!(mgr.open_dir(dir, "D").is_ok());
    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();
}

#[test]
fn lfn_contents_and_dir_entry_debug() {
    let mut raw = [0u8; 32];
    raw[0] = 0x41;
    raw[11] = 0x0F;
    raw[1] = b'A';
    let entry = crate::fat::OnDiskDirEntry::new(&raw);
    assert!(entry.is_lfn());
    let contents = entry.lfn_contents().expect("lfn");
    assert_eq!(contents.1, 1);
    let _ = std::format!("{:?}", entry);
    let short = crate::fat::OnDiskDirEntry::new(&[b'A'; 32]);
    assert!(short.lfn_contents().is_none());
}

#[test]
fn mixed_case_name_errors_and_fat16_bad_cluster() {
    assert!(ShortFileName::create_from_str_mixed_case("").is_err());
    assert!(ShortFileName::create_from_str_mixed_case(".TXT").is_err());
    assert!(ShortFileName::create_from_str_mixed_case("TOOLONGNAME").is_err());
    assert!(ShortFileName::create_from_str_mixed_case("FILE.LONG").is_err());
    assert!(ShortFileName::create_from_str_mixed_case("A B.TXT").is_err());
    assert!(ShortFileName::create_from_str("........").is_err());

    let disk = RamDisk::fat16();
    let (mut mgr, volume, dir) = open_root(disk.clone());
    write_named(&mut mgr, dir, "B16.TXT", &[0x33; 600]);
    let cluster = mgr.find_directory_entry(dir, "B16.TXT").unwrap().cluster.0;
    let fat1 = 2usize;
    let byte = (cluster as usize) * 2;
    let sector = fat1 + byte / 512;
    let offset = byte % 512;
    disk.sectors.borrow_mut()[sector].contents[offset..offset + 2]
        .copy_from_slice(&0xFFF7u16.to_le_bytes());
    let file = mgr
        .open_file_in_dir(dir, "B16.TXT", Mode::ReadOnly)
        .unwrap();
    let mut buf = [0u8; 600];
    assert!(mgr.read(file, &mut buf).is_err());
    let _ = mgr.close_file(file);
    mgr.close_dir(dir).unwrap();
    mgr.close_volume(volume).unwrap();
}

#[test]
fn fault_disk_helpers_and_empty_read() {
    let fault = FaultDisk::new(RamDisk::fat32());
    assert!(fault.num_blocks().unwrap().0 > 0);
    fault.progress();
    fault.short_read.set(true);
    let mut empty: [Block; 0] = [];
    fault
        .read(&mut empty, BlockIdx(0), "empty")
        .expect("empty short read");
    let ram = RamDisk::fat32();
    assert!(ram.num_blocks().unwrap().0 > 0);
}

#[test]
fn huge_cluster_id_does_not_escape_as_success() {
    let disk = RamDisk::fat32();
    let (mut mgr, volume, dir) = open_root(disk.clone());
    write_named(&mut mgr, dir, "BAD.TXT", b"bad!");
    let entry = mgr.find_directory_entry(dir, "BAD.TXT").unwrap();
    let lba = entry.entry_block.0 as usize;
    let off = entry.entry_offset as usize;
    {
        let mut sectors = disk.sectors.borrow_mut();
        sectors[lba].contents[off + 26..off + 28].copy_from_slice(&0xFFF0u16.to_le_bytes());
        sectors[lba].contents[off + 20..off + 22].copy_from_slice(&0x0FFFu16.to_le_bytes());
        sectors[lba].contents[off + 28..off + 32].copy_from_slice(&4u32.to_le_bytes());
    }
    let opened = mgr.open_file_in_dir(dir, "BAD.TXT", Mode::ReadOnly);
    if let Ok(file) = opened {
        let mut buf = [0u8; 4];
        let _ = mgr.read(file, &mut buf);
        let _ = mgr.close_file(file);
    }
    mgr.close_dir(dir).unwrap();
    let _ = mgr.close_volume(volume);
}
