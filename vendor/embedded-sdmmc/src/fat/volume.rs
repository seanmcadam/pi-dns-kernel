//! FAT-specific volume support.

use crate::{
    debug,
    fat::{
        Bpb, Fat16Info, Fat32Info, FatSpecificInfo, FatType, InfoSector, OnDiskDirEntry,
        RESERVED_ENTRIES,
    },
    trace, warn, Attributes, Block, BlockCount, BlockDevice, BlockIdx, ClusterId, DirEntry,
    DirectoryInfo, Error, ShortFileName, TimeSource, VolumeType,
};
use byteorder::{ByteOrder, LittleEndian};
use core::convert::TryFrom;

use super::BlockCache;

/// The name given to a particular FAT formatted volume.
#[cfg_attr(feature = "defmt-log", derive(defmt::Format))]
#[derive(Clone, PartialEq, Eq)]
pub struct VolumeName {
    data: [u8; 11],
}

impl VolumeName {
    /// Create a new VolumeName
    pub fn new(data: [u8; 11]) -> VolumeName {
        VolumeName { data }
    }
}

impl core::fmt::Debug for VolumeName {
    fn fmt(&self, fmt: &mut core::fmt::Formatter) -> core::fmt::Result {
        match core::str::from_utf8(&self.data) {
            Ok(s) => write!(fmt, "{:?}", s),
            Err(_e) => write!(fmt, "{:?}", &self.data),
        }
    }
}

/// Identifies a FAT16 or FAT32 Volume on the disk.
#[cfg_attr(feature = "defmt-log", derive(defmt::Format))]
#[derive(Debug, PartialEq, Eq)]
pub struct FatVolume {
    /// The block number of the start of the partition. All other BlockIdx values are relative to this.
    pub(crate) lba_start: BlockIdx,
    /// The number of blocks in this volume
    pub(crate) num_blocks: BlockCount,
    /// The name of this volume
    pub(crate) name: VolumeName,
    /// Number of 512 byte blocks (or Blocks) in a cluster
    pub(crate) blocks_per_cluster: u8,
    /// The block the data starts in. Relative to start of partition (so add
    /// `self.lba_offset` before passing to volume manager)
    pub(crate) first_data_block: BlockCount,
    /// The block the FAT starts in. Relative to start of partition (so add
    /// `self.lba_offset` before passing to volume manager)
    pub(crate) fat_start: BlockCount,
    /// The block the second FAT starts in (if present). Relative to start of
    /// partition (so add `self.lba_offset` before passing to volume manager)
    pub(crate) second_fat_start: Option<BlockCount>,
    /// Expected number of free clusters
    pub(crate) free_clusters_count: Option<u32>,
    /// Number of the next expected free cluster
    pub(crate) next_free_cluster: Option<ClusterId>,
    /// Total number of clusters
    pub(crate) cluster_count: u32,
    /// Type of FAT
    pub(crate) fat_specific_info: FatSpecificInfo,
}

impl FatVolume {
    /// Write a new entry in the FAT
    pub fn update_info_sector<D>(&mut self, block_device: &D) -> Result<(), Error<D::Error>>
    where
        D: BlockDevice,
    {
        match &self.fat_specific_info {
            FatSpecificInfo::Fat16(_) => {
                // FAT16 volumes don't have an info sector
            }
            FatSpecificInfo::Fat32(fat32_info) => {
                if self.free_clusters_count.is_none() && self.next_free_cluster.is_none() {
                    return Ok(());
                }
                let mut blocks = [Block::new()];
                block_device
                    .read(&mut blocks, fat32_info.info_location, "read_info_sector")
                    .map_err(Error::DeviceError)?;
                let block = &mut blocks[0];
                if let Some(count) = self.free_clusters_count {
                    block[488..492].copy_from_slice(&count.to_le_bytes());
                }
                if let Some(next_free_cluster) = self.next_free_cluster {
                    block[492..496].copy_from_slice(&next_free_cluster.0.to_le_bytes());
                }
                block_device
                    .write(&blocks, fat32_info.info_location)
                    .map_err(Error::DeviceError)?;
            }
        }
        Ok(())
    }

    /// Get the type of FAT this volume is
    pub(crate) fn get_fat_type(&self) -> FatType {
        match &self.fat_specific_info {
            FatSpecificInfo::Fat16(_) => FatType::Fat16,
            FatSpecificInfo::Fat32(_) => FatType::Fat32,
        }
    }

    /// Write a new entry in the FAT
    fn update_fat<D>(
        &mut self,
        block_device: &D,
        cluster: ClusterId,
        new_value: ClusterId,
    ) -> Result<(), Error<D::Error>>
    where
        D: BlockDevice,
    {
        let mut blocks = [Block::new()];
        let this_fat_block_num;
        let mut second_fat_block_num = None;
        match &self.fat_specific_info {
            FatSpecificInfo::Fat16(_fat16_info) => {
                let fat_offset = cluster.0 * 2;
                this_fat_block_num = self.lba_start + self.fat_start.offset_bytes(fat_offset);
                if let Some(fat_start) = self.second_fat_start {
                    second_fat_block_num =
                        Some(self.lba_start + fat_start.offset_bytes(fat_offset));
                }
                let this_fat_ent_offset = (fat_offset % Block::LEN_U32) as usize;
                block_device
                    .read(&mut blocks, this_fat_block_num, "read_fat")
                    .map_err(Error::DeviceError)?;
                // See <https://en.wikipedia.org/wiki/Design_of_the_FAT_file_system>
                let entry = match new_value {
                    ClusterId::INVALID => 0xFFF6,
                    ClusterId::BAD => 0xFFF7,
                    ClusterId::EMPTY => 0x0000,
                    ClusterId::END_OF_FILE => 0xFFFF,
                    _ => new_value.0 as u16,
                };
                LittleEndian::write_u16(
                    &mut blocks[0][this_fat_ent_offset..=this_fat_ent_offset + 1],
                    entry,
                );
            }
            FatSpecificInfo::Fat32(_fat32_info) => {
                // FAT32 => 4 bytes per entry
                let fat_offset = cluster.0 * 4;
                this_fat_block_num = self.lba_start + self.fat_start.offset_bytes(fat_offset);
                if let Some(fat_start) = self.second_fat_start {
                    second_fat_block_num =
                        Some(self.lba_start + fat_start.offset_bytes(fat_offset));
                }
                let this_fat_ent_offset = (fat_offset % Block::LEN_U32) as usize;
                block_device
                    .read(&mut blocks, this_fat_block_num, "read_fat")
                    .map_err(Error::DeviceError)?;
                let entry = match new_value {
                    ClusterId::INVALID => 0x0FFF_FFF6,
                    ClusterId::BAD => 0x0FFF_FFF7,
                    ClusterId::EMPTY => 0x0000_0000,
                    _ => new_value.0,
                };
                let existing = LittleEndian::read_u32(
                    &blocks[0][this_fat_ent_offset..=this_fat_ent_offset + 3],
                );
                let new = (existing & 0xF000_0000) | (entry & 0x0FFF_FFFF);
                LittleEndian::write_u32(
                    &mut blocks[0][this_fat_ent_offset..=this_fat_ent_offset + 3],
                    new,
                );
            }
        }
        block_device
            .write(&blocks, this_fat_block_num)
            .map_err(Error::DeviceError)?;
        if let Some(second_fat_block_num) = second_fat_block_num {
            block_device
                .write(&blocks, second_fat_block_num)
                .map_err(Error::DeviceError)?;
        }
        Ok(())
    }

    /// A directory walk that passes this has either looped or left the FAT.
    /// Boot opens files before it writes any, so a loop here hangs the
    /// machine on the firmware rainbow.
    fn follow_dir<D>(
        &self,
        block_device: &D,
        cluster: ClusterId,
        cache: &mut BlockCache,
        steps: &mut u32,
    ) -> Result<Option<ClusterId>, Error<D::Error>>
    where
        D: BlockDevice,
    {
        const CAP: u32 = 64;
        *steps = steps.saturating_add(1);
        if *steps > CAP {
            return Err(Error::BadCluster);
        }
        match self.next_cluster(block_device, cluster, cache) {
            Ok(next) if next == cluster => Err(Error::BadCluster),
            Ok(next) => {
                let end = self.cluster_count.saturating_add(2);
                if next.0 < 2 || next.0 >= end {
                    Err(Error::BadCluster)
                } else {
                    Ok(Some(next))
                }
            }
            Err(Error::EndOfFile) | Err(Error::UnterminatedFatChain) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Look in the FAT to see which cluster comes next.
    pub(crate) fn next_cluster<D>(
        &self,
        block_device: &D,
        cluster: ClusterId,
        fat_block_cache: &mut BlockCache,
    ) -> Result<ClusterId, Error<D::Error>>
    where
        D: BlockDevice,
    {
        if cluster.0 > (u32::MAX / 4) {
            panic!("next_cluster called on invalid cluster {:x?}", cluster);
        }
        match &self.fat_specific_info {
            FatSpecificInfo::Fat16(_fat16_info) => {
                let fat_offset = cluster.0 * 2;
                let this_fat_block_num = self.lba_start + self.fat_start.offset_bytes(fat_offset);
                let this_fat_ent_offset = (fat_offset % Block::LEN_U32) as usize;
                let block =
                    fat_block_cache.read(block_device, this_fat_block_num, "next_cluster")?;
                let fat_entry =
                    LittleEndian::read_u16(&block[this_fat_ent_offset..=this_fat_ent_offset + 1]);
                match fat_entry {
                    0xFFF7 => {
                        // Bad cluster
                        Err(Error::BadCluster)
                    }
                    0xFFF8..=0xFFFF => {
                        // There is no next cluster
                        Err(Error::EndOfFile)
                    }
                    f => {
                        // Seems legit
                        Ok(ClusterId(u32::from(f)))
                    }
                }
            }
            FatSpecificInfo::Fat32(_fat32_info) => {
                let fat_offset = cluster.0 * 4;
                let this_fat_block_num = self.lba_start + self.fat_start.offset_bytes(fat_offset);
                let this_fat_ent_offset = (fat_offset % Block::LEN_U32) as usize;
                let block =
                    fat_block_cache.read(block_device, this_fat_block_num, "next_cluster")?;
                let fat_entry =
                    LittleEndian::read_u32(&block[this_fat_ent_offset..=this_fat_ent_offset + 3])
                        & 0x0FFF_FFFF;
                match fat_entry {
                    0x0000_0000 => {
                        // Jumped to free space
                        Err(Error::UnterminatedFatChain)
                    }
                    0x0FFF_FFF7 => {
                        // Bad cluster
                        Err(Error::BadCluster)
                    }
                    0x0000_0001 | 0x0FFF_FFF8..=0x0FFF_FFFF => {
                        // There is no next cluster
                        Err(Error::EndOfFile)
                    }
                    f => {
                        // Seems legit
                        Ok(ClusterId(f))
                    }
                }
            }
        }
    }

    /// Number of bytes in a cluster.
    pub(crate) fn bytes_per_cluster(&self) -> u32 {
        u32::from(self.blocks_per_cluster) * Block::LEN_U32
    }

    /// Converts a cluster number (or `Cluster`) to a block number (or
    /// `BlockIdx`). Gives an absolute `BlockIdx` you can pass to the
    /// volume manager.
    pub(crate) fn cluster_to_block(&self, cluster: ClusterId) -> BlockIdx {
        match &self.fat_specific_info {
            FatSpecificInfo::Fat16(fat16_info) => {
                let block_num = match cluster {
                    ClusterId::ROOT_DIR => fat16_info.first_root_dir_block,
                    ClusterId(c) => {
                        // FirstSectorofCluster = ((N – 2) * BPB_SecPerClus) + FirstDataSector;
                        let first_block_of_cluster =
                            BlockCount((c - 2) * u32::from(self.blocks_per_cluster));
                        self.first_data_block + first_block_of_cluster
                    }
                };
                self.lba_start + block_num
            }
            FatSpecificInfo::Fat32(fat32_info) => {
                let cluster_num = match cluster {
                    ClusterId::ROOT_DIR => fat32_info.first_root_dir_cluster.0,
                    c => c.0,
                };
                // FirstSectorofCluster = ((N – 2) * BPB_SecPerClus) + FirstDataSector;
                let first_block_of_cluster =
                    BlockCount((cluster_num - 2) * u32::from(self.blocks_per_cluster));
                self.lba_start + self.first_data_block + first_block_of_cluster
            }
        }
    }

    /// Finds a empty entry space and writes the new entry to it, allocates a new cluster if it's
    /// needed
    pub(crate) fn write_new_directory_entry<D, T>(
        &mut self,
        block_device: &D,
        time_source: &T,
        dir_cluster: ClusterId,
        name: ShortFileName,
        attributes: Attributes,
    ) -> Result<DirEntry, Error<D::Error>>
    where
        D: BlockDevice,
        T: TimeSource,
    {
        match &self.fat_specific_info {
            FatSpecificInfo::Fat16(fat16_info) => {
                // Root directories on FAT16 have a fixed size, because they use
                // a specially reserved space on disk (see
                // `first_root_dir_block`). Other directories can have any size
                // as they are made of regular clusters.
                let mut current_cluster = Some(dir_cluster);
                let mut first_dir_block_num = match dir_cluster {
                    ClusterId::ROOT_DIR => self.lba_start + fat16_info.first_root_dir_block,
                    _ => self.cluster_to_block(dir_cluster),
                };
                let dir_size = match dir_cluster {
                    ClusterId::ROOT_DIR => {
                        let len_bytes =
                            u32::from(fat16_info.root_entries_count) * OnDiskDirEntry::LEN_U32;
                        BlockCount::from_bytes(len_bytes)
                    }
                    _ => BlockCount(u32::from(self.blocks_per_cluster)),
                };

                // Walk the directory
                let mut blocks = [Block::new()];
                let mut steps = 0u32;
                while let Some(cluster) = current_cluster {
                    for block in first_dir_block_num.range(dir_size) {
                        block_device
                            .read(&mut blocks, block, "read_dir")
                            .map_err(Error::DeviceError)?;
                        let entries_per_block = Block::LEN / OnDiskDirEntry::LEN;
                        for entry in 0..entries_per_block {
                            let start = entry * OnDiskDirEntry::LEN;
                            let end = (entry + 1) * OnDiskDirEntry::LEN;
                            let dir_entry = OnDiskDirEntry::new(&blocks[0][start..end]);
                            // 0x00 or 0xE5 represents a free entry
                            if !dir_entry.is_valid() {
                                let ctime = time_source.get_timestamp();
                                let entry = DirEntry::new(
                                    name,
                                    attributes,
                                    ClusterId::EMPTY,
                                    ctime,
                                    block,
                                    start as u32,
                                );
                                blocks[0][start..start + 32]
                                    .copy_from_slice(&entry.serialize(FatType::Fat16)[..]);
                                block_device
                                    .write(&blocks, block)
                                    .map_err(Error::DeviceError)?;
                                return Ok(entry);
                            }
                        }
                    }
                    if cluster != ClusterId::ROOT_DIR {
                        let mut block_cache = BlockCache::empty();
                        current_cluster = match self.follow_dir(
                            block_device,
                            cluster,
                            &mut block_cache,
                            &mut steps,
                        )? {
                            Some(n) => {
                                first_dir_block_num = self.cluster_to_block(n);
                                Some(n)
                            }
                            None => {
                                let c = self.alloc_cluster(block_device, Some(cluster), true)?;
                                first_dir_block_num = self.cluster_to_block(c);
                                Some(c)
                            }
                        };
                    } else {
                        current_cluster = None;
                    }
                }
                Err(Error::NotEnoughSpace)
            }
            FatSpecificInfo::Fat32(fat32_info) => {
                // All directories on FAT32 have a cluster chain but the root
                // dir starts in a specified cluster.
                let mut current_cluster = match dir_cluster {
                    ClusterId::ROOT_DIR => Some(fat32_info.first_root_dir_cluster),
                    _ => Some(dir_cluster),
                };
                let mut first_dir_block_num = self.cluster_to_block(dir_cluster);
                let mut blocks = [Block::new()];

                let dir_size = BlockCount(u32::from(self.blocks_per_cluster));
                let mut steps = 0u32;
                // Walk the cluster chain until we run out of clusters
                while let Some(cluster) = current_cluster {
                    // Loop through the blocks in the cluster
                    for block in first_dir_block_num.range(dir_size) {
                        // Read a block of directory entries
                        block_device
                            .read(&mut blocks, block, "read_dir")
                            .map_err(Error::DeviceError)?;
                        // Are any entries in the block we just loaded blank? If so
                        // we can use them.
                        for entry in 0..Block::LEN / OnDiskDirEntry::LEN {
                            let start = entry * OnDiskDirEntry::LEN;
                            let end = (entry + 1) * OnDiskDirEntry::LEN;
                            let dir_entry = OnDiskDirEntry::new(&blocks[0][start..end]);
                            // 0x00 or 0xE5 represents a free entry
                            if !dir_entry.is_valid() {
                                let ctime = time_source.get_timestamp();
                                let entry = DirEntry::new(
                                    name,
                                    attributes,
                                    ClusterId(0),
                                    ctime,
                                    block,
                                    start as u32,
                                );
                                blocks[0][start..start + 32]
                                    .copy_from_slice(&entry.serialize(FatType::Fat32)[..]);
                                block_device
                                    .write(&blocks, block)
                                    .map_err(Error::DeviceError)?;
                                return Ok(entry);
                            }
                        }
                    }
                    // Well none of the blocks in that cluster had any space in
                    // them, let's fetch another one.
                    let mut block_cache = BlockCache::empty();
                    current_cluster = match self.follow_dir(
                        block_device,
                        cluster,
                        &mut block_cache,
                        &mut steps,
                    )? {
                        Some(n) => {
                            first_dir_block_num = self.cluster_to_block(n);
                            Some(n)
                        }
                        None => {
                            let c = self.alloc_cluster(block_device, Some(cluster), true)?;
                            first_dir_block_num = self.cluster_to_block(c);
                            Some(c)
                        }
                    };
                }
                // We ran out of clusters in the chain, and apparently we weren't
                // able to make the chain longer, so the disk must be full.
                Err(Error::NotEnoughSpace)
            }
        }
    }

    /// Calls callback `func` with every valid entry in the given directory.
    /// Useful for performing directory listings.
    pub(crate) fn iterate_dir<D, F>(
        &self,
        block_device: &D,
        dir: &DirectoryInfo,
        func: F,
    ) -> Result<(), Error<D::Error>>
    where
        F: FnMut(&DirEntry),
        D: BlockDevice,
    {
        match &self.fat_specific_info {
            FatSpecificInfo::Fat16(fat16_info) => {
                self.iterate_fat16(dir, fat16_info, block_device, func)
            }
            FatSpecificInfo::Fat32(fat32_info) => {
                self.iterate_fat32(dir, fat32_info, block_device, func)
            }
        }
    }

    fn iterate_fat16<D, F>(
        &self,
        dir: &DirectoryInfo,
        fat16_info: &Fat16Info,
        block_device: &D,
        mut func: F,
    ) -> Result<(), Error<D::Error>>
    where
        F: FnMut(&DirEntry),
        D: BlockDevice,
    {
        // Root directories on FAT16 have a fixed size, because they use
        // a specially reserved space on disk (see
        // `first_root_dir_block`). Other directories can have any size
        // as they are made of regular clusters.
        let mut current_cluster = Some(dir.cluster);
        let mut first_dir_block_num = match dir.cluster {
            ClusterId::ROOT_DIR => self.lba_start + fat16_info.first_root_dir_block,
            _ => self.cluster_to_block(dir.cluster),
        };
        let dir_size = match dir.cluster {
            ClusterId::ROOT_DIR => {
                let len_bytes = u32::from(fat16_info.root_entries_count) * OnDiskDirEntry::LEN_U32;
                BlockCount::from_bytes(len_bytes)
            }
            _ => BlockCount(u32::from(self.blocks_per_cluster)),
        };

        let mut block_cache = BlockCache::empty();
        let mut steps = 0u32;
        while let Some(cluster) = current_cluster {
            for block_idx in first_dir_block_num.range(dir_size) {
                let block = block_cache.read(block_device, block_idx, "read_dir")?;
                for entry in 0..Block::LEN / OnDiskDirEntry::LEN {
                    let start = entry * OnDiskDirEntry::LEN;
                    let end = (entry + 1) * OnDiskDirEntry::LEN;
                    let dir_entry = OnDiskDirEntry::new(&block[start..end]);
                    if dir_entry.is_end() {
                        // Can quit early
                        return Ok(());
                    } else if dir_entry.is_valid() && !dir_entry.is_lfn() {
                        // Safe, since Block::LEN always fits on a u32
                        let start = u32::try_from(start).unwrap();
                        let entry = dir_entry.get_entry(FatType::Fat16, block_idx, start);
                        func(&entry);
                    }
                }
            }
            if cluster != ClusterId::ROOT_DIR {
                current_cluster =
                    match self.follow_dir(block_device, cluster, &mut block_cache, &mut steps) {
                        Ok(Some(n)) => {
                            first_dir_block_num = self.cluster_to_block(n);
                            Some(n)
                        }
                        Ok(None) => None,
                        Err(Error::BadCluster) => return Err(Error::BadCluster),
                        Err(_) => None,
                    };
            } else {
                current_cluster = None;
            }
        }
        Ok(())
    }

    fn iterate_fat32<D, F>(
        &self,
        dir: &DirectoryInfo,
        fat32_info: &Fat32Info,
        block_device: &D,
        mut func: F,
    ) -> Result<(), Error<D::Error>>
    where
        F: FnMut(&DirEntry),
        D: BlockDevice,
    {
        // All directories on FAT32 have a cluster chain but the root
        // dir starts in a specified cluster.
        let mut current_cluster = match dir.cluster {
            ClusterId::ROOT_DIR => Some(fat32_info.first_root_dir_cluster),
            _ => Some(dir.cluster),
        };
        let mut blocks = [Block::new()];
        let mut block_cache = BlockCache::empty();
        let mut steps = 0u32;
        while let Some(cluster) = current_cluster {
            let block_idx = self.cluster_to_block(cluster);
            for block in block_idx.range(BlockCount(u32::from(self.blocks_per_cluster))) {
                block_device
                    .read(&mut blocks, block, "read_dir")
                    .map_err(Error::DeviceError)?;
                for entry in 0..Block::LEN / OnDiskDirEntry::LEN {
                    let start = entry * OnDiskDirEntry::LEN;
                    let end = (entry + 1) * OnDiskDirEntry::LEN;
                    let dir_entry = OnDiskDirEntry::new(&blocks[0][start..end]);
                    if dir_entry.is_end() {
                        // Can quit early
                        return Ok(());
                    } else if dir_entry.is_valid() && !dir_entry.is_lfn() {
                        // Safe, since Block::LEN always fits on a u32
                        let start = u32::try_from(start).unwrap();
                        let entry = dir_entry.get_entry(FatType::Fat32, block, start);
                        func(&entry);
                    }
                }
            }
            current_cluster =
                match self.follow_dir(block_device, cluster, &mut block_cache, &mut steps) {
                    Ok(next) => next,
                    Err(Error::BadCluster) => return Err(Error::BadCluster),
                    Err(_) => None,
                };
        }
        Ok(())
    }

    /// Get an entry from the given directory
    pub(crate) fn find_directory_entry<D>(
        &self,
        block_device: &D,
        dir: &DirectoryInfo,
        match_name: &ShortFileName,
    ) -> Result<DirEntry, Error<D::Error>>
    where
        D: BlockDevice,
    {
        match &self.fat_specific_info {
            FatSpecificInfo::Fat16(fat16_info) => {
                // Root directories on FAT16 have a fixed size, because they use
                // a specially reserved space on disk (see
                // `first_root_dir_block`). Other directories can have any size
                // as they are made of regular clusters.
                let mut current_cluster = Some(dir.cluster);
                let mut first_dir_block_num = match dir.cluster {
                    ClusterId::ROOT_DIR => self.lba_start + fat16_info.first_root_dir_block,
                    _ => self.cluster_to_block(dir.cluster),
                };
                let dir_size = match dir.cluster {
                    ClusterId::ROOT_DIR => {
                        let len_bytes =
                            u32::from(fat16_info.root_entries_count) * OnDiskDirEntry::LEN_U32;
                        BlockCount::from_bytes(len_bytes)
                    }
                    _ => BlockCount(u32::from(self.blocks_per_cluster)),
                };

                let mut block_cache = BlockCache::empty();
                let mut steps = 0u32;
                while let Some(cluster) = current_cluster {
                    for block in first_dir_block_num.range(dir_size) {
                        match self.find_entry_in_block(
                            block_device,
                            FatType::Fat16,
                            match_name,
                            block,
                        ) {
                            Ok(Some(entry)) => return Ok(entry),
                            Ok(None) => return Err(Error::NotFound),
                            Err(Error::NotFound) => continue,
                            Err(err) => return Err(err),
                        }
                    }
                    if cluster != ClusterId::ROOT_DIR {
                        current_cluster = match self.follow_dir(
                            block_device,
                            cluster,
                            &mut block_cache,
                            &mut steps,
                        )? {
                            Some(n) => {
                                first_dir_block_num = self.cluster_to_block(n);
                                Some(n)
                            }
                            None => None,
                        };
                    } else {
                        current_cluster = None;
                    }
                }
                Err(Error::NotFound)
            }
            FatSpecificInfo::Fat32(fat32_info) => {
                let mut current_cluster = match dir.cluster {
                    ClusterId::ROOT_DIR => Some(fat32_info.first_root_dir_cluster),
                    _ => Some(dir.cluster),
                };
                let mut block_cache = BlockCache::empty();
                let mut steps = 0u32;
                while let Some(cluster) = current_cluster {
                    let block_idx = self.cluster_to_block(cluster);
                    for block in block_idx.range(BlockCount(u32::from(self.blocks_per_cluster))) {
                        match self.find_entry_in_block(
                            block_device,
                            FatType::Fat32,
                            match_name,
                            block,
                        ) {
                            Ok(Some(entry)) => return Ok(entry),
                            Ok(None) => return Err(Error::NotFound),
                            Err(Error::NotFound) => continue,
                            Err(err) => return Err(err),
                        }
                    }
                    current_cluster =
                        self.follow_dir(block_device, cluster, &mut block_cache, &mut steps)?;
                }
                Err(Error::NotFound)
            }
        }
    }

    /// Finds an entry in a given block of directory entries.
    /// `Ok(None)` is the end-of-directory marker. The caller must not look at
    /// later blocks or clusters. `Err(NotFound)` means this block had no match.
    fn find_entry_in_block<D>(
        &self,
        block_device: &D,
        fat_type: FatType,
        match_name: &ShortFileName,
        block: BlockIdx,
    ) -> Result<Option<DirEntry>, Error<D::Error>>
    where
        D: BlockDevice,
    {
        let mut blocks = [Block::new()];
        block_device
            .read(&mut blocks, block, "read_dir")
            .map_err(Error::DeviceError)?;
        for entry in 0..Block::LEN / OnDiskDirEntry::LEN {
            let start = entry * OnDiskDirEntry::LEN;
            let end = (entry + 1) * OnDiskDirEntry::LEN;
            let dir_entry = OnDiskDirEntry::new(&blocks[0][start..end]);
            if dir_entry.is_end() {
                return Ok(None);
            } else if dir_entry.matches(match_name) {
                // Safe, since Block::LEN always fits on a u32
                let start = u32::try_from(start).unwrap();
                return Ok(Some(dir_entry.get_entry(fat_type, block, start)));
            }
        }
        Err(Error::NotFound)
    }

    /// Delete an entry from the given directory
    pub(crate) fn delete_directory_entry<D>(
        &self,
        block_device: &D,
        dir: &DirectoryInfo,
        match_name: &ShortFileName,
    ) -> Result<(), Error<D::Error>>
    where
        D: BlockDevice,
    {
        match &self.fat_specific_info {
            FatSpecificInfo::Fat16(fat16_info) => {
                // Root directories on FAT16 have a fixed size, because they use
                // a specially reserved space on disk (see
                // `first_root_dir_block`). Other directories can have any size
                // as they are made of regular clusters.
                let mut current_cluster = Some(dir.cluster);
                let mut first_dir_block_num = match dir.cluster {
                    ClusterId::ROOT_DIR => self.lba_start + fat16_info.first_root_dir_block,
                    _ => self.cluster_to_block(dir.cluster),
                };
                let dir_size = match dir.cluster {
                    ClusterId::ROOT_DIR => {
                        let len_bytes =
                            u32::from(fat16_info.root_entries_count) * OnDiskDirEntry::LEN_U32;
                        BlockCount::from_bytes(len_bytes)
                    }
                    _ => BlockCount(u32::from(self.blocks_per_cluster)),
                };

                // Walk the directory
                let mut block_cache = BlockCache::empty();
                let mut steps = 0u32;
                while let Some(cluster) = current_cluster {
                    // Scan the cluster / root dir a block at a time
                    for block in first_dir_block_num.range(dir_size) {
                        match self.delete_entry_in_block(block_device, match_name, block) {
                            Ok(Some(())) => return Ok(()),
                            Ok(None) => return Err(Error::NotFound),
                            Err(Error::NotFound) => {}
                            Err(err) => return Err(err),
                        }
                    }
                    // if it's not the root dir, find the next cluster so we can keep looking
                    if cluster != ClusterId::ROOT_DIR {
                        current_cluster = match self.follow_dir(
                            block_device,
                            cluster,
                            &mut block_cache,
                            &mut steps,
                        )? {
                            Some(n) => {
                                first_dir_block_num = self.cluster_to_block(n);
                                Some(n)
                            }
                            None => None,
                        };
                    } else {
                        current_cluster = None;
                    }
                }
                // Ok, give up
            }
            FatSpecificInfo::Fat32(fat32_info) => {
                // Root directories on FAT32 start at a specified cluster, but
                // they can have any length.
                let mut current_cluster = match dir.cluster {
                    ClusterId::ROOT_DIR => Some(fat32_info.first_root_dir_cluster),
                    _ => Some(dir.cluster),
                };
                // Walk the directory
                let mut block_cache = BlockCache::empty();
                let mut steps = 0u32;
                while let Some(cluster) = current_cluster {
                    // Scan the cluster a block at a time
                    let block_idx = self.cluster_to_block(cluster);
                    for block in block_idx.range(BlockCount(u32::from(self.blocks_per_cluster))) {
                        match self.delete_entry_in_block(block_device, match_name, block) {
                            Ok(Some(())) => return Ok(()),
                            Ok(None) => return Err(Error::NotFound),
                            Err(Error::NotFound) => continue,
                            Err(err) => return Err(err),
                        }
                    }
                    current_cluster =
                        self.follow_dir(block_device, cluster, &mut block_cache, &mut steps)?;
                }
                // Ok, give up
            }
        }
        // If we get here we never found the right entry in any of the
        // blocks that made up the directory
        Err(Error::NotFound)
    }

    /// Deletes a directory entry from a block of directory entries.
    ///
    /// Entries are marked as deleted by setting the first byte of the file name
    /// to a special value.
    /// `Ok(None)` is the end marker. `Ok(Some(()))` deleted the entry.
    /// `Err(NotFound)` means this block did not contain it.
    fn delete_entry_in_block<D>(
        &self,
        block_device: &D,
        match_name: &ShortFileName,
        block: BlockIdx,
    ) -> Result<Option<()>, Error<D::Error>>
    where
        D: BlockDevice,
    {
        let mut blocks = [Block::new()];
        block_device
            .read(&mut blocks, block, "read_dir")
            .map_err(Error::DeviceError)?;
        for entry in 0..Block::LEN / OnDiskDirEntry::LEN {
            let start = entry * OnDiskDirEntry::LEN;
            let end = (entry + 1) * OnDiskDirEntry::LEN;
            let dir_entry = OnDiskDirEntry::new(&blocks[0][start..end]);
            if dir_entry.is_end() {
                return Ok(None);
            } else if dir_entry.matches(match_name) {
                let mut blocks = blocks;
                blocks[0].contents[start] = 0xE5;
                block_device
                    .write(&blocks, block)
                    .map_err(Error::DeviceError)?;
                return Ok(Some(()));
            }
        }
        Err(Error::NotFound)
    }

    /// Finds the next free cluster after the start_cluster and before end_cluster
    pub(crate) fn find_next_free_cluster<D>(
        &self,
        block_device: &D,
        start_cluster: ClusterId,
        end_cluster: ClusterId,
    ) -> Result<ClusterId, Error<D::Error>>
    where
        D: BlockDevice,
    {
        let mut blocks = [Block::new()];
        let mut current_cluster = start_cluster;
        match &self.fat_specific_info {
            FatSpecificInfo::Fat16(_fat16_info) => {
                while current_cluster.0 < end_cluster.0 {
                    trace!(
                        "current_cluster={:?}, end_cluster={:?}",
                        current_cluster,
                        end_cluster
                    );
                    let fat_offset = current_cluster.0 * 2;
                    trace!("fat_offset = {:?}", fat_offset);
                    let this_fat_block_num =
                        self.lba_start + self.fat_start.offset_bytes(fat_offset);
                    trace!("this_fat_block_num = {:?}", this_fat_block_num);
                    let mut this_fat_ent_offset = usize::try_from(fat_offset % Block::LEN_U32)
                        .map_err(|_| Error::ConversionError)?;
                    trace!("Reading block {:?}", this_fat_block_num);
                    block_device
                        .read(&mut blocks, this_fat_block_num, "next_cluster")
                        .map_err(Error::DeviceError)?;

                    while this_fat_ent_offset <= Block::LEN - 2 && current_cluster.0 < end_cluster.0
                    {
                        let fat_entry = LittleEndian::read_u16(
                            &blocks[0][this_fat_ent_offset..=this_fat_ent_offset + 1],
                        );
                        if fat_entry == 0 {
                            return Ok(current_cluster);
                        }
                        this_fat_ent_offset += 2;
                        current_cluster += 1;
                    }
                }
            }
            FatSpecificInfo::Fat32(_fat32_info) => {
                while current_cluster.0 < end_cluster.0 {
                    trace!(
                        "current_cluster={:?}, end_cluster={:?}",
                        current_cluster,
                        end_cluster
                    );
                    let fat_offset = current_cluster.0 * 4;
                    trace!("fat_offset = {:?}", fat_offset);
                    let this_fat_block_num =
                        self.lba_start + self.fat_start.offset_bytes(fat_offset);
                    trace!("this_fat_block_num = {:?}", this_fat_block_num);
                    let mut this_fat_ent_offset = usize::try_from(fat_offset % Block::LEN_U32)
                        .map_err(|_| Error::ConversionError)?;
                    trace!("Reading block {:?}", this_fat_block_num);
                    block_device
                        .read(&mut blocks, this_fat_block_num, "next_cluster")
                        .map_err(Error::DeviceError)?;

                    while this_fat_ent_offset <= Block::LEN - 4 && current_cluster.0 < end_cluster.0
                    {
                        let fat_entry = LittleEndian::read_u32(
                            &blocks[0][this_fat_ent_offset..=this_fat_ent_offset + 3],
                        ) & 0x0FFF_FFFF;
                        if fat_entry == 0 {
                            return Ok(current_cluster);
                        }
                        this_fat_ent_offset += 4;
                        current_cluster += 1;
                    }
                }
            }
        }
        warn!("Out of space...");
        Err(Error::NotEnoughSpace)
    }

    /// Tries to allocate a cluster
    pub(crate) fn alloc_cluster<D>(
        &mut self,
        block_device: &D,
        prev_cluster: Option<ClusterId>,
        zero: bool,
    ) -> Result<ClusterId, Error<D::Error>>
    where
        D: BlockDevice,
    {
        debug!("Allocating new cluster, prev_cluster={:?}", prev_cluster);
        let end_cluster = ClusterId(self.cluster_count + RESERVED_ENTRIES);
        let start_cluster = match self.next_free_cluster {
            Some(cluster) if cluster.0 < end_cluster.0 => cluster,
            _ => ClusterId(RESERVED_ENTRIES),
        };
        trace!(
            "Finding next free between {:?}..={:?}",
            start_cluster,
            end_cluster
        );
        let new_cluster =
            match self.find_next_free_cluster(block_device, start_cluster, end_cluster) {
                Ok(cluster) => cluster,
                Err(_) if start_cluster.0 > RESERVED_ENTRIES => {
                    debug!(
                        "Retrying, finding next free between {:?}..={:?}",
                        ClusterId(RESERVED_ENTRIES),
                        end_cluster
                    );
                    self.find_next_free_cluster(
                        block_device,
                        ClusterId(RESERVED_ENTRIES),
                        end_cluster,
                    )?
                }
                Err(e) => return Err(e),
            };
        self.update_fat(block_device, new_cluster, ClusterId::END_OF_FILE)?;
        if let Some(cluster) = prev_cluster {
            trace!(
                "Updating old cluster {:?} to {:?} in FAT",
                cluster,
                new_cluster
            );
            self.update_fat(block_device, cluster, new_cluster)?;
        }
        trace!(
            "Finding next free between {:?}..={:?}",
            new_cluster,
            end_cluster
        );
        // The cluster is already marked end-of-file and linked. A missing
        // next-free hint only means the volume is now full; it is not a
        // failed allocation. Returning NotEnoughSpace here used to leave
        // that last cluster linked while the caller treated the write as
        // DiskFull.
        self.next_free_cluster =
            match self.find_next_free_cluster(block_device, new_cluster, end_cluster) {
                Ok(cluster) => Some(cluster),
                Err(Error::NotEnoughSpace) if new_cluster.0 > RESERVED_ENTRIES => {
                    match self.find_next_free_cluster(
                        block_device,
                        ClusterId(RESERVED_ENTRIES),
                        end_cluster,
                    ) {
                        Ok(cluster) => Some(cluster),
                        Err(Error::NotEnoughSpace) => None,
                        Err(e) => return Err(e),
                    }
                }
                Err(Error::NotEnoughSpace) => None,
                Err(e) => return Err(e),
            };
        debug!("Next free cluster is {:?}", self.next_free_cluster);
        if let Some(ref mut number_free_cluster) = self.free_clusters_count {
            // FSInfo counts are advisory. A stale zero must not wrap on a
            // successful allocation; the next close writes the hint back.
            *number_free_cluster = number_free_cluster.saturating_sub(1);
        };
        if zero {
            let blocks = [Block::new()];
            let first_block = self.cluster_to_block(new_cluster);
            let num_blocks = BlockCount(u32::from(self.blocks_per_cluster));
            for block in first_block.range(num_blocks) {
                block_device
                    .write(&blocks, block)
                    .map_err(Error::DeviceError)?;
            }
        }
        debug!("All done, returning {:?}", new_cluster);
        Ok(new_cluster)
    }

    /// Marks the input cluster as an EOF and all the subsequent clusters in the chain as free
    pub(crate) fn truncate_cluster_chain<D>(
        &mut self,
        block_device: &D,
        cluster: ClusterId,
    ) -> Result<(), Error<D::Error>>
    where
        D: BlockDevice,
    {
        if cluster.0 < RESERVED_ENTRIES {
            // file doesn't have any valid cluster allocated, there is nothing to do
            return Ok(());
        }
        let mut next = {
            let mut block_cache = BlockCache::empty();
            match self.next_cluster(block_device, cluster, &mut block_cache) {
                Ok(n) => n,
                Err(Error::EndOfFile) => return Ok(()),
                Err(e) => return Err(e),
            }
        };
        if let Some(ref mut next_free_cluster) = self.next_free_cluster {
            if next_free_cluster.0 > next.0 {
                *next_free_cluster = next;
            }
        } else {
            self.next_free_cluster = Some(next);
        }
        self.update_fat(block_device, cluster, ClusterId::END_OF_FILE)?;
        let mut steps = 0u32;
        loop {
            steps = steps.saturating_add(1);
            if steps > self.cluster_count {
                return Err(Error::BadCluster);
            }
            let mut block_cache = BlockCache::empty();
            match self.next_cluster(block_device, next, &mut block_cache) {
                Ok(n) if n == next => return Err(Error::BadCluster),
                Ok(n) => {
                    self.update_fat(block_device, next, ClusterId::EMPTY)?;
                    next = n;
                }
                Err(Error::EndOfFile) => {
                    self.update_fat(block_device, next, ClusterId::EMPTY)?;
                    break;
                }
                Err(e) => return Err(e),
            }
            if let Some(ref mut number_free_cluster) = self.free_clusters_count {
                *number_free_cluster += 1;
            };
        }
        Ok(())
    }

    /// FAT sector and byte offset of `cluster`'s table entry.
    fn fat_entry_location(&self, cluster: ClusterId) -> (BlockIdx, usize) {
        let width = match self.fat_specific_info {
            FatSpecificInfo::Fat16(_) => 2,
            FatSpecificInfo::Fat32(_) => 4,
        };
        let fat_offset = cluster.0.saturating_mul(width);
        let block = self.lba_start + self.fat_start.offset_bytes(fat_offset);
        let ent = (fat_offset % Block::LEN_U32) as usize;
        (block, ent)
    }

    /// Matching FAT2 sector for a FAT1 block, when the volume has two copies.
    fn second_fat_block(&self, fat1: BlockIdx) -> Option<BlockIdx> {
        let start = self.second_fat_start?;
        let sector = fat1
            .0
            .saturating_sub(self.lba_start.0)
            .saturating_sub(self.fat_start.0);
        Some(self.lba_start + start + BlockCount(sector))
    }

    /// Decode the successor of `cluster` from a loaded FAT sector.
    ///
    /// Matches [`Self::next_cluster`]: FAT32 free space is an unterminated
    /// chain, and FAT16 free space is cluster 0, which the caller rejects.
    fn next_cluster_in_block<E>(
        &self,
        block: &Block,
        cluster: ClusterId,
    ) -> Result<Option<ClusterId>, Error<E>>
    where
        E: core::fmt::Debug,
    {
        let (_fat_block, ent) = self.fat_entry_location(cluster);
        match self.fat_specific_info {
            FatSpecificInfo::Fat16(_) => {
                let fat_entry = LittleEndian::read_u16(&block[ent..=ent + 1]);
                match fat_entry {
                    0xFFF7 => Err(Error::BadCluster),
                    0xFFF8..=0xFFFF => Ok(None),
                    f => Ok(Some(ClusterId(u32::from(f)))),
                }
            }
            FatSpecificInfo::Fat32(_) => {
                let fat_entry = LittleEndian::read_u32(&block[ent..=ent + 3]) & 0x0FFF_FFFF;
                match fat_entry {
                    0x0000_0000 => Err(Error::UnterminatedFatChain),
                    0x0FFF_FFF7 => Err(Error::BadCluster),
                    0x0000_0001 | 0x0FFF_FFF8..=0x0FFF_FFFF => Ok(None),
                    f => Ok(Some(ClusterId(f))),
                }
            }
        }
    }

    /// Mark `cluster` free in a loaded FAT sector. FAT32 keeps the top nibble.
    fn clear_fat_entry_in_block(&self, block: &mut Block, cluster: ClusterId) {
        let (_fat_block, ent) = self.fat_entry_location(cluster);
        match self.fat_specific_info {
            FatSpecificInfo::Fat16(_) => {
                LittleEndian::write_u16(&mut block[ent..=ent + 1], 0);
            }
            FatSpecificInfo::Fat32(_) => {
                let existing = LittleEndian::read_u32(&block[ent..=ent + 3]);
                LittleEndian::write_u32(&mut block[ent..=ent + 3], existing & 0xF000_0000);
            }
        }
    }

    /// Write a dirty FAT sector to FAT1 and then FAT2. Never writes one copy.
    fn flush_fat_batch<D: BlockDevice>(
        &self,
        block_device: &D,
        fat_idx: BlockIdx,
        fat_block: &Block,
        dirty: &mut bool,
    ) -> Result<(), Error<D::Error>> {
        if !*dirty {
            return Ok(());
        }
        let buf = core::slice::from_ref(fat_block);
        block_device
            .write(buf, fat_idx)
            .map_err(Error::DeviceError)?;
        if let Some(fat2) = self.second_fat_block(fat_idx) {
            block_device.write(buf, fat2).map_err(Error::DeviceError)?;
        }
        *dirty = false;
        block_device.progress();
        Ok(())
    }

    /// Load the FAT sector that holds `cluster`, flushing the previous sector.
    fn hold_fat_sector<D: BlockDevice>(
        &self,
        block_device: &D,
        cluster: ClusterId,
        fat_block: &mut Block,
        fat_idx: &mut Option<BlockIdx>,
        dirty: &mut bool,
    ) -> Result<(), Error<D::Error>> {
        let (want, _) = self.fat_entry_location(cluster);
        if *fat_idx == Some(want) {
            return Ok(());
        }
        if let Some(held) = *fat_idx {
            self.flush_fat_batch(block_device, held, fat_block, dirty)?;
        }
        block_device
            .read(core::slice::from_mut(fat_block), want, "free_cluster_chain")
            .map_err(Error::DeviceError)?;
        *fat_idx = Some(want);
        *dirty = false;
        Ok(())
    }

    /// Record one freed cluster in the FSInfo hints.
    fn note_freed_cluster(&mut self, cluster: ClusterId) {
        if let Some(ref mut hint) = self.next_free_cluster {
            if hint.0 > cluster.0 {
                *hint = cluster;
            }
        } else {
            self.next_free_cluster = Some(cluster);
        }
        if let Some(ref mut count) = self.free_clusters_count {
            *count = count.saturating_add(1).min(self.cluster_count);
        }
    }

    /// Free every cluster in the chain that starts at `start`.
    ///
    /// A start cluster below the reserved FAT entries (a zero-length file,
    /// or clusters 0 and 1) is a no-op. The walk is bounded by
    /// `cluster_count` so a cycle cannot hang. Entries are cleared in a
    /// held FAT sector and that sector is written once to FAT1 and once to
    /// FAT2 before the walk moves on. FSInfo stays in memory until the
    /// volume is closed, matching allocation and truncate.
    pub(crate) fn free_cluster_chain<D: BlockDevice>(
        &mut self,
        block_device: &D,
        start: ClusterId,
    ) -> Result<(), Error<D::Error>> {
        if start.0 < RESERVED_ENTRIES {
            return Ok(());
        }
        let end = self.cluster_count.saturating_add(RESERVED_ENTRIES);
        if start.0 >= end {
            return Err(Error::BadCluster);
        }
        let mut current = start;
        let mut steps = 0u32;
        let mut fat_block = Block::new();
        let mut fat_idx: Option<BlockIdx> = None;
        let mut dirty = false;
        loop {
            steps = steps.saturating_add(1);
            if steps > self.cluster_count {
                if let Some(held) = fat_idx {
                    self.flush_fat_batch(block_device, held, &fat_block, &mut dirty)?;
                }
                return Err(Error::BadCluster);
            }
            if current.0 < RESERVED_ENTRIES || current.0 >= end {
                if let Some(held) = fat_idx {
                    self.flush_fat_batch(block_device, held, &fat_block, &mut dirty)?;
                }
                return Err(Error::BadCluster);
            }
            self.hold_fat_sector(
                block_device,
                current,
                &mut fat_block,
                &mut fat_idx,
                &mut dirty,
            )?;
            // Read the next cluster before overwriting `current` in the FAT.
            let next = match self.next_cluster_in_block::<D::Error>(&fat_block, current) {
                Ok(n) => n,
                Err(Error::UnterminatedFatChain) => {
                    // A chain that walks back onto a cluster this call already
                    // freed shows up as a jump into free space on FAT32.
                    if let Some(held) = fat_idx {
                        self.flush_fat_batch(block_device, held, &fat_block, &mut dirty)?;
                    }
                    return Err(Error::BadCluster);
                }
                Err(e) => {
                    if let Some(held) = fat_idx {
                        self.flush_fat_batch(block_device, held, &fat_block, &mut dirty)?;
                    }
                    return Err(e);
                }
            };
            if let Some(n) = next {
                if n == current || n.0 < RESERVED_ENTRIES || n.0 >= end {
                    if let Some(held) = fat_idx {
                        self.flush_fat_batch(block_device, held, &fat_block, &mut dirty)?;
                    }
                    return Err(Error::BadCluster);
                }
            }
            self.clear_fat_entry_in_block(&mut fat_block, current);
            dirty = true;
            self.note_freed_cluster(current);
            match next {
                Some(n) => current = n,
                None => {
                    if let Some(held) = fat_idx {
                        self.flush_fat_batch(block_device, held, &fat_block, &mut dirty)?;
                    }
                    return Ok(());
                }
            }
        }
    }

    /// Writes a Directory Entry to the disk
    pub(crate) fn write_entry_to_disk<D>(
        &self,
        block_device: &D,
        entry: &DirEntry,
    ) -> Result<(), Error<D::Error>>
    where
        D: BlockDevice,
    {
        let fat_type = match self.fat_specific_info {
            FatSpecificInfo::Fat16(_) => FatType::Fat16,
            FatSpecificInfo::Fat32(_) => FatType::Fat32,
        };
        let mut blocks = [Block::new()];
        block_device
            .read(&mut blocks, entry.entry_block, "read")
            .map_err(Error::DeviceError)?;
        let block = &mut blocks[0];

        let start = usize::try_from(entry.entry_offset).map_err(|_| Error::ConversionError)?;
        block[start..start + 32].copy_from_slice(&entry.serialize(fat_type)[..]);

        block_device
            .write(&blocks, entry.entry_block)
            .map_err(Error::DeviceError)?;
        Ok(())
    }
}

/// Load the boot parameter block from the start of the given partition and
/// determine if the partition contains a valid FAT16 or FAT32 file system.
pub fn parse_volume<D>(
    block_device: &D,
    lba_start: BlockIdx,
    num_blocks: BlockCount,
) -> Result<VolumeType, Error<D::Error>>
where
    D: BlockDevice,
    D::Error: core::fmt::Debug,
{
    let mut blocks = [Block::new()];
    block_device
        .read(&mut blocks, lba_start, "read_bpb")
        .map_err(Error::DeviceError)?;
    let block = &blocks[0];
    let bpb = Bpb::create_from_bytes(block).map_err(Error::FormatError)?;
    match bpb.fat_type {
        FatType::Fat16 => {
            if bpb.bytes_per_block() as usize != Block::LEN {
                return Err(Error::BadBlockSize(bpb.bytes_per_block()));
            }
            // FirstDataSector = BPB_ResvdSecCnt + (BPB_NumFATs * FATSz) + RootDirSectors;
            let root_dir_blocks = ((u32::from(bpb.root_entries_count()) * OnDiskDirEntry::LEN_U32)
                + (Block::LEN_U32 - 1))
                / Block::LEN_U32;
            let fat_start = BlockCount(u32::from(bpb.reserved_block_count()));
            let first_root_dir_block =
                fat_start + BlockCount(u32::from(bpb.num_fats()) * bpb.fat_size());
            let first_data_block = first_root_dir_block + BlockCount(root_dir_blocks);
            let mut volume = FatVolume {
                lba_start,
                num_blocks,
                name: VolumeName { data: [0u8; 11] },
                blocks_per_cluster: bpb.blocks_per_cluster(),
                first_data_block: (first_data_block),
                fat_start: BlockCount(u32::from(bpb.reserved_block_count())),
                second_fat_start: if bpb.num_fats() == 2 {
                    Some(BlockCount(
                        u32::from(bpb.reserved_block_count()) + bpb.fat_size(),
                    ))
                } else {
                    None
                },
                free_clusters_count: None,
                next_free_cluster: None,
                cluster_count: bpb.total_clusters(),
                fat_specific_info: FatSpecificInfo::Fat16(Fat16Info {
                    root_entries_count: bpb.root_entries_count(),
                    first_root_dir_block,
                }),
            };
            volume.name.data[..].copy_from_slice(bpb.volume_label());
            Ok(VolumeType::Fat(volume))
        }
        FatType::Fat32 => {
            // FirstDataSector = BPB_ResvdSecCnt + (BPB_NumFATs * FATSz);
            let first_data_block = u32::from(bpb.reserved_block_count())
                + (u32::from(bpb.num_fats()) * bpb.fat_size());

            // Safe to unwrap since this is a Fat32 Type
            let info_location = bpb.fs_info_block().unwrap();
            let mut info_blocks = [Block::new()];
            block_device
                .read(
                    &mut info_blocks,
                    lba_start + info_location,
                    "read_info_sector",
                )
                .map_err(Error::DeviceError)?;
            let info_block = &info_blocks[0];
            // The info sector is advisory. mkfs.vfat always writes one, but a
            // blank or differently signed sector must not reject the volume.
            // Unknown counts make allocation scan the FAT.
            let (free_clusters_count, next_free_cluster) =
                match InfoSector::create_from_bytes(info_block) {
                    Ok(info) => (info.free_clusters_count(), info.next_free_cluster()),
                    Err(_) => (None, None),
                };

            let mut volume = FatVolume {
                lba_start,
                num_blocks,
                name: VolumeName { data: [0u8; 11] },
                blocks_per_cluster: bpb.blocks_per_cluster(),
                first_data_block: BlockCount(first_data_block),
                fat_start: BlockCount(u32::from(bpb.reserved_block_count())),
                second_fat_start: if bpb.num_fats() == 2 {
                    Some(BlockCount(
                        u32::from(bpb.reserved_block_count()) + bpb.fat_size(),
                    ))
                } else {
                    None
                },
                free_clusters_count,
                next_free_cluster,
                cluster_count: bpb.total_clusters(),
                fat_specific_info: FatSpecificInfo::Fat32(Fat32Info {
                    info_location: lba_start + info_location,
                    first_root_dir_cluster: ClusterId(bpb.first_root_dir_cluster()),
                }),
            };
            volume.name.data[..].copy_from_slice(bpb.volume_label());
            Ok(VolumeType::Fat(volume))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fat::{Fat16Info, Fat32Info, FatSpecificInfo};
    use core::cell::RefCell;

    struct RamDisk {
        blocks: RefCell<std::vec::Vec<Block>>,
        writes: core::cell::Cell<u32>,
        fat_sectors: u32,
        second_fat: bool,
    }

    impl RamDisk {
        fn with_fat32(entries: &[u32]) -> Self {
            Self::with_fat32_layout(entries, 1, false)
        }

        fn with_fat32_layout(entries: &[u32], fat_sectors: u32, second_fat: bool) -> Self {
            let fat_sectors = fat_sectors.max(1);
            let copies = if second_fat { 2 } else { 1 };
            let mut blocks = std::vec![Block::new(); (fat_sectors * copies) as usize + 1];
            for (cluster, entry) in entries.iter().enumerate() {
                let byte = cluster * 4;
                let sector = byte / Block::LEN;
                let offset = byte % Block::LEN;
                if sector >= fat_sectors as usize {
                    break;
                }
                LittleEndian::write_u32(&mut blocks[sector].contents[offset..offset + 4], *entry);
                if second_fat {
                    let fat2 = fat_sectors as usize + sector;
                    LittleEndian::write_u32(&mut blocks[fat2].contents[offset..offset + 4], *entry);
                }
            }
            Self {
                blocks: RefCell::new(blocks),
                writes: core::cell::Cell::new(0),
                fat_sectors,
                second_fat,
            }
        }

        fn writes(&self) -> u32 {
            self.writes.get()
        }

        fn fat_entry(&self, cluster: u32) -> u32 {
            self.fat_entry_in(0, cluster)
        }

        fn fat_entry_in(&self, copy: u32, cluster: u32) -> u32 {
            let byte = (cluster * 4) as usize;
            let sector = byte / Block::LEN;
            let offset = byte % Block::LEN;
            let base = if copy == 0 {
                0
            } else {
                self.fat_sectors as usize
            };
            LittleEndian::read_u32(
                &self.blocks.borrow()[base + sector].contents[offset..offset + 4],
            ) & 0x0FFF_FFFF
        }

        fn fats_match(&self, last_cluster: u32) -> bool {
            if !self.second_fat {
                return true;
            }
            (0..=last_cluster)
                .all(|cluster| self.fat_entry_in(0, cluster) == self.fat_entry_in(1, cluster))
        }

        fn used_clusters(&self, last_cluster: u32) -> u32 {
            (2..=last_cluster)
                .filter(|cluster| self.fat_entry(*cluster) != 0)
                .count() as u32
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
            let disk = self.blocks.borrow();
            for (i, block) in blocks.iter_mut().enumerate() {
                let idx = start_block_idx.0 as usize + i;
                *block = disk.get(idx).cloned().ok_or("read past end")?;
            }
            Ok(())
        }

        fn write(&self, blocks: &[Block], start_block_idx: BlockIdx) -> Result<(), Self::Error> {
            let mut disk = self.blocks.borrow_mut();
            for (i, block) in blocks.iter().enumerate() {
                let idx = start_block_idx.0 as usize + i;
                if idx >= disk.len() {
                    return Err("write past end");
                }
                disk[idx] = block.clone();
                self.writes.set(self.writes.get().saturating_add(1));
            }
            Ok(())
        }

        fn num_blocks(&self) -> Result<BlockCount, Self::Error> {
            Ok(BlockCount(self.blocks.borrow().len() as u32))
        }
    }

    fn nearly_full_volume(last_free: ClusterId) -> FatVolume {
        FatVolume {
            lba_start: BlockIdx(0),
            num_blocks: BlockCount(16),
            name: VolumeName::new(*b"TESTVOL    "),
            blocks_per_cluster: 1,
            first_data_block: BlockCount(2),
            fat_start: BlockCount(0),
            second_fat_start: None,
            free_clusters_count: Some(1),
            next_free_cluster: Some(last_free),
            cluster_count: last_free.0 - 1,
            fat_specific_info: FatSpecificInfo::Fat32(Fat32Info {
                first_root_dir_cluster: ClusterId(2),
                info_location: BlockIdx(1),
            }),
        }
    }

    /// One free cluster remains. Allocating it must succeed and clear the
    /// next-free hint. A later allocation fails with NotEnoughSpace and
    /// leaves the FAT unchanged.
    #[test]
    fn alloc_last_free_cluster_succeeds_then_disk_full_is_clean() {
        const LAST: u32 = 9;
        // One FAT block holds 128 entries. Mark every slot past the last
        // cluster so a scan cannot treat padding as free space.
        let mut entries = std::vec![0x0FFF_FFFFu32; 128];
        entries[0] = 0x0FFF_FFF8;
        entries[1] = 0x0FFF_FFFF;
        for cluster in 2..LAST {
            entries[cluster as usize] = 0x0FFF_FFFF;
        }
        entries[LAST as usize] = 0;
        let disk = RamDisk::with_fat32(&entries);
        let mut volume = nearly_full_volume(ClusterId(LAST));
        let prev = ClusterId(LAST - 1);

        let allocated = volume
            .alloc_cluster(&disk, Some(prev), false)
            .expect("last free cluster must allocate");
        assert_eq!(allocated, ClusterId(LAST));
        assert_eq!(volume.next_free_cluster, None);
        assert_eq!(disk.fat_entry(prev.0), LAST);
        assert_eq!(disk.fat_entry(LAST), 0x0FFF_FFFF);
        assert_eq!(volume.free_clusters_count, Some(0));
        let used_after_last = disk.used_clusters(LAST);
        assert_eq!(used_after_last, LAST - 1);

        let err = volume
            .alloc_cluster(&disk, Some(ClusterId(LAST)), false)
            .expect_err("a full volume must refuse another cluster");
        assert!(matches!(err, Error::NotEnoughSpace));
        assert_eq!(disk.fat_entry(prev.0), LAST);
        assert_eq!(disk.fat_entry(LAST), 0x0FFF_FFFF);
        assert_eq!(disk.used_clusters(LAST), used_after_last);
        assert_eq!(volume.next_free_cluster, None);
    }

    fn chain_volume(free_count: u32, next_free: ClusterId) -> FatVolume {
        chain_volume_layout(free_count, next_free, 8, 1, false)
    }

    fn chain_volume_layout(
        free_count: u32,
        next_free: ClusterId,
        cluster_count: u32,
        fat_sectors: u32,
        second_fat: bool,
    ) -> FatVolume {
        FatVolume {
            lba_start: BlockIdx(0),
            num_blocks: BlockCount(fat_sectors.saturating_mul(if second_fat { 2 } else { 1 }) + 2),
            name: VolumeName::new(*b"TESTVOL    "),
            blocks_per_cluster: 1,
            first_data_block: BlockCount(fat_sectors.saturating_mul(if second_fat {
                2
            } else {
                1
            })),
            fat_start: BlockCount(0),
            second_fat_start: if second_fat {
                Some(BlockCount(fat_sectors))
            } else {
                None
            },
            free_clusters_count: Some(free_count),
            next_free_cluster: Some(next_free),
            cluster_count,
            fat_specific_info: FatSpecificInfo::Fat32(Fat32Info {
                first_root_dir_cluster: ClusterId(2),
                info_location: BlockIdx(1),
            }),
        }
    }

    fn fat32_entries() -> std::vec::Vec<u32> {
        let mut entries = std::vec![0x0FFF_FFFFu32; 128];
        entries[0] = 0x0FFF_FFF8;
        entries[1] = 0x0FFF_FFFF;
        entries
    }

    #[test]
    fn free_cluster_chain_releases_a_single_cluster() {
        let mut entries = fat32_entries();
        entries[3] = 0x0FFF_FFFF;
        let disk = RamDisk::with_fat32(&entries);
        let mut volume = chain_volume(7, ClusterId(4));

        volume
            .free_cluster_chain(&disk, ClusterId(3))
            .expect("single cluster");
        assert_eq!(disk.fat_entry(0), 0x0FFF_FFF8);
        assert_eq!(disk.fat_entry(1), 0x0FFF_FFFF);
        assert_eq!(disk.fat_entry(3), 0);
        assert_eq!(volume.free_clusters_count, Some(8));
        assert_eq!(volume.next_free_cluster, Some(ClusterId(3)));
    }

    #[test]
    fn free_cluster_chain_releases_every_cluster_in_the_chain() {
        let mut entries = fat32_entries();
        entries[3] = 4;
        entries[4] = 5;
        entries[5] = 0x0FFF_FFFF;
        let disk = RamDisk::with_fat32(&entries);
        let mut volume = chain_volume(5, ClusterId(6));

        volume
            .free_cluster_chain(&disk, ClusterId(3))
            .expect("three cluster chain");
        assert_eq!(disk.fat_entry(3), 0);
        assert_eq!(disk.fat_entry(4), 0);
        assert_eq!(disk.fat_entry(5), 0);
        assert_eq!(volume.free_clusters_count, Some(8));
        assert_eq!(volume.next_free_cluster, Some(ClusterId(3)));
    }

    #[test]
    fn free_cluster_chain_skips_reserved_start_clusters() {
        let entries = fat32_entries();
        let disk = RamDisk::with_fat32(&entries);
        let mut volume = chain_volume(8, ClusterId(2));

        volume
            .free_cluster_chain(&disk, ClusterId(0))
            .expect("cluster 0");
        volume
            .free_cluster_chain(&disk, ClusterId(1))
            .expect("cluster 1");
        assert_eq!(disk.fat_entry(0), 0x0FFF_FFF8);
        assert_eq!(disk.fat_entry(1), 0x0FFF_FFFF);
        assert_eq!(volume.free_clusters_count, Some(8));
        assert_eq!(volume.next_free_cluster, Some(ClusterId(2)));
    }

    #[test]
    fn free_cluster_chain_rejects_a_self_loop() {
        let mut entries = fat32_entries();
        entries[3] = 3;
        let disk = RamDisk::with_fat32(&entries);
        let mut volume = chain_volume(7, ClusterId(4));

        let err = volume
            .free_cluster_chain(&disk, ClusterId(3))
            .expect_err("self-loop");
        assert!(matches!(err, Error::BadCluster));
    }

    #[test]
    fn free_cluster_chain_rejects_a_cycle() {
        let mut entries = fat32_entries();
        entries[3] = 4;
        entries[4] = 3;
        let disk = RamDisk::with_fat32(&entries);
        let mut volume = chain_volume(6, ClusterId(5));

        let err = volume
            .free_cluster_chain(&disk, ClusterId(3))
            .expect_err("cycle");
        assert!(matches!(err, Error::BadCluster));
    }

    #[test]
    fn free_cluster_chain_contiguous_writes_scale_with_fat_sectors() {
        const CLUSTERS: u32 = 300;
        const FAT_SECTORS: u32 = 3;
        let mut entries = std::vec![0x0FFF_FFFFu32; (FAT_SECTORS as usize) * 128];
        entries[0] = 0x0FFF_FFF8;
        entries[1] = 0x0FFF_FFFF;
        for cluster in 2..CLUSTERS + 1 {
            entries[cluster as usize] = cluster + 1;
        }
        entries[(CLUSTERS + 1) as usize] = 0x0FFF_FFFF;
        let disk = RamDisk::with_fat32_layout(&entries, FAT_SECTORS, true);
        let mut volume = chain_volume_layout(0, ClusterId(2), CLUSTERS, FAT_SECTORS, true);

        volume
            .free_cluster_chain(&disk, ClusterId(2))
            .expect("contiguous chain");
        for cluster in 2..=CLUSTERS + 1 {
            assert_eq!(
                disk.fat_entry(cluster),
                0,
                "cluster {cluster} still allocated"
            );
        }
        assert!(disk.fats_match(CLUSTERS + 1));
        // Before sector batching this walk wrote twice per cluster (FAT1
        // and FAT2). After batching the bound is FAT sectors times copies.
        let writes = disk.writes();
        assert!(
            writes <= FAT_SECTORS * 2,
            "contiguous free wrote {writes} blocks; expected at most {} (sectors x copies)",
            FAT_SECTORS * 2
        );
        assert_eq!(volume.free_clusters_count, Some(CLUSTERS));
        assert_eq!(volume.next_free_cluster, Some(ClusterId(2)));
    }

    #[test]
    fn free_cluster_chain_fragmented_bounce_frees_every_cluster() {
        const FAT_SECTORS: u32 = 2;
        let mut entries = std::vec![0x0FFF_FFFFu32; (FAT_SECTORS as usize) * 128];
        entries[0] = 0x0FFF_FFF8;
        entries[1] = 0x0FFF_FFFF;
        // Bounce between FAT sector 0 (clusters 2..) and sector 1 (128..).
        let chain = [2u32, 130, 3, 131, 4, 132, 5, 133];
        for pair in chain.windows(2) {
            entries[pair[0] as usize] = pair[1];
        }
        entries[*chain.last().unwrap() as usize] = 0x0FFF_FFFF;
        let disk = RamDisk::with_fat32_layout(&entries, FAT_SECTORS, true);
        let mut volume = chain_volume_layout(0, ClusterId(2), 254, FAT_SECTORS, true);

        volume
            .free_cluster_chain(&disk, ClusterId(2))
            .expect("fragmented chain");
        for cluster in chain {
            assert_eq!(
                disk.fat_entry(cluster),
                0,
                "cluster {cluster} still allocated"
            );
            assert_eq!(disk.fat_entry_in(1, cluster), 0);
        }
        assert!(disk.fats_match(255));
        assert_eq!(disk.fat_entry(0), 0x0FFF_FFF8);
        assert_eq!(disk.fat_entry(1), 0x0FFF_FFFF);
        assert_eq!(volume.free_clusters_count, Some(chain.len() as u32));
        assert_eq!(volume.next_free_cluster, Some(ClusterId(2)));
    }

    fn fat16_entries() -> std::vec::Vec<u16> {
        let mut entries = std::vec![0xFFFFu16; 512];
        entries[0] = 0xFFF8;
        entries[1] = 0xFFFF;
        entries
    }

    struct Fat16RamDisk {
        blocks: RefCell<std::vec::Vec<Block>>,
        fat_sectors: u32,
        second_fat: bool,
    }

    impl Fat16RamDisk {
        fn with_layout(entries: &[u16], fat_sectors: u32, second_fat: bool) -> Self {
            let fat_sectors = fat_sectors.max(1);
            let copies = if second_fat { 2 } else { 1 };
            let mut blocks = std::vec![Block::new(); (fat_sectors * copies) as usize];
            for (cluster, entry) in entries.iter().enumerate() {
                let byte = cluster * 2;
                let sector = byte / Block::LEN;
                let offset = byte % Block::LEN;
                if sector >= fat_sectors as usize {
                    break;
                }
                LittleEndian::write_u16(&mut blocks[sector].contents[offset..offset + 2], *entry);
                if second_fat {
                    let fat2 = fat_sectors as usize + sector;
                    LittleEndian::write_u16(&mut blocks[fat2].contents[offset..offset + 2], *entry);
                }
            }
            Self {
                blocks: RefCell::new(blocks),
                fat_sectors,
                second_fat,
            }
        }

        fn fat_entry_in(&self, copy: u32, cluster: u32) -> u16 {
            let byte = (cluster * 2) as usize;
            let sector = byte / Block::LEN;
            let offset = byte % Block::LEN;
            let base = if copy == 0 {
                0
            } else {
                self.fat_sectors as usize
            };
            LittleEndian::read_u16(
                &self.blocks.borrow()[base + sector].contents[offset..offset + 2],
            )
        }

        fn fats_match(&self, last_cluster: u32) -> bool {
            if !self.second_fat {
                return true;
            }
            (0..=last_cluster)
                .all(|cluster| self.fat_entry_in(0, cluster) == self.fat_entry_in(1, cluster))
        }
    }

    impl BlockDevice for Fat16RamDisk {
        type Error = &'static str;

        fn read(
            &self,
            blocks: &mut [Block],
            start_block_idx: BlockIdx,
            _reason: &str,
        ) -> Result<(), Self::Error> {
            let disk = self.blocks.borrow();
            for (i, block) in blocks.iter_mut().enumerate() {
                let idx = start_block_idx.0 as usize + i;
                *block = disk.get(idx).cloned().ok_or("read past end")?;
            }
            Ok(())
        }

        fn write(&self, blocks: &[Block], start_block_idx: BlockIdx) -> Result<(), Self::Error> {
            let mut disk = self.blocks.borrow_mut();
            for (i, block) in blocks.iter().enumerate() {
                let idx = start_block_idx.0 as usize + i;
                if idx >= disk.len() {
                    return Err("write past end");
                }
                disk[idx] = block.clone();
            }
            Ok(())
        }

        fn num_blocks(&self) -> Result<BlockCount, Self::Error> {
            Ok(BlockCount(self.blocks.borrow().len() as u32))
        }
    }

    fn fat16_chain_volume(cluster_count: u32, fat_sectors: u32, second_fat: bool) -> FatVolume {
        FatVolume {
            lba_start: BlockIdx(0),
            num_blocks: BlockCount(fat_sectors.saturating_mul(if second_fat { 2 } else { 1 }) + 2),
            name: VolumeName::new(*b"TESTVOL    "),
            blocks_per_cluster: 1,
            first_data_block: BlockCount(fat_sectors.saturating_mul(if second_fat {
                2
            } else {
                1
            })),
            fat_start: BlockCount(0),
            second_fat_start: if second_fat {
                Some(BlockCount(fat_sectors))
            } else {
                None
            },
            free_clusters_count: Some(0),
            next_free_cluster: Some(ClusterId(2)),
            cluster_count,
            fat_specific_info: FatSpecificInfo::Fat16(Fat16Info {
                first_root_dir_block: BlockCount(fat_sectors),
                root_entries_count: 16,
            }),
        }
    }

    #[test]
    fn free_cluster_chain_fat16_releases_a_fragmented_chain() {
        const FAT_SECTORS: u32 = 2;
        let mut entries = fat16_entries();
        // FAT16 holds 256 entries per sector, so bounce across the boundary.
        let chain = [2u32, 258, 3, 259, 4, 260];
        for pair in chain.windows(2) {
            entries[pair[0] as usize] = pair[1] as u16;
        }
        entries[*chain.last().unwrap() as usize] = 0xFFFF;
        let disk = Fat16RamDisk::with_layout(&entries, FAT_SECTORS, true);
        let mut volume = fat16_chain_volume(510, FAT_SECTORS, true);

        volume
            .free_cluster_chain(&disk, ClusterId(2))
            .expect("fat16 chain");
        for cluster in chain {
            assert_eq!(disk.fat_entry_in(0, cluster), 0);
            assert_eq!(disk.fat_entry_in(1, cluster), 0);
        }
        assert!(disk.fats_match(511));
        assert_eq!(disk.fat_entry_in(0, 0), 0xFFF8);
        assert_eq!(disk.fat_entry_in(0, 1), 0xFFFF);
        assert_eq!(volume.free_clusters_count, Some(chain.len() as u32));
        assert_eq!(volume.next_free_cluster, Some(ClusterId(2)));
    }
}

// ****************************************************************************
//
// End Of File
//
// ****************************************************************************
