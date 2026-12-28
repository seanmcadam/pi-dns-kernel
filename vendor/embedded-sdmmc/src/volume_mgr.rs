//! The Volume Manager implementation.
//!
//! The volume manager handles partitions and open files on a block device.

use byteorder::{ByteOrder, LittleEndian};
use core::convert::TryFrom;

use crate::fat::{self, BlockCache, OnDiskDirEntry, RESERVED_ENTRIES};

use crate::filesystem::{
    Attributes, ClusterId, DirEntry, DirectoryInfo, FileInfo, Mode, RawDirectory, RawFile,
    SearchIdGenerator, TimeSource, ToShortFileName, MAX_FILE_SIZE,
};
use crate::{
    debug, Block, BlockCount, BlockDevice, BlockIdx, Error, RawVolume, ShortFileName, VolumeIdx,
    VolumeInfo, VolumeType, PARTITION_ID_FAT16, PARTITION_ID_FAT16_LBA, PARTITION_ID_FAT32_CHS_LBA,
    PARTITION_ID_FAT32_LBA,
};
use heapless::Vec;

/// Sectors moved by one CMD18/CMD25. Eight keeps the temporary buffer
/// inside a 64 KiB kernel stack and still covers a 4 KiB cluster.
const BURST: usize = 8;

fn burst_blocks() -> [Block; BURST] {
    [
        Block::new(),
        Block::new(),
        Block::new(),
        Block::new(),
        Block::new(),
        Block::new(),
        Block::new(),
        Block::new(),
    ]
}

/// Wraps a block device and gives access to the FAT-formatted volumes within
/// it.
///
/// Tracks which files and directories are open, to prevent you from deleting
/// a file or directory you currently have open.
#[derive(Debug)]
pub struct VolumeManager<
    D,
    T,
    const MAX_DIRS: usize = 4,
    const MAX_FILES: usize = 4,
    const MAX_VOLUMES: usize = 1,
> where
    D: BlockDevice,
    T: TimeSource,
    <D as BlockDevice>::Error: core::fmt::Debug,
{
    pub(crate) block_device: D,
    pub(crate) time_source: T,
    id_generator: SearchIdGenerator,
    open_volumes: Vec<VolumeInfo, MAX_VOLUMES>,
    open_dirs: Vec<DirectoryInfo, MAX_DIRS>,
    open_files: Vec<FileInfo, MAX_FILES>,
}

impl<D, T> VolumeManager<D, T, 4, 4>
where
    D: BlockDevice,
    T: TimeSource,
    <D as BlockDevice>::Error: core::fmt::Debug,
{
    /// Create a new Volume Manager using a generic `BlockDevice`. From this
    /// object we can open volumes (partitions) and with those we can open
    /// files.
    ///
    /// This creates a `VolumeManager` with default values
    /// MAX_DIRS = 4, MAX_FILES = 4, MAX_VOLUMES = 1. Call `VolumeManager::new_with_limits(block_device, time_source)`
    /// if you need different limits.
    pub fn new(block_device: D, time_source: T) -> VolumeManager<D, T, 4, 4, 1> {
        // Pick a random starting point for the IDs that's not zero, because
        // zero doesn't stand out in the logs.
        Self::new_with_limits(block_device, time_source, 5000)
    }
}

impl<D, T, const MAX_DIRS: usize, const MAX_FILES: usize, const MAX_VOLUMES: usize>
    VolumeManager<D, T, MAX_DIRS, MAX_FILES, MAX_VOLUMES>
where
    D: BlockDevice,
    T: TimeSource,
    <D as BlockDevice>::Error: core::fmt::Debug,
{
    /// Create a new Volume Manager using a generic `BlockDevice`. From this
    /// object we can open volumes (partitions) and with those we can open
    /// files.
    ///
    /// You can also give an offset for all the IDs this volume manager
    /// generates, which might help you find the IDs in your logs when
    /// debugging.
    pub fn new_with_limits(
        block_device: D,
        time_source: T,
        id_offset: u32,
    ) -> VolumeManager<D, T, MAX_DIRS, MAX_FILES, MAX_VOLUMES> {
        debug!("Creating new embedded-sdmmc::VolumeManager");
        VolumeManager {
            block_device,
            time_source,
            id_generator: SearchIdGenerator::new(id_offset),
            open_volumes: Vec::new(),
            open_dirs: Vec::new(),
            open_files: Vec::new(),
        }
    }

    /// Temporarily get access to the underlying block device.
    pub fn device(&mut self) -> &mut D {
        &mut self.block_device
    }

    /// Get a volume (or partition) based on entries in the Master Boot Record.
    ///
    /// We do not support GUID Partition Table disks. Nor do we support any
    /// concept of drive letters - that is for a higher layer to handle.
    ///
    /// This function gives you a `RawVolume` and you must close the volume by
    /// calling `VolumeManager::close_volume`.
    pub fn open_raw_volume(&mut self, volume_idx: VolumeIdx) -> Result<RawVolume, Error<D::Error>> {
        const PARTITION1_START: usize = 446;
        const PARTITION2_START: usize = PARTITION1_START + PARTITION_INFO_LENGTH;
        const PARTITION3_START: usize = PARTITION2_START + PARTITION_INFO_LENGTH;
        const PARTITION4_START: usize = PARTITION3_START + PARTITION_INFO_LENGTH;
        const FOOTER_START: usize = 510;
        const FOOTER_VALUE: u16 = 0xAA55;
        const PARTITION_INFO_LENGTH: usize = 16;
        const PARTITION_INFO_STATUS_INDEX: usize = 0;
        const PARTITION_INFO_TYPE_INDEX: usize = 4;
        const PARTITION_INFO_LBA_START_INDEX: usize = 8;
        const PARTITION_INFO_NUM_BLOCKS_INDEX: usize = 12;

        if self.open_volumes.is_full() {
            return Err(Error::TooManyOpenVolumes);
        }

        for v in self.open_volumes.iter() {
            if v.idx == volume_idx {
                return Err(Error::VolumeAlreadyOpen);
            }
        }

        let (part_type, lba_start, num_blocks) = {
            let mut blocks = [Block::new()];
            self.block_device
                .read(&mut blocks, BlockIdx(0), "read_mbr")
                .map_err(Error::DeviceError)?;
            let block = &blocks[0];
            // We only support Master Boot Record (MBR) partitioned cards, not
            // GUID Partition Table (GPT)
            if LittleEndian::read_u16(&block[FOOTER_START..FOOTER_START + 2]) != FOOTER_VALUE {
                return Err(Error::FormatError("Invalid MBR signature"));
            }
            let partition = match volume_idx {
                VolumeIdx(0) => {
                    &block[PARTITION1_START..(PARTITION1_START + PARTITION_INFO_LENGTH)]
                }
                VolumeIdx(1) => {
                    &block[PARTITION2_START..(PARTITION2_START + PARTITION_INFO_LENGTH)]
                }
                VolumeIdx(2) => {
                    &block[PARTITION3_START..(PARTITION3_START + PARTITION_INFO_LENGTH)]
                }
                VolumeIdx(3) => {
                    &block[PARTITION4_START..(PARTITION4_START + PARTITION_INFO_LENGTH)]
                }
                _ => {
                    return Err(Error::NoSuchVolume);
                }
            };
            // Only 0x80 and 0x00 are valid (bootable, and non-bootable)
            if (partition[PARTITION_INFO_STATUS_INDEX] & 0x7F) != 0x00 {
                return Err(Error::FormatError("Invalid partition status"));
            }
            let lba_start = LittleEndian::read_u32(
                &partition[PARTITION_INFO_LBA_START_INDEX..(PARTITION_INFO_LBA_START_INDEX + 4)],
            );
            let num_blocks = LittleEndian::read_u32(
                &partition[PARTITION_INFO_NUM_BLOCKS_INDEX..(PARTITION_INFO_NUM_BLOCKS_INDEX + 4)],
            );
            (
                partition[PARTITION_INFO_TYPE_INDEX],
                BlockIdx(lba_start),
                BlockCount(num_blocks),
            )
        };
        match part_type {
            PARTITION_ID_FAT32_CHS_LBA
            | PARTITION_ID_FAT32_LBA
            | PARTITION_ID_FAT16_LBA
            | PARTITION_ID_FAT16 => {
                let volume = fat::parse_volume(&self.block_device, lba_start, num_blocks)?;
                let id = RawVolume(self.id_generator.get());
                let info = VolumeInfo {
                    volume_id: id,
                    idx: volume_idx,
                    volume_type: volume,
                };
                // We already checked for space
                self.open_volumes.push(info).unwrap();
                Ok(id)
            }
            _ => Err(Error::FormatError("Partition type not supported")),
        }
    }

    /// Open the volume's root directory.
    ///
    /// You can then read the directory entries with `iterate_dir`, or you can
    /// use `open_file_in_dir`.
    pub fn open_root_dir(&mut self, volume: RawVolume) -> Result<RawDirectory, Error<D::Error>> {
        // Opening a root directory twice is OK

        let directory_id = RawDirectory(self.id_generator.get());
        let dir_info = DirectoryInfo {
            volume_id: volume,
            cluster: ClusterId::ROOT_DIR,
            directory_id,
        };

        self.open_dirs
            .push(dir_info)
            .map_err(|_| Error::TooManyOpenDirs)?;

        Ok(directory_id)
    }

    /// Open a directory.
    ///
    /// You can then read the directory entries with `iterate_dir` and `open_file_in_dir`.
    ///
    /// Passing "." as the name results in opening the `parent_dir` a second time.
    pub fn open_dir<N>(
        &mut self,
        parent_dir: RawDirectory,
        name: N,
    ) -> Result<RawDirectory, Error<D::Error>>
    where
        N: ToShortFileName,
    {
        if self.open_dirs.is_full() {
            return Err(Error::TooManyOpenDirs);
        }

        // Find dir by ID
        let parent_dir_idx = self.get_dir_by_id(parent_dir)?;
        let volume_idx = self.get_volume_by_id(self.open_dirs[parent_dir_idx].volume_id)?;
        let short_file_name = name.to_short_filename().map_err(Error::FilenameError)?;
        let parent_dir_info = &self.open_dirs[parent_dir_idx];

        // Open the directory
        if short_file_name == ShortFileName::this_dir() {
            // short-cut (root dir doesn't have ".")
            let directory_id = RawDirectory(self.id_generator.get());
            let dir_info = DirectoryInfo {
                directory_id,
                volume_id: self.open_volumes[volume_idx].volume_id,
                cluster: parent_dir_info.cluster,
            };

            self.open_dirs
                .push(dir_info)
                .map_err(|_| Error::TooManyOpenDirs)?;

            return Ok(directory_id);
        }

        let dir_entry = match &self.open_volumes[volume_idx].volume_type {
            VolumeType::Fat(fat) => {
                fat.find_directory_entry(&self.block_device, parent_dir_info, &short_file_name)?
            }
        };

        debug!("Found dir entry: {:?}", dir_entry);

        if !dir_entry.attributes.is_directory() {
            return Err(Error::OpenedFileAsDir);
        }

        // We don't check if the directory is already open - directories hold
        // no cached state and so opening a directory twice is allowable.

        // Remember this open directory.
        let directory_id = RawDirectory(self.id_generator.get());
        let dir_info = DirectoryInfo {
            directory_id,
            volume_id: self.open_volumes[volume_idx].volume_id,
            cluster: dir_entry.cluster,
        };

        self.open_dirs
            .push(dir_info)
            .map_err(|_| Error::TooManyOpenDirs)?;

        Ok(directory_id)
    }

    /// Close a directory. You cannot perform operations on an open directory
    /// and so must close it if you want to do something with it.
    pub fn close_dir(&mut self, directory: RawDirectory) -> Result<(), Error<D::Error>> {
        for (idx, info) in self.open_dirs.iter().enumerate() {
            if directory == info.directory_id {
                self.open_dirs.swap_remove(idx);
                return Ok(());
            }
        }
        Err(Error::BadHandle)
    }

    /// Close a volume.
    ///
    /// Files and directories still open on it are closed first. The FAT32
    /// FSInfo sector is advisory: a failure while writing it must not leave
    /// the volume in `open_volumes`. This manager is often built with
    /// `MAX_VOLUMES = 1`, and a slot that survives `close_volume` makes the
    /// next `open_raw_volume` return `TooManyOpenVolumes`.
    pub fn close_volume(&mut self, volume: RawVolume) -> Result<(), Error<D::Error>> {
        let mut first_err = None;
        while let Some(file_id) = self
            .open_files
            .iter()
            .find(|info| info.volume_id == volume)
            .map(|info| info.file_id)
        {
            let before = self.open_files.len();
            if let Err(err) = self.close_file(file_id) {
                first_err = first_err.or(Some(err));
            }
            if self.open_files.len() == before {
                self.open_files.retain(|info| info.file_id != file_id);
            }
        }
        self.open_dirs.retain(|info| info.volume_id != volume);

        let volume_idx = match self.get_volume_by_id(volume) {
            Ok(idx) => idx,
            Err(err) => return Err(first_err.unwrap_or(err)),
        };
        match &mut self.open_volumes[volume_idx].volume_type {
            VolumeType::Fat(fat) => {
                // Counts in the info sector are hints. Drop the slot either way.
                let _ = fat.update_info_sector(&self.block_device);
            }
        }
        self.open_volumes.swap_remove(volume_idx);
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Look in a directory for a named file.
    pub fn find_directory_entry<N>(
        &mut self,
        directory: RawDirectory,
        name: N,
    ) -> Result<DirEntry, Error<D::Error>>
    where
        N: ToShortFileName,
    {
        let directory_idx = self.get_dir_by_id(directory)?;
        let volume_idx = self.get_volume_by_id(self.open_dirs[directory_idx].volume_id)?;
        match &self.open_volumes[volume_idx].volume_type {
            VolumeType::Fat(fat) => {
                let sfn = name.to_short_filename().map_err(Error::FilenameError)?;
                fat.find_directory_entry(&self.block_device, &self.open_dirs[directory_idx], &sfn)
            }
        }
    }

    /// Call a callback function for each directory entry in a directory.
    pub fn iterate_dir<F>(
        &mut self,
        directory: RawDirectory,
        func: F,
    ) -> Result<(), Error<D::Error>>
    where
        F: FnMut(&DirEntry),
    {
        let directory_idx = self.get_dir_by_id(directory)?;
        let volume_idx = self.get_volume_by_id(self.open_dirs[directory_idx].volume_id)?;
        match &self.open_volumes[volume_idx].volume_type {
            VolumeType::Fat(fat) => {
                fat.iterate_dir(&self.block_device, &self.open_dirs[directory_idx], func)
            }
        }
    }

    /// Open a file from a DirEntry. This is obtained by calling iterate_dir.
    ///
    /// # Safety
    ///
    /// The DirEntry must be a valid DirEntry read from disk, and not just
    /// random numbers.
    unsafe fn open_dir_entry(
        &mut self,
        volume: RawVolume,
        dir_entry: DirEntry,
        mode: Mode,
    ) -> Result<RawFile, Error<D::Error>> {
        // This check is load-bearing - we do an unchecked push later.
        if self.open_files.is_full() {
            return Err(Error::TooManyOpenFiles);
        }

        if dir_entry.attributes.is_read_only() && mode != Mode::ReadOnly {
            return Err(Error::ReadOnly);
        }

        if dir_entry.attributes.is_directory() {
            return Err(Error::OpenedDirAsFile);
        }

        // Check it's not already open
        if self.file_is_open(volume, &dir_entry) {
            return Err(Error::FileAlreadyOpen);
        }

        let mode = solve_mode_variant(mode, true);
        let file_id = RawFile(self.id_generator.get());

        let file = match mode {
            Mode::ReadOnly => FileInfo {
                file_id,
                volume_id: volume,
                current_cluster: (0, dir_entry.cluster),
                current_offset: 0,
                mode,
                entry: dir_entry,
                dirty: false,
            },
            Mode::ReadWriteAppend => {
                let mut file = FileInfo {
                    file_id,
                    volume_id: volume,
                    current_cluster: (0, dir_entry.cluster),
                    current_offset: 0,
                    mode,
                    entry: dir_entry,
                    dirty: false,
                };
                // seek_from_end with 0 can't fail
                file.seek_from_end(0).ok();
                file
            }
            Mode::ReadWriteTruncate => {
                let mut file = FileInfo {
                    file_id,
                    volume_id: volume,
                    current_cluster: (0, dir_entry.cluster),
                    current_offset: 0,
                    mode,
                    entry: dir_entry,
                    dirty: false,
                };
                let volume_idx = self.get_volume_by_id(volume)?;
                match &mut self.open_volumes[volume_idx].volume_type {
                    VolumeType::Fat(fat) => {
                        fat.truncate_cluster_chain(&self.block_device, file.entry.cluster)?
                    }
                };
                file.update_length(0);
                match &self.open_volumes[volume_idx].volume_type {
                    VolumeType::Fat(fat) => {
                        file.entry.mtime = self.time_source.get_timestamp();
                        fat.write_entry_to_disk(&self.block_device, &file.entry)?;
                    }
                };

                file
            }
            _ => return Err(Error::Unsupported),
        };

        // Remember this open file - can't be full as we checked already
        unsafe {
            self.open_files.push_unchecked(file);
        }

        Ok(file_id)
    }

    /// Open a file with the given full path. A file can only be opened once.
    pub fn open_file_in_dir<N>(
        &mut self,
        directory: RawDirectory,
        name: N,
        mode: Mode,
    ) -> Result<RawFile, Error<D::Error>>
    where
        N: ToShortFileName,
    {
        // This check is load-bearing - we do an unchecked push later.
        if self.open_files.is_full() {
            return Err(Error::TooManyOpenFiles);
        }

        let directory_idx = self.get_dir_by_id(directory)?;
        let directory_info = &self.open_dirs[directory_idx];
        let volume_id = self.open_dirs[directory_idx].volume_id;
        let volume_idx = self.get_volume_by_id(volume_id)?;
        let volume_info = &self.open_volumes[volume_idx];
        let sfn = name.to_short_filename().map_err(Error::FilenameError)?;

        let dir_entry = match &volume_info.volume_type {
            VolumeType::Fat(fat) => {
                fat.find_directory_entry(&self.block_device, directory_info, &sfn)
            }
        };

        let dir_entry = match dir_entry {
            Ok(entry) => {
                // we are opening an existing file
                Some(entry)
            }
            Err(_)
                if (mode == Mode::ReadWriteCreate)
                    | (mode == Mode::ReadWriteCreateOrTruncate)
                    | (mode == Mode::ReadWriteCreateOrAppend) =>
            {
                // We are opening a non-existant file, but that's OK because they
                // asked us to create it
                None
            }
            _ => {
                // We are opening a non-existant file, and that's not OK.
                return Err(Error::NotFound);
            }
        };

        // Check if it's open already
        if let Some(dir_entry) = &dir_entry {
            if self.file_is_open(volume_info.volume_id, dir_entry) {
                return Err(Error::FileAlreadyOpen);
            }
        }

        let mode = solve_mode_variant(mode, dir_entry.is_some());

        match mode {
            Mode::ReadWriteCreate => {
                if dir_entry.is_some() {
                    return Err(Error::FileAlreadyExists);
                }
                let att = Attributes::create_from_fat(0);
                let volume_idx = self.get_volume_by_id(volume_id)?;
                let entry = match &mut self.open_volumes[volume_idx].volume_type {
                    VolumeType::Fat(fat) => fat.write_new_directory_entry(
                        &self.block_device,
                        &self.time_source,
                        directory_info.cluster,
                        sfn,
                        att,
                    )?,
                };

                let file_id = RawFile(self.id_generator.get());

                let file = FileInfo {
                    file_id,
                    volume_id,
                    current_cluster: (0, entry.cluster),
                    current_offset: 0,
                    mode,
                    entry,
                    dirty: false,
                };

                // Remember this open file - can't be full as we checked already
                unsafe {
                    self.open_files.push_unchecked(file);
                }

                Ok(file_id)
            }
            _ => {
                // Safe to unwrap, since we actually have an entry if we got here
                let dir_entry = dir_entry.unwrap();
                // Safety: We read this dir entry off disk and didn't change it
                unsafe { self.open_dir_entry(volume_id, dir_entry, mode) }
            }
        }
    }

    /// Delete a closed file with the given filename, if it exists.
    pub fn delete_file_in_dir<N>(
        &mut self,
        directory: RawDirectory,
        name: N,
    ) -> Result<(), Error<D::Error>>
    where
        N: ToShortFileName,
    {
        let dir_idx = self.get_dir_by_id(directory)?;
        let dir_info = DirectoryInfo {
            directory_id: directory,
            volume_id: self.open_dirs[dir_idx].volume_id,
            cluster: self.open_dirs[dir_idx].cluster,
        };
        let volume_idx = self.get_volume_by_id(dir_info.volume_id)?;
        let sfn = name.to_short_filename().map_err(Error::FilenameError)?;

        let dir_entry = match &self.open_volumes[volume_idx].volume_type {
            VolumeType::Fat(fat) => fat.find_directory_entry(&self.block_device, &dir_info, &sfn),
        }?;

        if dir_entry.attributes.is_directory() {
            return Err(Error::DeleteDirAsFile);
        }

        if self.file_is_open(dir_info.volume_id, &dir_entry) {
            return Err(Error::FileAlreadyOpen);
        }

        let volume_idx = self.get_volume_by_id(dir_info.volume_id)?;
        match &mut self.open_volumes[volume_idx].volume_type {
            VolumeType::Fat(fat) => {
                // Unlink the name first so a power loss cannot leave a live
                // directory entry pointing at clusters that have been freed.
                fat.delete_directory_entry(&self.block_device, &dir_info, &sfn)?;
                fat.free_cluster_chain(&self.block_device, dir_entry.cluster)?;
            }
        }

        Ok(())
    }

    /// Change the 8.3 name of a closed file. The directory entry is rewritten
    /// in place, so the cluster chain stays put. The destination name must
    /// not already exist.
    pub fn rename_file_in_dir<N, M>(
        &mut self,
        directory: RawDirectory,
        from: N,
        to: M,
    ) -> Result<(), Error<D::Error>>
    where
        N: ToShortFileName,
        M: ToShortFileName,
    {
        let from = from.to_short_filename().map_err(Error::FilenameError)?;
        let to = to.to_short_filename().map_err(Error::FilenameError)?;
        if from == to {
            return Ok(());
        }
        let dir_idx = self.get_dir_by_id(directory)?;
        let dir_info = DirectoryInfo {
            directory_id: directory,
            volume_id: self.open_dirs[dir_idx].volume_id,
            cluster: self.open_dirs[dir_idx].cluster,
        };
        let volume_idx = self.get_volume_by_id(dir_info.volume_id)?;
        let dest = match &self.open_volumes[volume_idx].volume_type {
            VolumeType::Fat(fat) => fat.find_directory_entry(&self.block_device, &dir_info, &to),
        };
        if dest.is_ok() {
            return Err(Error::FormatError("destination exists"));
        }
        let volume_idx = self.get_volume_by_id(dir_info.volume_id)?;
        let entry = match &self.open_volumes[volume_idx].volume_type {
            VolumeType::Fat(fat) => {
                fat.find_directory_entry(&self.block_device, &dir_info, &from)?
            }
        };
        if entry.attributes.is_directory() {
            return Err(Error::DeleteDirAsFile);
        }
        if self.file_is_open(dir_info.volume_id, &entry) {
            return Err(Error::FileAlreadyOpen);
        }
        let mut blocks = [Block::new()];
        self.block_device
            .read(&mut blocks, entry.entry_block, "rename")
            .map_err(Error::DeviceError)?;
        let start = entry.entry_offset as usize;
        let end = start + 11;
        if end > blocks[0].contents.len() {
            return Err(Error::FormatError("directory entry offset"));
        }
        blocks[0].contents[start..end].copy_from_slice(&to.contents);
        self.block_device
            .write(&blocks, entry.entry_block)
            .map_err(Error::DeviceError)?;
        Ok(())
    }

    /// Check if a file is open
    ///
    /// Returns `true` if it's open, `false`, otherwise.
    fn file_is_open(&self, volume: RawVolume, dir_entry: &DirEntry) -> bool {
        for f in self.open_files.iter() {
            if f.volume_id == volume
                && f.entry.entry_block == dir_entry.entry_block
                && f.entry.entry_offset == dir_entry.entry_offset
            {
                return true;
            }
        }
        false
    }

    /// Read from an open file.
    pub fn read(&mut self, file: RawFile, buffer: &mut [u8]) -> Result<usize, Error<D::Error>> {
        let file_idx = self.get_file_by_id(file)?;
        let volume_idx = self.get_volume_by_id(self.open_files[file_idx].volume_id)?;
        // Calculate which file block the current offset lies within
        // While there is more to read, read the block and copy in to the buffer.
        // If we need to find the next cluster, walk the FAT.
        let mut space = buffer.len();
        let mut read = 0;
        while space > 0 && !self.open_files[file_idx].eof() {
            let mut current_cluster = self.open_files[file_idx].current_cluster;
            let (block_idx, block_offset, block_avail) = self.find_data_on_disk(
                volume_idx,
                &mut current_cluster,
                self.open_files[file_idx].entry.cluster,
                self.open_files[file_idx].current_offset,
            )?;
            self.open_files[file_idx].current_cluster = current_cluster;
            let file_left = self.open_files[file_idx].left() as usize;
            let burst_n = self.contiguous_sectors(
                volume_idx,
                current_cluster.0,
                self.open_files[file_idx].current_offset,
                block_offset,
                space.min(file_left),
            );
            if burst_n >= 2 {
                let mut blocks = burst_blocks();
                self.block_device
                    .read(&mut blocks[..burst_n], block_idx, "read")
                    .map_err(Error::DeviceError)?;
                let bytes = burst_n * Block::LEN;
                let mut at = read;
                for block in &blocks[..burst_n] {
                    buffer[at..at + Block::LEN].copy_from_slice(&block.contents);
                    at += Block::LEN;
                }
                read += bytes;
                space -= bytes;
                self.open_files[file_idx]
                    .seek_from_current(bytes as i32)
                    .unwrap();
                continue;
            }
            let mut blocks = [Block::new()];
            self.block_device
                .read(&mut blocks, block_idx, "read")
                .map_err(Error::DeviceError)?;
            let block = &blocks[0];
            let to_copy = block_avail
                .min(space)
                .min(self.open_files[file_idx].left() as usize);
            assert!(to_copy != 0);
            buffer[read..read + to_copy]
                .copy_from_slice(&block[block_offset..block_offset + to_copy]);
            read += to_copy;
            space -= to_copy;
            self.open_files[file_idx]
                .seek_from_current(to_copy as i32)
                .unwrap();
        }
        Ok(read)
    }

    /// Write to a open file.
    pub fn write(&mut self, file: RawFile, buffer: &[u8]) -> Result<(), Error<D::Error>> {
        #[cfg(feature = "defmt-log")]
        debug!("write(file={:?}, buffer={:x}", file, buffer);

        #[cfg(feature = "log")]
        debug!("write(file={:?}, buffer={:x?}", file, buffer);

        // Clone this so we can touch our other structures. Need to ensure we
        // write it back at the end.
        let file_idx = self.get_file_by_id(file)?;
        let volume_idx = self.get_volume_by_id(self.open_files[file_idx].volume_id)?;

        if self.open_files[file_idx].mode == Mode::ReadOnly {
            return Err(Error::ReadOnly);
        }

        self.open_files[file_idx].dirty = true;

        if self.open_files[file_idx].entry.cluster.0 < RESERVED_ENTRIES {
            // file doesn't have a valid allocated cluster (possible zero-length file), allocate one
            self.open_files[file_idx].entry.cluster =
                match self.open_volumes[volume_idx].volume_type {
                    VolumeType::Fat(ref mut fat) => {
                        fat.alloc_cluster(&self.block_device, None, false)?
                    }
                };
            debug!(
                "Alloc first cluster {:?}",
                self.open_files[file_idx].entry.cluster
            );
        }

        // Clone this so we can touch our other structures.
        let volume_idx = self.get_volume_by_id(self.open_files[file_idx].volume_id)?;

        if (self.open_files[file_idx].current_cluster.1) < self.open_files[file_idx].entry.cluster {
            debug!("Rewinding to start");
            self.open_files[file_idx].current_cluster =
                (0, self.open_files[file_idx].entry.cluster);
        }
        let bytes_until_max =
            usize::try_from(MAX_FILE_SIZE - self.open_files[file_idx].current_offset)
                .map_err(|_| Error::ConversionError)?;
        let bytes_to_write = core::cmp::min(buffer.len(), bytes_until_max);
        let mut written = 0;

        while written < bytes_to_write {
            let mut current_cluster = self.open_files[file_idx].current_cluster;
            debug!(
                "Have written bytes {}/{}, finding cluster {:?}",
                written, bytes_to_write, current_cluster
            );
            let current_offset = self.open_files[file_idx].current_offset;
            let (block_idx, block_offset, block_avail) = match self.find_data_on_disk(
                volume_idx,
                &mut current_cluster,
                self.open_files[file_idx].entry.cluster,
                current_offset,
            ) {
                Ok(vars) => {
                    debug!(
                        "Found block_idx={:?}, block_offset={:?}, block_avail={}",
                        vars.0, vars.1, vars.2
                    );
                    vars
                }
                Err(Error::EndOfFile) => {
                    debug!("Extending file");
                    match self.open_volumes[volume_idx].volume_type {
                        VolumeType::Fat(ref mut fat) => {
                            if fat
                                .alloc_cluster(&self.block_device, Some(current_cluster.1), false)
                                .is_err()
                            {
                                return Err(Error::DiskFull);
                            }
                            debug!("Allocated new FAT cluster, finding offsets...");
                            let new_offset = self
                                .find_data_on_disk(
                                    volume_idx,
                                    &mut current_cluster,
                                    self.open_files[file_idx].entry.cluster,
                                    self.open_files[file_idx].current_offset,
                                )
                                .map_err(|_| Error::AllocationError)?;
                            debug!("New offset {:?}", new_offset);
                            new_offset
                        }
                    }
                }
                Err(e) => return Err(e),
            };
            let remain = bytes_to_write - written;
            let burst_n = self.contiguous_sectors(
                volume_idx,
                current_cluster.0,
                self.open_files[file_idx].current_offset,
                block_offset,
                remain,
            );
            if burst_n >= 2 {
                let mut blocks = burst_blocks();
                let bytes = burst_n * Block::LEN;
                let mut at = written;
                for block in &mut blocks[..burst_n] {
                    block.contents.copy_from_slice(&buffer[at..at + Block::LEN]);
                    at += Block::LEN;
                }
                self.block_device
                    .write(&blocks[..burst_n], block_idx)
                    .map_err(Error::DeviceError)?;
                written += bytes;
                self.open_files[file_idx].current_cluster = current_cluster;
                let new_offset = self.open_files[file_idx].current_offset + bytes as u32;
                if new_offset > self.open_files[file_idx].entry.size {
                    self.open_files[file_idx].update_length(new_offset);
                }
                self.open_files[file_idx]
                    .seek_from_start(new_offset)
                    .unwrap();
                continue;
            }
            let mut blocks = [Block::new()];
            let to_copy = core::cmp::min(block_avail, bytes_to_write - written);
            if block_offset != 0 || to_copy != block_avail {
                debug!("Partial block read/modify/write");
                self.block_device
                    .read(&mut blocks, block_idx, "read")
                    .map_err(Error::DeviceError)?;
            }
            let block = &mut blocks[0];
            block[block_offset..block_offset + to_copy]
                .copy_from_slice(&buffer[written..written + to_copy]);
            debug!("Writing block {:?}", block_idx);
            self.block_device
                .write(&blocks, block_idx)
                .map_err(Error::DeviceError)?;
            written += to_copy;
            self.open_files[file_idx].current_cluster = current_cluster;

            let to_copy = to_copy as u32;
            let new_offset = self.open_files[file_idx].current_offset + to_copy;
            if new_offset > self.open_files[file_idx].entry.size {
                // We made it longer
                self.open_files[file_idx].update_length(new_offset);
            }
            self.open_files[file_idx]
                .seek_from_start(new_offset)
                .unwrap();
            // Entry update deferred to file close, for performance.
        }
        self.open_files[file_idx].entry.attributes.set_archive(true);
        self.open_files[file_idx].entry.mtime = self.time_source.get_timestamp();
        Ok(())
    }

    /// Close a file with the given raw file handle.
    pub fn close_file(&mut self, file: RawFile) -> Result<(), Error<D::Error>> {
        let flush_result = self.flush_file(file);
        let file_idx = self.get_file_by_id(file)?;
        self.open_files.swap_remove(file_idx);
        flush_result
    }

    /// Flush (update the entry) for a file with the given raw file handle.
    pub fn flush_file(&mut self, file: RawFile) -> Result<(), Error<D::Error>> {
        let file_info = self
            .open_files
            .iter()
            .find(|info| info.file_id == file)
            .ok_or(Error::BadHandle)?;

        if file_info.dirty {
            let volume_idx = self.get_volume_by_id(file_info.volume_id)?;
            match self.open_volumes[volume_idx].volume_type {
                VolumeType::Fat(ref mut fat) => {
                    debug!("Updating dir entry {:?}", file_info.entry);
                    if file_info.entry.size != 0 {
                        // If you have a length, you must have a cluster
                        assert!(file_info.entry.cluster.0 != 0);
                    }
                    // Directory entry first. FSInfo is advisory, so a failure
                    // there must not skip the entry or fail the close.
                    fat.write_entry_to_disk(&self.block_device, &file_info.entry)?;
                    let _ = fat.update_info_sector(&self.block_device);
                }
            };
        }
        Ok(())
    }

    /// Consume self and return BlockDevice and TimeSource
    pub fn free(self) -> (D, T) {
        (self.block_device, self.time_source)
    }

    /// Check if a file is at End Of File.
    pub fn file_eof(&self, file: RawFile) -> Result<bool, Error<D::Error>> {
        let file_idx = self.get_file_by_id(file)?;
        Ok(self.open_files[file_idx].eof())
    }

    /// Seek a file with an offset from the start of the file.
    pub fn file_seek_from_start(
        &mut self,
        file: RawFile,
        offset: u32,
    ) -> Result<(), Error<D::Error>> {
        let file_idx = self.get_file_by_id(file)?;
        self.open_files[file_idx]
            .seek_from_start(offset)
            .map_err(|_| Error::InvalidOffset)?;
        Ok(())
    }

    /// Seek a file with an offset from the current position.
    pub fn file_seek_from_current(
        &mut self,
        file: RawFile,
        offset: i32,
    ) -> Result<(), Error<D::Error>> {
        let file_idx = self.get_file_by_id(file)?;
        self.open_files[file_idx]
            .seek_from_current(offset)
            .map_err(|_| Error::InvalidOffset)?;
        Ok(())
    }

    /// Seek a file with an offset back from the end of the file.
    pub fn file_seek_from_end(
        &mut self,
        file: RawFile,
        offset: u32,
    ) -> Result<(), Error<D::Error>> {
        let file_idx = self.get_file_by_id(file)?;
        self.open_files[file_idx]
            .seek_from_end(offset)
            .map_err(|_| Error::InvalidOffset)?;
        Ok(())
    }

    /// Get the length of a file
    pub fn file_length(&self, file: RawFile) -> Result<u32, Error<D::Error>> {
        let file_idx = self.get_file_by_id(file)?;
        Ok(self.open_files[file_idx].length())
    }

    /// Get the current offset of a file
    pub fn file_offset(&self, file: RawFile) -> Result<u32, Error<D::Error>> {
        let file_idx = self.get_file_by_id(file)?;
        Ok(self.open_files[file_idx].current_offset)
    }

    /// `(offset, cluster_file_off, cluster)`. The cluster is where the
    /// last walk stopped, so the next open of this file can resume it.
    pub fn file_chain_pos(&self, file: RawFile) -> Result<(u32, u32, u32), Error<D::Error>> {
        let file_idx = self.get_file_by_id(file)?;
        let info = &self.open_files[file_idx];
        Ok((
            info.current_offset,
            info.current_cluster.0,
            info.current_cluster.1 .0,
        ))
    }

    /// Continue a chain walk from a previous open. `cluster_off` is the
    /// file offset of `cluster` and must not be past the current offset.
    /// Opening a file always restarts the walk at the first cluster;
    /// seeking does not update it.
    pub fn file_resume_chain(
        &mut self,
        file: RawFile,
        cluster_off: u32,
        cluster: u32,
    ) -> Result<(), Error<D::Error>> {
        let file_idx = self.get_file_by_id(file)?;
        let info = &mut self.open_files[file_idx];
        if cluster_off > info.current_offset {
            return Ok(());
        }
        info.current_cluster = (cluster_off, ClusterId(cluster));
        Ok(())
    }

    /// Create a directory in a given directory.
    pub fn make_dir_in_dir<N>(
        &mut self,
        directory: RawDirectory,
        name: N,
    ) -> Result<(), Error<D::Error>>
    where
        N: ToShortFileName,
    {
        // This check is load-bearing - we do an unchecked push later.
        if self.open_dirs.is_full() {
            return Err(Error::TooManyOpenDirs);
        }

        let parent_directory_idx = self.get_dir_by_id(directory)?;
        let parent_directory_info = &self.open_dirs[parent_directory_idx];
        let volume_id = self.open_dirs[parent_directory_idx].volume_id;
        let volume_idx = self.get_volume_by_id(volume_id)?;
        let volume_info = &self.open_volumes[volume_idx];
        let sfn = name.to_short_filename().map_err(Error::FilenameError)?;

        debug!("Creating directory '{}'", sfn);
        debug!(
            "Parent dir is in cluster {:?}",
            parent_directory_info.cluster
        );

        // Does an entry exist with this name?
        let maybe_dir_entry = match &volume_info.volume_type {
            VolumeType::Fat(fat) => {
                fat.find_directory_entry(&self.block_device, parent_directory_info, &sfn)
            }
        };

        match maybe_dir_entry {
            Ok(entry) if entry.attributes.is_directory() => {
                return Err(Error::DirAlreadyExists);
            }
            Ok(_entry) => {
                return Err(Error::FileAlreadyExists);
            }
            Err(Error::NotFound) => {
                // perfect, let's make it
            }
            Err(e) => {
                // Some other error - tell them about it
                return Err(e);
            }
        };

        let att = Attributes::create_from_fat(Attributes::DIRECTORY);

        // Need mutable access for this
        match &mut self.open_volumes[volume_idx].volume_type {
            VolumeType::Fat(fat) => {
                debug!("Making dir entry");
                let mut new_dir_entry_in_parent = fat.write_new_directory_entry(
                    &self.block_device,
                    &self.time_source,
                    parent_directory_info.cluster,
                    sfn,
                    att,
                )?;
                if new_dir_entry_in_parent.cluster == ClusterId::EMPTY {
                    new_dir_entry_in_parent.cluster =
                        fat.alloc_cluster(&self.block_device, None, false)?;
                    // update the parent dir with the cluster of the new dir
                    fat.write_entry_to_disk(&self.block_device, &new_dir_entry_in_parent)?;
                }
                let new_dir_start_block = fat.cluster_to_block(new_dir_entry_in_parent.cluster);
                debug!("Made new dir entry {:?}", new_dir_entry_in_parent);
                let now = self.time_source.get_timestamp();
                let fat_type = fat.get_fat_type();
                // A blank block
                let mut blocks = [Block::new()];
                // make the "." entry
                let dot_entry_in_child = DirEntry {
                    name: crate::ShortFileName::this_dir(),
                    mtime: now,
                    ctime: now,
                    attributes: att,
                    // point at ourselves
                    cluster: new_dir_entry_in_parent.cluster,
                    size: 0,
                    entry_block: new_dir_start_block,
                    entry_offset: 0,
                };
                debug!("New dir has {:?}", dot_entry_in_child);
                let mut offset = 0;
                blocks[0][offset..offset + OnDiskDirEntry::LEN]
                    .copy_from_slice(&dot_entry_in_child.serialize(fat_type)[..]);
                offset += OnDiskDirEntry::LEN;
                // make the ".." entry
                let dot_dot_entry_in_child = DirEntry {
                    name: crate::ShortFileName::parent_dir(),
                    mtime: now,
                    ctime: now,
                    attributes: att,
                    // point at our parent
                    cluster: {
                        // On FAT16, indicate parent is root using Cluster(0)
                        if parent_directory_info.cluster == ClusterId::ROOT_DIR {
                            ClusterId::EMPTY
                        } else {
                            parent_directory_info.cluster
                        }
                    },
                    size: 0,
                    entry_block: new_dir_start_block,
                    entry_offset: OnDiskDirEntry::LEN_U32,
                };
                debug!("New dir has {:?}", dot_dot_entry_in_child);
                blocks[0][offset..offset + OnDiskDirEntry::LEN]
                    .copy_from_slice(&dot_dot_entry_in_child.serialize(fat_type)[..]);

                self.block_device
                    .write(&blocks, new_dir_start_block)
                    .map_err(Error::DeviceError)?;

                // Now zero the rest of the cluster
                for b in blocks[0].iter_mut() {
                    *b = 0;
                }
                for block in new_dir_start_block
                    .range(BlockCount(u32::from(fat.blocks_per_cluster)))
                    .skip(1)
                {
                    self.block_device
                        .write(&blocks, block)
                        .map_err(Error::DeviceError)?;
                }
            }
        };

        Ok(())
    }

    fn get_volume_by_id(&self, volume: RawVolume) -> Result<usize, Error<D::Error>> {
        for (idx, v) in self.open_volumes.iter().enumerate() {
            if v.volume_id == volume {
                return Ok(idx);
            }
        }
        Err(Error::BadHandle)
    }

    fn get_dir_by_id(&self, directory: RawDirectory) -> Result<usize, Error<D::Error>> {
        for (idx, d) in self.open_dirs.iter().enumerate() {
            if d.directory_id == directory {
                return Ok(idx);
            }
        }
        Err(Error::BadHandle)
    }

    fn get_file_by_id(&self, file: RawFile) -> Result<usize, Error<D::Error>> {
        for (idx, f) in self.open_files.iter().enumerate() {
            if f.file_id == file {
                return Ok(idx);
            }
        }
        Err(Error::BadHandle)
    }

    /// How many full sectors can move in one device call.
    /// Stays inside the current cluster. A partial sector returns 0
    /// so the caller keeps the single-block path.
    fn contiguous_sectors(
        &self,
        volume_idx: usize,
        cluster_file_off: u32,
        offset: u32,
        block_offset: usize,
        bytes: usize,
    ) -> usize {
        if block_offset != 0 || bytes < Block::LEN {
            return 0;
        }
        let bpc = match &self.open_volumes[volume_idx].volume_type {
            VolumeType::Fat(fat) => fat.bytes_per_cluster(),
        };
        if bpc < Block::LEN_U32 {
            return 0;
        }
        let cluster_off = offset.saturating_sub(cluster_file_off);
        if cluster_off >= bpc {
            return 0;
        }
        let cluster_left = (bpc - cluster_off) as usize;
        (bytes / Block::LEN)
            .min(cluster_left / Block::LEN)
            .min(BURST)
    }

    /// This function turns `desired_offset` into an appropriate block to be
    /// read. It either calculates this based on the start of the file, or
    /// from the given start point - whichever is better.
    ///
    /// Returns:
    ///
    /// * the index for the block on the disk that contains the data we want,
    /// * the byte offset into that block for the data we want, and
    /// * how many bytes remain in that block.
    fn find_data_on_disk(
        &self,
        volume_idx: usize,
        start: &mut (u32, ClusterId),
        file_start: ClusterId,
        desired_offset: u32,
    ) -> Result<(BlockIdx, usize, usize), Error<D::Error>> {
        let bytes_per_cluster = match &self.open_volumes[volume_idx].volume_type {
            VolumeType::Fat(fat) => fat.bytes_per_cluster(),
        };
        // do we need to be before our start point?
        if desired_offset < start.0 {
            // user wants to go backwards - start from the beginning of the file
            // because the FAT is only a singly-linked list.
            start.0 = 0;
            start.1 = file_start;
        }
        // How many clusters forward do we need to go?
        let offset_from_cluster = desired_offset - start.0;
        // walk through the FAT chain
        let num_clusters = offset_from_cluster / bytes_per_cluster;
        let mut block_cache = BlockCache::empty();
        for _ in 0..num_clusters {
            let next = match &self.open_volumes[volume_idx].volume_type {
                VolumeType::Fat(fat) => {
                    fat.next_cluster(&self.block_device, start.1, &mut block_cache)?
                }
            };
            if next == start.1 {
                return Err(Error::BadCluster);
            }
            start.1 = next;
            start.0 += bytes_per_cluster;
        }
        // How many blocks in are we now?
        let offset_from_cluster = desired_offset - start.0;
        assert!(offset_from_cluster < bytes_per_cluster);
        let num_blocks = BlockCount(offset_from_cluster / Block::LEN_U32);
        let block_idx = match &self.open_volumes[volume_idx].volume_type {
            VolumeType::Fat(fat) => fat.cluster_to_block(start.1),
        } + num_blocks;
        let block_offset = (desired_offset % Block::LEN_U32) as usize;
        let available = Block::LEN - block_offset;
        Ok((block_idx, block_offset, available))
    }
}

/// Transform mode variants (ReadWriteCreate_Or_Append) to simple modes ReadWriteAppend or
/// ReadWriteCreate
fn solve_mode_variant(mode: Mode, dir_entry_is_some: bool) -> Mode {
    let mut mode = mode;
    if mode == Mode::ReadWriteCreateOrAppend {
        if dir_entry_is_some {
            mode = Mode::ReadWriteAppend;
        } else {
            mode = Mode::ReadWriteCreate;
        }
    } else if mode == Mode::ReadWriteCreateOrTruncate {
        if dir_entry_is_some {
            mode = Mode::ReadWriteTruncate;
        } else {
            mode = Mode::ReadWriteCreate;
        }
    }
    mode
}

// ****************************************************************************
//
// Unit Tests
//
// ****************************************************************************

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filesystem::SearchId;
    use crate::Timestamp;
    use core::cell::RefCell;
    use std::rc::Rc;

    struct DummyBlockDevice;

    struct Clock;

    #[derive(Debug)]
    enum Error {
        Unknown,
    }

    impl TimeSource for Clock {
        fn get_timestamp(&self) -> Timestamp {
            // TODO: Return actual time
            Timestamp {
                year_since_1970: 0,
                zero_indexed_month: 0,
                zero_indexed_day: 0,
                hours: 0,
                minutes: 0,
                seconds: 0,
            }
        }
    }

    impl BlockDevice for DummyBlockDevice {
        type Error = Error;

        /// Read one or more blocks, starting at the given block index.
        fn read(
            &self,
            blocks: &mut [Block],
            start_block_idx: BlockIdx,
            _reason: &str,
        ) -> Result<(), Self::Error> {
            // Actual blocks taken from an SD card, except I've changed the start and length of partition 0.
            static BLOCKS: [Block; 3] = [
                Block {
                    contents: [
                        0xfa, 0xb8, 0x00, 0x10, 0x8e, 0xd0, 0xbc, 0x00, 0xb0, 0xb8, 0x00, 0x00,
                        0x8e, 0xd8, 0x8e, 0xc0, // 0x000
                        0xfb, 0xbe, 0x00, 0x7c, 0xbf, 0x00, 0x06, 0xb9, 0x00, 0x02, 0xf3, 0xa4,
                        0xea, 0x21, 0x06, 0x00, // 0x010
                        0x00, 0xbe, 0xbe, 0x07, 0x38, 0x04, 0x75, 0x0b, 0x83, 0xc6, 0x10, 0x81,
                        0xfe, 0xfe, 0x07, 0x75, // 0x020
                        0xf3, 0xeb, 0x16, 0xb4, 0x02, 0xb0, 0x01, 0xbb, 0x00, 0x7c, 0xb2, 0x80,
                        0x8a, 0x74, 0x01, 0x8b, // 0x030
                        0x4c, 0x02, 0xcd, 0x13, 0xea, 0x00, 0x7c, 0x00, 0x00, 0xeb, 0xfe, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x040
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x050
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x060
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x070
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x080
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x090
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x0A0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x0B0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x0C0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x0D0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x0E0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x0F0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x100
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x110
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x120
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x130
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x140
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x150
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x160
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x170
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x180
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x190
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x1A0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x4c, 0xca, 0xde, 0x06,
                        0x00, 0x00, 0x00, 0x04, // 0x1B0
                        0x01, 0x04, 0x0c, 0xfe, 0xc2, 0xff, 0x01, 0x00, 0x00, 0x00, 0x33, 0x22,
                        0x11, 0x00, 0x00, 0x00, // 0x1C0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x1D0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x1E0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x55, 0xaa, // 0x1F0
                    ],
                },
                Block {
                    contents: [
                        0xeb, 0x58, 0x90, 0x6d, 0x6b, 0x66, 0x73, 0x2e, 0x66, 0x61, 0x74, 0x00,
                        0x02, 0x08, 0x20, 0x00, // 0x000
                        0x02, 0x00, 0x00, 0x00, 0x00, 0xf8, 0x00, 0x00, 0x10, 0x00, 0x04, 0x00,
                        0x00, 0x08, 0x00, 0x00, // 0x010
                        0x00, 0x20, 0x76, 0x00, 0x80, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x02, 0x00, 0x00, 0x00, // 0x020
                        0x01, 0x00, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x030
                        0x80, 0x01, 0x29, 0x0b, 0xa8, 0x89, 0x27, 0x50, 0x69, 0x63, 0x74, 0x75,
                        0x72, 0x65, 0x73, 0x20, // 0x040
                        0x20, 0x20, 0x46, 0x41, 0x54, 0x33, 0x32, 0x20, 0x20, 0x20, 0x0e, 0x1f,
                        0xbe, 0x77, 0x7c, 0xac, // 0x050
                        0x22, 0xc0, 0x74, 0x0b, 0x56, 0xb4, 0x0e, 0xbb, 0x07, 0x00, 0xcd, 0x10,
                        0x5e, 0xeb, 0xf0, 0x32, // 0x060
                        0xe4, 0xcd, 0x16, 0xcd, 0x19, 0xeb, 0xfe, 0x54, 0x68, 0x69, 0x73, 0x20,
                        0x69, 0x73, 0x20, 0x6e, // 0x070
                        0x6f, 0x74, 0x20, 0x61, 0x20, 0x62, 0x6f, 0x6f, 0x74, 0x61, 0x62, 0x6c,
                        0x65, 0x20, 0x64, 0x69, // 0x080
                        0x73, 0x6b, 0x2e, 0x20, 0x20, 0x50, 0x6c, 0x65, 0x61, 0x73, 0x65, 0x20,
                        0x69, 0x6e, 0x73, 0x65, // 0x090
                        0x72, 0x74, 0x20, 0x61, 0x20, 0x62, 0x6f, 0x6f, 0x74, 0x61, 0x62, 0x6c,
                        0x65, 0x20, 0x66, 0x6c, // 0x0A0
                        0x6f, 0x70, 0x70, 0x79, 0x20, 0x61, 0x6e, 0x64, 0x0d, 0x0a, 0x70, 0x72,
                        0x65, 0x73, 0x73, 0x20, // 0x0B0
                        0x61, 0x6e, 0x79, 0x20, 0x6b, 0x65, 0x79, 0x20, 0x74, 0x6f, 0x20, 0x74,
                        0x72, 0x79, 0x20, 0x61, // 0x0C0
                        0x67, 0x61, 0x69, 0x6e, 0x20, 0x2e, 0x2e, 0x2e, 0x20, 0x0d, 0x0a, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x0D0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x0E0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x0F0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x100
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x110
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x120
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x130
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x140
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x150
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x160
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x170
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x180
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x190
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x1A0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x1B0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x1C0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x1D0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, // 0x1E0
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x55, 0xaa, // 0x1F0
                    ],
                },
                Block {
                    contents: hex!(
                        "52 52 61 41 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
                         00 00 00 00 72 72 41 61 FF FF FF FF FF FF FF FF
                         00 00 00 00 00 00 00 00 00 00 00 00 00 00 55 AA"
                    ),
                },
            ];
            println!(
                "Reading block {} to {}",
                start_block_idx.0,
                start_block_idx.0 as usize + blocks.len()
            );
            for (idx, block) in blocks.iter_mut().enumerate() {
                let block_idx = start_block_idx.0 as usize + idx;
                if block_idx < BLOCKS.len() {
                    *block = BLOCKS[block_idx].clone();
                } else {
                    return Err(Error::Unknown);
                }
            }
            Ok(())
        }

        /// Write one or more blocks, starting at the given block index.
        fn write(&self, _blocks: &[Block], _start_block_idx: BlockIdx) -> Result<(), Self::Error> {
            unimplemented!();
        }

        /// Determine how many blocks this device can hold.
        fn num_blocks(&self) -> Result<BlockCount, Self::Error> {
            Ok(BlockCount(2))
        }
    }

    #[test]
    fn partition0() {
        let mut c: VolumeManager<DummyBlockDevice, Clock, 2, 2> =
            VolumeManager::new_with_limits(DummyBlockDevice, Clock, 0xAA00_0000);

        let v = c.open_raw_volume(VolumeIdx(0)).unwrap();
        let expected_id = RawVolume(SearchId(0xAA00_0000));
        assert_eq!(v, expected_id);
        assert_eq!(
            &c.open_volumes[0],
            &VolumeInfo {
                volume_id: expected_id,
                idx: VolumeIdx(0),
                volume_type: VolumeType::Fat(crate::FatVolume {
                    lba_start: BlockIdx(1),
                    num_blocks: BlockCount(0x0011_2233),
                    blocks_per_cluster: 8,
                    first_data_block: BlockCount(15136),
                    fat_start: BlockCount(32),
                    second_fat_start: Some(BlockCount(32 + 0x0000_1D80)),
                    name: fat::VolumeName::new(*b"Pictures   "),
                    free_clusters_count: None,
                    next_free_cluster: None,
                    cluster_count: 965_788,
                    fat_specific_info: fat::FatSpecificInfo::Fat32(fat::Fat32Info {
                        first_root_dir_cluster: ClusterId(2),
                        info_location: BlockIdx(1) + BlockCount(1),
                    })
                })
            }
        );
    }

    /// MAX_VOLUMES is often 1. A failed FSInfo write used to return before the
    /// slot was removed, so the next open was TooManyOpenVolumes.
    #[test]
    fn close_frees_slot_when_info_sector_write_fails() {
        struct Dev;
        impl BlockDevice for Dev {
            type Error = &'static str;
            fn read(
                &self,
                blocks: &mut [Block],
                _start: BlockIdx,
                _reason: &str,
            ) -> Result<(), Self::Error> {
                for block in blocks.iter_mut() {
                    block.contents = [0u8; Block::LEN];
                }
                Ok(())
            }
            fn write(&self, _blocks: &[Block], _start: BlockIdx) -> Result<(), Self::Error> {
                Err("info write failed")
            }
            fn num_blocks(&self) -> Result<BlockCount, Self::Error> {
                Ok(BlockCount(64))
            }
        }

        let mut mgr: VolumeManager<Dev, Clock, 4, 4, 1> = VolumeManager::new(Dev, Clock);
        let id = RawVolume(SearchId(7));
        mgr.open_volumes
            .push(VolumeInfo {
                volume_id: id,
                idx: VolumeIdx(0),
                volume_type: VolumeType::Fat(fat::FatVolume {
                    lba_start: BlockIdx(2048),
                    num_blocks: BlockCount(1000),
                    name: fat::VolumeName::new(*b"PI4DNS     "),
                    blocks_per_cluster: 1,
                    first_data_block: BlockCount(32),
                    fat_start: BlockCount(32),
                    second_fat_start: None,
                    free_clusters_count: Some(10),
                    next_free_cluster: Some(ClusterId(3)),
                    cluster_count: 100,
                    fat_specific_info: fat::FatSpecificInfo::Fat32(fat::Fat32Info {
                        first_root_dir_cluster: ClusterId(2),
                        info_location: BlockIdx(2049),
                    }),
                }),
            })
            .unwrap();
        assert!(mgr.open_volumes.is_full());
        assert!(mgr.close_volume(id).is_ok());
        assert!(
            mgr.open_volumes.is_empty(),
            "volume slot stuck after FSInfo write failure"
        );
        let again = mgr.open_raw_volume(VolumeIdx(0));
        assert!(!matches!(again, Err(crate::Error::TooManyOpenVolumes)));
    }

    /// In-memory FAT32 card. Partition starts at LBA 1, one sector per
    /// cluster, 24 data clusters so a leak shows up as DiskFull.
    #[derive(Clone)]
    struct Fat32RamDisk {
        sectors: Rc<RefCell<std::vec::Vec<Block>>>,
    }

    const FAT32_RESERVED: u32 = 8;
    const FAT32_FAT_SECS: u32 = 1;
    const FAT32_DATA: u32 = 24;
    const FAT32_TOTAL: u32 = FAT32_RESERVED + FAT32_FAT_SECS * 2 + FAT32_DATA;
    const FAT1_LBA: usize = 1 + FAT32_RESERVED as usize;
    const FAT2_LBA: usize = FAT1_LBA + FAT32_FAT_SECS as usize;

    impl Fat32RamDisk {
        fn format() -> Self {
            let mut sectors = std::vec![Block::new(); 1 + FAT32_TOTAL as usize];
            let mbr = &mut sectors[0].contents;
            mbr[450] = 0x0C;
            mbr[454..458].copy_from_slice(&1u32.to_le_bytes());
            mbr[458..462].copy_from_slice(&FAT32_TOTAL.to_le_bytes());
            mbr[510] = 0x55;
            mbr[511] = 0xAA;

            let bpb = &mut sectors[1].contents;
            bpb[0] = 0xEB;
            bpb[1] = 0x58;
            bpb[2] = 0x90;
            bpb[3..11].copy_from_slice(b"MSDOS5.0");
            bpb[11..13].copy_from_slice(&512u16.to_le_bytes());
            bpb[13] = 1;
            bpb[14..16].copy_from_slice(&(FAT32_RESERVED as u16).to_le_bytes());
            bpb[16] = 2;
            bpb[21] = 0xF8;
            bpb[24..26].copy_from_slice(&32u16.to_le_bytes());
            bpb[26..28].copy_from_slice(&2u16.to_le_bytes());
            bpb[28..32].copy_from_slice(&1u32.to_le_bytes());
            bpb[32..36].copy_from_slice(&FAT32_TOTAL.to_le_bytes());
            bpb[36..40].copy_from_slice(&FAT32_FAT_SECS.to_le_bytes());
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
            info[0..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
            info[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
            // Cluster 2 is the root directory; the rest start free.
            info[488..492].copy_from_slice(&(FAT32_DATA - 1).to_le_bytes());
            info[492..496].copy_from_slice(&3u32.to_le_bytes());
            info[508..512].copy_from_slice(&0xAA55_0000u32.to_le_bytes());

            for fat_lba in [FAT1_LBA, FAT2_LBA] {
                let fat = &mut sectors[fat_lba].contents;
                fat[0..4].copy_from_slice(&0x0FFF_FFF8u32.to_le_bytes());
                fat[4..8].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
                fat[8..12].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
            }

            Self {
                sectors: Rc::new(RefCell::new(sectors)),
            }
        }

        fn fat_entry(&self, cluster: u32) -> u32 {
            let sectors = self.sectors.borrow();
            let offset = (cluster as usize) * 4;
            u32::from_le_bytes(
                sectors[FAT1_LBA].contents[offset..offset + 4]
                    .try_into()
                    .unwrap(),
            ) & 0x0FFF_FFFF
        }

        fn set_fat_entry(&self, cluster: u32, value: u32) {
            let mut sectors = self.sectors.borrow_mut();
            let offset = (cluster as usize) * 4;
            let bytes = value.to_le_bytes();
            sectors[FAT1_LBA].contents[offset..offset + 4].copy_from_slice(&bytes);
            sectors[FAT2_LBA].contents[offset..offset + 4].copy_from_slice(&bytes);
        }

        fn used_data_clusters(&self) -> u32 {
            (2..=(FAT32_DATA + 1))
                .filter(|cluster| self.fat_entry(*cluster) != 0)
                .count() as u32
        }
    }

    impl BlockDevice for Fat32RamDisk {
        type Error = &'static str;

        fn read(
            &self,
            blocks: &mut [Block],
            start_block_idx: BlockIdx,
            _reason: &str,
        ) -> Result<(), Self::Error> {
            let sectors = self.sectors.borrow();
            for (i, block) in blocks.iter_mut().enumerate() {
                let idx = start_block_idx.0 as usize + i;
                *block = sectors.get(idx).cloned().ok_or("read past end")?;
            }
            Ok(())
        }

        fn write(&self, blocks: &[Block], start_block_idx: BlockIdx) -> Result<(), Self::Error> {
            let mut sectors = self.sectors.borrow_mut();
            for (i, block) in blocks.iter().enumerate() {
                let idx = start_block_idx.0 as usize + i;
                if idx >= sectors.len() {
                    return Err("write past end");
                }
                sectors[idx] = block.clone();
            }
            Ok(())
        }

        fn num_blocks(&self) -> Result<BlockCount, Self::Error> {
            Ok(BlockCount(self.sectors.borrow().len() as u32))
        }
    }

    type FatMgr = VolumeManager<Fat32RamDisk, Clock, 4, 4, 1>;

    fn open_fat32(disk: Fat32RamDisk) -> (FatMgr, RawVolume, RawDirectory) {
        let mut mgr = VolumeManager::new(disk, Clock);
        let volume = mgr.open_raw_volume(VolumeIdx(0)).expect("volume");
        let dir = mgr.open_root_dir(volume).expect("root");
        (mgr, volume, dir)
    }

    fn fat_hints(mgr: &FatMgr) -> (Option<u32>, Option<ClusterId>) {
        match &mgr.open_volumes[0].volume_type {
            VolumeType::Fat(fat) => (fat.free_clusters_count, fat.next_free_cluster),
        }
    }

    fn write_named(mgr: &mut FatMgr, dir: RawDirectory, name: &str, data: &[u8]) -> ClusterId {
        let file = mgr
            .open_file_in_dir(dir, name, Mode::ReadWriteCreateOrTruncate)
            .expect("create");
        if !data.is_empty() {
            mgr.write(file, data).expect("write");
        }
        mgr.close_file(file).expect("close");
        mgr.find_directory_entry(dir, name).expect("entry").cluster
    }

    #[test]
    fn delete_single_cluster_file_frees_cluster_and_hints() {
        let disk = Fat32RamDisk::format();
        let (mut mgr, _volume, dir) = open_fat32(disk.clone());
        let (free_before, _) = fat_hints(&mgr);
        let cluster = write_named(&mut mgr, dir, "ONE.TXT", b"hello");
        assert!(cluster.0 >= RESERVED_ENTRIES);
        assert_ne!(disk.fat_entry(cluster.0), 0);
        let (free_after_write, next_after_write) = fat_hints(&mgr);
        assert_eq!(free_after_write, free_before.map(|n| n - 1));

        mgr.delete_file_in_dir(dir, "ONE.TXT").expect("delete");
        assert_eq!(disk.fat_entry(cluster.0), 0);
        assert_eq!(disk.fat_entry(0), 0x0FFF_FFF8);
        assert_eq!(disk.fat_entry(1), 0x0FFF_FFFF);
        let (free_after_delete, next_after_delete) = fat_hints(&mgr);
        assert_eq!(free_after_delete, free_before);
        assert_eq!(next_after_delete, Some(cluster));
        assert!(next_after_write.unwrap().0 >= cluster.0);
        assert!(mgr.find_directory_entry(dir, "ONE.TXT").is_err());
    }

    #[test]
    fn delete_multi_cluster_file_frees_chain_and_reuses_space() {
        let disk = Fat32RamDisk::format();
        let (mut mgr, _volume, dir) = open_fat32(disk.clone());
        let payload = [0x5Au8; 512 * 3];
        let start = write_named(&mut mgr, dir, "BIG.TXT", &payload);
        let mut chain = std::vec![start.0];
        let mut current = start.0;
        loop {
            let next = disk.fat_entry(current);
            if next >= 0x0FFF_FFF8 {
                break;
            }
            chain.push(next);
            current = next;
            assert!(chain.len() < 8, "chain walk ran away");
        }
        assert!(
            chain.len() >= 3,
            "expected a multi-cluster file, got {chain:?}"
        );
        let used_with_file = disk.used_data_clusters();

        mgr.delete_file_in_dir(dir, "BIG.TXT").expect("delete");
        for cluster in &chain {
            assert_eq!(
                disk.fat_entry(*cluster),
                0,
                "cluster {cluster} still allocated"
            );
        }
        assert_eq!(
            disk.used_data_clusters(),
            used_with_file - chain.len() as u32
        );

        // Repeat create/write/delete more times than the volume has clusters.
        // A leak would exhaust the card well before this loop finishes.
        for i in 0..40 {
            let name = "CYCLE.TXT";
            let cluster = write_named(&mut mgr, dir, name, &payload);
            assert!(cluster.0 >= RESERVED_ENTRIES, "cycle {i} allocated nothing");
            mgr.delete_file_in_dir(dir, name)
                .unwrap_or_else(|_| panic!("cycle {i} delete"));
            assert_eq!(disk.fat_entry(cluster.0), 0, "cycle {i} leaked cluster");
        }
        let reused = write_named(&mut mgr, dir, "AGAIN.TXT", &payload);
        assert_eq!(reused, start, "freed clusters were not reused");
    }

    #[test]
    fn delete_zero_length_file_leaves_reserved_fat_entries() {
        let disk = Fat32RamDisk::format();
        let (mut mgr, _volume, dir) = open_fat32(disk.clone());
        let cluster = write_named(&mut mgr, dir, "EMPTY.TXT", b"");
        assert!(cluster.0 < RESERVED_ENTRIES);
        let reserved0 = disk.fat_entry(0);
        let reserved1 = disk.fat_entry(1);
        let used_before = disk.used_data_clusters();
        let (free_before, next_before) = fat_hints(&mgr);

        mgr.delete_file_in_dir(dir, "EMPTY.TXT").expect("delete");
        assert_eq!(disk.fat_entry(0), reserved0);
        assert_eq!(disk.fat_entry(1), reserved1);
        assert_eq!(disk.used_data_clusters(), used_before);
        assert_eq!(fat_hints(&mgr), (free_before, next_before));
        assert!(mgr.find_directory_entry(dir, "EMPTY.TXT").is_err());
    }

    #[test]
    fn delete_cyclic_cluster_chain_returns_bad_cluster() {
        let disk = Fat32RamDisk::format();
        let (mut mgr, _volume, dir) = open_fat32(disk.clone());
        let start = write_named(&mut mgr, dir, "LOOP.TXT", &[0x11u8; 512 * 2]);
        let second = disk.fat_entry(start.0);
        assert!((RESERVED_ENTRIES..0x0FFF_FFF8).contains(&second));

        disk.set_fat_entry(start.0, start.0);
        let err = mgr
            .delete_file_in_dir(dir, "LOOP.TXT")
            .expect_err("self-loop");
        assert!(matches!(err, crate::Error::BadCluster));

        let disk = Fat32RamDisk::format();
        let (mut mgr, _volume, dir) = open_fat32(disk.clone());
        let start = write_named(&mut mgr, dir, "CYCLE.TXT", &[0x22u8; 512 * 2]);
        let second = disk.fat_entry(start.0);
        assert!((RESERVED_ENTRIES..0x0FFF_FFF8).contains(&second));
        disk.set_fat_entry(second, start.0);
        let err = mgr.delete_file_in_dir(dir, "CYCLE.TXT").expect_err("cycle");
        assert!(matches!(err, crate::Error::BadCluster));
    }

    #[test]
    fn delete_refuses_directory_and_open_file_without_freeing() {
        let disk = Fat32RamDisk::format();
        let (mut mgr, _volume, dir) = open_fat32(disk.clone());

        mgr.make_dir_in_dir(dir, "SUBDIR").expect("mkdir");
        let dir_cluster = mgr
            .find_directory_entry(dir, "SUBDIR")
            .expect("subdir")
            .cluster;
        let dir_fat = disk.fat_entry(dir_cluster.0);
        let used_with_dir = disk.used_data_clusters();
        let err = mgr
            .delete_file_in_dir(dir, "SUBDIR")
            .expect_err("directory");
        assert!(matches!(err, crate::Error::DeleteDirAsFile));
        assert_eq!(disk.fat_entry(dir_cluster.0), dir_fat);
        assert_eq!(disk.used_data_clusters(), used_with_dir);
        assert!(mgr.find_directory_entry(dir, "SUBDIR").is_ok());

        let cluster = write_named(&mut mgr, dir, "OPEN.TXT", b"held");
        let file = mgr
            .open_file_in_dir(dir, "OPEN.TXT", Mode::ReadOnly)
            .expect("open");
        let fat_before = disk.fat_entry(cluster.0);
        let used_before = disk.used_data_clusters();
        let err = mgr
            .delete_file_in_dir(dir, "OPEN.TXT")
            .expect_err("open file");
        assert!(matches!(err, crate::Error::FileAlreadyOpen));
        assert_eq!(disk.fat_entry(cluster.0), fat_before);
        assert_eq!(disk.used_data_clusters(), used_before);
        mgr.close_file(file).expect("close");
        assert!(mgr.find_directory_entry(dir, "OPEN.TXT").is_ok());
    }
}

// ****************************************************************************
//
// End Of File
//
// ****************************************************************************
