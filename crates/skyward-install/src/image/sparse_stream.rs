use super::{CHUNK_HEADER_BYTES_LEN, ChunkType, FILE_HEADER_BYTES_LEN, FileHeader, read_sparse_chunk};
use anyhow::{Context, Result, ensure};
use std::io::{self, Read};

pub(crate) struct SparseStream<R> {
    input: R,
    header: FileHeader,
    encoded_size: u64,
    encoded_position: u64,
    decoded_remaining: u64,
    next_index: u32,
    chunk_remaining: u64,
    fill: Option<[u8; 4]>,
    crc: crc32fast::Hasher,
}

impl<R: Read> SparseStream<R> {
    pub(crate) fn open(mut input: R, encoded_size: u64) -> Result<Self> {
        let mut raw = [0; FILE_HEADER_BYTES_LEN];
        input.read_exact(&mut raw)?;
        let header = FileHeader::from_bytes(&raw).context("read the sparse image's header")?;
        let encoded_position = FILE_HEADER_BYTES_LEN as u64;
        ensure!(header.block_size.get().is_multiple_of(4) && header.blocks > 0, "invalid sparse image geometry");
        ensure!(header.chunks > 0 && u64::from(header.chunks) * CHUNK_HEADER_BYTES_LEN as u64
            <= encoded_size.saturating_sub(encoded_position), "invalid sparse image chunk count");
        Ok(Self {
            input,
            decoded_remaining: header.total_size(),
            header,
            encoded_size,
            encoded_position,
            next_index: 0,
            chunk_remaining: 0,
            fill: None,
            crc: crc32fast::Hasher::new(),
        })
    }

    pub(crate) fn size(&self) -> u64 {
        self.header.total_size()
    }

    fn prepare_chunk(&mut self) -> Result<()> {
        while self.chunk_remaining == 0 && self.next_index < self.header.chunks {
            let index = self.next_index;
            let (kind, data, output) = read_sparse_chunk(&mut self.input, &self.header, index,
                self.encoded_position, self.encoded_size - self.encoded_position)?;
            ensure!(output <= self.decoded_remaining, "chunk {index} exceeds the expanded sparse image size");
            self.fill = match kind {
                ChunkType::Raw => None,
                ChunkType::DontCare => Some([0; 4]),
                ChunkType::Fill | ChunkType::Crc32 => {
                    let mut word = [0; 4];
                    self.input.read_exact(&mut word)?;
                    if kind == ChunkType::Crc32 {
                        ensure!(u32::from_le_bytes(word) == self.crc.clone().finalize(), "sparse chunk {index} CRC mismatch");
                    }
                    Some(word)
                }
            };
            self.encoded_position += CHUNK_HEADER_BYTES_LEN as u64 + data;
            self.decoded_remaining -= output;
            self.chunk_remaining = output;
            self.next_index += 1;
        }
        if self.chunk_remaining == 0 {
            ensure!(self.decoded_remaining == 0, "sparse chunks do not cover the declared image size");
            ensure!(self.encoded_position == self.encoded_size && self.input.read(&mut [0; 1])? == 0,
                "trailing bytes in sparse image");
            ensure!(self.header.checksum == 0 || self.header.checksum == self.crc.clone().finalize(),
                "sparse image CRC mismatch");
        }
        Ok(())
    }
}

impl<R: Read> Read for SparseStream<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        self.prepare_chunk().map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let count = self.chunk_remaining.min(buffer.len() as u64) as usize;
        let buffer = &mut buffer[..count];
        match self.fill {
            None => self.input.read_exact(buffer)?,
            Some([0, 0, 0, 0]) => buffer.fill(0),
            Some(mut pattern) => {
                pattern.rotate_right((self.chunk_remaining % 4) as usize);
                let mut words = buffer.chunks_exact_mut(pattern.len());
                for word in &mut words {
                    word.copy_from_slice(&pattern);
                }
                let tail = words.into_remainder();
                tail.copy_from_slice(&pattern[..tail.len()]);
            }
        }
        self.crc.update(buffer);
        self.chunk_remaining -= count as u64;
        Ok(count)
    }
}
