//! Checksumming (CRC32C) and crash-safe superblock/journal binary codecs.

pub const SUPERBLOCK_MAGIC: [u8; 8] = *b"RMESTORE";
pub const FORMAT_VERSION: u32 = 1;
pub const SUPERBLOCK_BLOCK_BYTES: usize = 4096;
pub const JOURNAL_ENTRY_BYTES: usize = 32;

const CRC32C_POLY: u32 = 0x82F6_3B78;

const fn build_crc32c_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ CRC32C_POLY
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const CRC32C_TABLE: [u32; 256] = build_crc32c_table();

/// Computes Castagnoli CRC32C over `data` in pure Rust without external dependencies.
#[inline]
pub fn crc32c(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        let idx = ((crc ^ (b as u32)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32C_TABLE[idx];
    }
    !crc
}

/// Persistent double-buffered superblock describing the NVMe backing layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Superblock {
    pub version: u32,
    pub page_size: u32,
    pub sector_size: u32,
    pub total_slots: u64,
    pub generation: u64,
    pub journal_blocks: u64,
    pub data_offset_bytes: u64,
}

impl Superblock {
    /// Serializes the superblock into the first 48 bytes of a 4096-byte sector block.
    pub fn encode_block(&self, buf: &mut [u8]) {
        assert!(buf.len() >= SUPERBLOCK_BLOCK_BYTES);
        buf[..SUPERBLOCK_BLOCK_BYTES].fill(0);
        buf[0..8].copy_from_slice(&SUPERBLOCK_MAGIC);
        buf[8..12].copy_from_slice(&self.version.to_le_bytes());
        buf[12..16].copy_from_slice(&self.page_size.to_le_bytes());
        buf[16..20].copy_from_slice(&self.sector_size.to_le_bytes());
        buf[20..28].copy_from_slice(&self.total_slots.to_le_bytes());
        buf[28..36].copy_from_slice(&self.generation.to_le_bytes());
        buf[36..44].copy_from_slice(&self.journal_blocks.to_le_bytes());
        buf[44..52].copy_from_slice(&self.data_offset_bytes.to_le_bytes());
        let crc = crc32c(&buf[0..52]);
        buf[52..56].copy_from_slice(&crc.to_le_bytes());
    }

    /// Decodes and verifies a 4096-byte superblock sector.
    pub fn decode_block(buf: &[u8]) -> Option<Self> {
        if buf.len() < 56 || buf[0..8] != SUPERBLOCK_MAGIC {
            return None;
        }
        let stored_crc = u32::from_le_bytes(buf[52..56].try_into().ok()?);
        if crc32c(&buf[0..52]) != stored_crc {
            return None;
        }
        let version = u32::from_le_bytes(buf[8..12].try_into().ok()?);
        if version != FORMAT_VERSION {
            return None;
        }
        Some(Self {
            version,
            page_size: u32::from_le_bytes(buf[12..16].try_into().ok()?),
            sector_size: u32::from_le_bytes(buf[16..20].try_into().ok()?),
            total_slots: u64::from_le_bytes(buf[20..28].try_into().ok()?),
            generation: u64::from_le_bytes(buf[28..36].try_into().ok()?),
            journal_blocks: u64::from_le_bytes(buf[36..44].try_into().ok()?),
            data_offset_bytes: u64::from_le_bytes(buf[44..52].try_into().ok()?),
        })
    }
}

/// Slot commitment flags stored inside each `SlotJournalEntry`.
pub const SLOT_FLAG_VALID: u16 = 1 << 0;
pub const SLOT_FLAG_COMPRESSED: u16 = 1 << 1;

/// Fixed 32-byte metadata record mapping one NVMe slot to a logical `PageId`.
///
/// Stored inside 4096-byte journal sectors (128 slots per sector) so metadata updates
/// remain sector-aligned under `FILE_FLAG_NO_BUFFERING`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotJournalEntry {
    pub page_id: u64,
    pub generation: u64,
    pub payload_len: u32,
    pub payload_crc32: u32,
    pub flags: u16,
    pub codec_id: u16,
}

impl SlotJournalEntry {
    pub const fn empty() -> Self {
        Self {
            page_id: u64::MAX,
            generation: 0,
            payload_len: 0,
            payload_crc32: 0,
            flags: 0,
            codec_id: 0,
        }
    }

    #[inline]
    pub fn is_valid(&self) -> bool {
        (self.flags & SLOT_FLAG_VALID) != 0 && self.page_id != u64::MAX
    }

    #[inline]
    pub fn is_compressed(&self) -> bool {
        (self.flags & SLOT_FLAG_COMPRESSED) != 0
    }

    pub fn encode(&self, out: &mut [u8]) {
        assert!(out.len() >= JOURNAL_ENTRY_BYTES);
        out[0..8].copy_from_slice(&self.page_id.to_le_bytes());
        out[8..16].copy_from_slice(&self.generation.to_le_bytes());
        out[16..20].copy_from_slice(&self.payload_len.to_le_bytes());
        out[20..24].copy_from_slice(&self.payload_crc32.to_le_bytes());
        out[24..26].copy_from_slice(&self.flags.to_le_bytes());
        out[26..28].copy_from_slice(&self.codec_id.to_le_bytes());
        let crc = crc32c(&out[0..28]);
        out[28..32].copy_from_slice(&crc.to_le_bytes());
    }

    pub fn decode(raw: &[u8]) -> Option<Self> {
        if raw.len() < JOURNAL_ENTRY_BYTES {
            return None;
        }
        // An all-zero record indicates an uninitialized slot rather than corruption.
        if raw[..JOURNAL_ENTRY_BYTES].iter().all(|&b| b == 0) {
            return Some(Self::empty());
        }
        let stored_crc = u32::from_le_bytes(raw[28..32].try_into().ok()?);
        if crc32c(&raw[0..28]) != stored_crc {
            return None;
        }
        Some(Self {
            page_id: u64::from_le_bytes(raw[0..8].try_into().ok()?),
            generation: u64::from_le_bytes(raw[8..16].try_into().ok()?),
            payload_len: u32::from_le_bytes(raw[16..20].try_into().ok()?),
            payload_crc32: u32::from_le_bytes(raw[20..24].try_into().ok()?),
            flags: u16::from_le_bytes(raw[24..26].try_into().ok()?),
            codec_id: u16::from_le_bytes(raw[26..28].try_into().ok()?),
        })
    }
}
