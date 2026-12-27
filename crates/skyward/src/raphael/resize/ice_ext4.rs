use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;

const BLOCK: u64 = 4096;
const ENCRYPTED: u32 = 0x800;
const EXTENTS: u32 = 0x80000;
const INLINE: u32 = 0x10000000;

fn word(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn dword(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

pub(super) struct Filesystem {
    file: File,
    descriptors: Vec<u8>,
    descriptor_size: usize,
    inode_size: usize,
    inodes_per_group: u32,
    inode_count: u32,
    blocks: u64,
}

impl Filesystem {
    pub(super) fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        let mut superblock = [0; 1024];
        file.read_exact_at(&mut superblock, 1024)?;
        let blocks = skyward_block::probe::ext4_size_from_superblock(&superblock)?
            .context("legacy ICE Data requires ext4")? / BLOCK;
        let incompat = dword(&superblock, 0x60);
        ensure!(dword(&superblock, 0x18) == 2 && dword(&superblock, 0x14) == 0
            && incompat & (0x10 | 0x400 | 0x8000) == 0
            && dword(&superblock, 0x64) & 0x200 == 0,
            "unsupported legacy ICE ext4 block or group descriptor layout");
        let inode_size = usize::from(word(&superblock, 0x58));
        let inodes_per_group = dword(&superblock, 0x28);
        let blocks_per_group = dword(&superblock, 0x20);
        let inode_count = dword(&superblock, 0);
        ensure!((128..=4096).contains(&inode_size) && inode_size.is_power_of_two()
            && (1..=32768).contains(&inodes_per_group) && (1..=32768).contains(&blocks_per_group),
            "invalid legacy ICE ext4 group geometry");
        let groups = blocks.div_ceil(u64::from(blocks_per_group));
        ensure!((1..=32768).contains(&groups)
            && groups * u64::from(inodes_per_group) == u64::from(inode_count),
            "invalid legacy ICE ext4 inode count");
        let descriptor_size = if incompat & 0x80 == 0 { 32 } else { usize::from(word(&superblock, 0xfe)) };
        ensure!(matches!(descriptor_size, 32 | 64), "unsupported legacy ICE ext4 descriptor size");
        let mut descriptors = vec![0; groups as usize * descriptor_size];
        file.read_exact_at(&mut descriptors, BLOCK)?;
        Ok(Self { file, descriptors, descriptor_size, inode_size, inodes_per_group, inode_count, blocks })
    }

    fn block(&self, index: u64, data: &mut [u8; BLOCK as usize]) -> Result<()> {
        ensure!(index > 0 && index < self.blocks, "invalid legacy ICE ext4 block {index}");
        self.file.read_exact_at(data, index * BLOCK)?;
        Ok(())
    }

    pub(super) fn max_encrypted_end_bytes(&self) -> Result<u64> {
        let mut max_end = 0u64;
        self.visit_encrypted_inodes(|_number, inode, flags, _policy| {
            if word(inode, 0) & 0xf000 != 0x4000 && flags & EXTENTS != 0 {
                self.walk_leaf_extents(&inode[0x28..0x64], 5, &mut |entry| {
                    let raw_len = word(entry, 4);
                    let len = if raw_len <= 32768 { u64::from(raw_len) } else { u64::from(raw_len - 32768) };
                    let start = u64::from(dword(entry, 8)) | (u64::from(word(entry, 6)) << 32);
                    let end = start.checked_add(len).and_then(|blocks| blocks.checked_mul(BLOCK))
                        .context("legacy ICE ext4 extent end overflow")?;
                    max_end = max_end.max(end);
                    Ok(())
                })?;
            }
            Ok(())
        })?;
        Ok(max_end)
    }

    pub(super) fn identity(&self) -> Result<[u8; 32]> {
        let mut file_hashes = Vec::new();
        let mut directories = Vec::new();
        self.visit_encrypted_inodes(|number, inode, flags, policy| {
            if word(inode, 0) & 0xf000 == 0x4000 {
                directories.push(policy);
                return Ok(());
            }
            // Legacy v1 ICE on ext4 derives keys from the xattr nonce and
            // encrypts file contents by physical block, independent of inode
            // number or unencrypted extent index block placement.
            let mut file = Sha256::new();
            file.update(policy);
            file.update(&inode[..8]);
            file.update(&inode[0x20..0x24]);
            file.update(&inode[0x6c..0x70]);
            if flags & EXTENTS != 0 {
                self.walk_leaf_extents(&inode[0x28..0x64], 5, &mut |entry| {
                    file.update(entry);
                    Ok(())
                })?;
            } else {
                ensure!(flags & INLINE != 0 || word(inode, 0) & 0xf000 == 0xa000 && dword(inode, 4) <= 60,
                    "unsupported legacy ICE encrypted inode layout at {number}");
                file.update(&inode[0x28..0x68]);
                file.update(&inode[128..]);
            }
            let hash: [u8; 32] = file.finalize().into();
            file_hashes.push(hash);
            Ok(())
        })?;
        file_hashes.sort_unstable();
        directories.sort_unstable();
        let mut files = Sha256::new();
        for hash in file_hashes {
            files.update(hash);
        }
        for policy in directories {
            files.update(policy);
        }
        Ok(files.finalize().into())
    }

    fn visit_encrypted_inodes(
        &self, mut visit: impl FnMut(u32, &[u8], u32, [u8; 28]) -> Result<()>,
    ) -> Result<()> {
        let mut bitmap = [0; BLOCK as usize];
        let mut inode_block = [0; BLOCK as usize];
        let inodes_per_block = BLOCK as usize / self.inode_size;
        for (group, descriptor) in self.descriptors.chunks_exact(self.descriptor_size).enumerate() {
            if word(descriptor, 0x12) & 1 != 0 {
                continue;
            }
            let location = |low, high| {
                u64::from(dword(descriptor, low)) | if self.descriptor_size == 64 {
                    u64::from(dword(descriptor, high)) << 32
                } else {
                    0
                }
            };
            self.block(location(4, 36), &mut bitmap)?;
            let table = location(8, 40);
            let mut loaded = None;
            for slot in 0..self.inodes_per_group as usize {
                if bitmap[slot / 8] & (1 << (slot % 8)) == 0 {
                    continue;
                }
                let number = group as u32 * self.inodes_per_group + slot as u32 + 1;
                ensure!(number <= self.inode_count, "invalid ext4 inode number");
                let index = table + (slot / inodes_per_block) as u64;
                if loaded != Some(index) {
                    self.block(index, &mut inode_block)?;
                    loaded = Some(index);
                }
                let offset = slot % inodes_per_block * self.inode_size;
                let inode = &inode_block[offset..offset + self.inode_size];
                let flags = dword(inode, 0x20);
                if flags & ENCRYPTED == 0 {
                    continue;
                }
                let policy = self.policy(inode).with_context(|| format!("read encryption policy of inode {number}"))?;
                visit(number, inode, flags, policy)?;
            }
        }
        Ok(())
    }

    fn policy(&self, inode: &[u8]) -> Result<[u8; 28]> {
        let extra = if inode.len() > 128 { usize::from(word(inode, 128)) } else { 0 };
        let mut external = [0; BLOCK as usize];
        let policy = match inode.get(128 + extra..).filter(|body| body.len() >= 4 && dword(body, 0) == 0xea020000)
            .map(|body| context(body, 4, 4)).transpose()?.flatten() {
            Some(policy) => Some(policy),
            None => {
                let index = u64::from(dword(inode, 0x68)) | (u64::from(word(inode, 0x76)) << 32);
                if index == 0 {
                    None
                } else {
                    self.block(index, &mut external)?;
                    ensure!(dword(&external, 0) == 0xea020000 && dword(&external, 8) == 1, "invalid ext4 xattr block");
                    context(&external, 32, 0)?
                }
            }
        }.context("encrypted inode has no fscrypt context")?;
        ensure!(policy[..3] == [1, 127, 4] && policy[3] & !3 == 0,
            "ICE resize requires a v1 UFS encryption policy");
        Ok(policy)
    }

    fn walk_leaf_extents(
        &self, node: &[u8], max_depth: u16, visit: &mut impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        ensure!(word(node, 0) == 0xf30a && word(node, 6) <= max_depth, "invalid ext4 extent tree");
        let count = usize::from(word(node, 2));
        let entries = node.get(12..12 + count * 12).context("ext4 extent entries overflow their node")?;
        let depth = word(node, 6);
        if depth == 0 {
            for entry in entries.chunks_exact(12) {
                visit(entry)?;
            }
        } else {
            let mut child = [0; BLOCK as usize];
            for index in entries.chunks_exact(12) {
                let block = u64::from(dword(index, 4)) | (u64::from(word(index, 8)) << 32);
                self.block(block, &mut child)?;
                self.walk_leaf_extents(&child, depth - 1, visit)?;
            }
        }
        Ok(())
    }
}

fn context(bytes: &[u8], mut entry: usize, value_base: usize) -> Result<Option<[u8; 28]>> {
    while entry + 4 <= bytes.len() && dword(bytes, entry) != 0 {
        let header = bytes.get(entry..entry + 16).context("truncated ext4 xattr entry")?;
        let name_len = usize::from(header[0]);
        let name = bytes.get(entry + 16..entry + 16 + name_len).context("truncated ext4 xattr name")?;
        if header[1] == 9 && name == b"c" {
            ensure!(dword(header, 4) == 0 && dword(header, 8) == 28, "unsupported ext4 fscrypt context storage");
            let offset = value_base + usize::from(word(header, 2));
            return Ok(Some(bytes.get(offset..offset + 28).context("truncated ext4 fscrypt context")?.try_into()?));
        }
        entry += (16 + name_len).next_multiple_of(4);
    }
    Ok(None)
}
