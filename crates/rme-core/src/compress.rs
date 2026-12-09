//! Fast lossless page compression with zero-page detection and raw fallback.
//!
//! Designed specifically for 4 KiB–64 KiB memory pages:
//! - Mode 0 (`Raw`): untouched page bytes.
//! - Mode 1 (`AllZero`): 4-byte tag representing an entire zero-filled page.
//! - Mode 2 (`FastLz`): lightweight pure-Rust LZ77 token stream (`[literal_len, match_len, offset]`).

/// Codec identifiers recorded in `SlotJournalEntry::codec_id`.
pub const CODEC_RAW: u16 = 0;
pub const CODEC_ALL_ZERO: u16 = 1;
pub const CODEC_FAST_LZ: u16 = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompressionMode {
    /// Store raw uncompressed page bytes (lowest CPU overhead).
    None,
    /// Compress cold pages before NVMe write when savings meet threshold.
    #[default]
    FastLz,
}

/// Output of `compress_page`.
pub struct CompressedPage {
    pub codec_id: u16,
    pub data: Vec<u8>,
}

/// Attempts to compress `page`. Returns `CODEC_RAW` when `mode == None` or when compression
/// fails to reduce size by at least `min_savings_bytes`.
pub fn compress_page(page: &[u8], mode: CompressionMode, min_savings_bytes: usize) -> CompressedPage {
    if mode == CompressionMode::None || page.is_empty() {
        return CompressedPage {
            codec_id: CODEC_RAW,
            data: page.to_vec(),
        };
    }

    if is_all_zero(page) {
        return CompressedPage {
            codec_id: CODEC_ALL_ZERO,
            data: (page.len() as u32).to_le_bytes().to_vec(),
        };
    }

    // Skip LZ scan when page_size cannot possibly save a full alignment sector.
    if page.len() <= min_savings_bytes {
        return CompressedPage {
            codec_id: CODEC_RAW,
            data: page.to_vec(),
        };
    }

    let lz = lz_compress(page);
    if lz.len() + min_savings_bytes <= page.len() {
        CompressedPage {
            codec_id: CODEC_FAST_LZ,
            data: lz,
        }
    } else {
        CompressedPage {
            codec_id: CODEC_RAW,
            data: page.to_vec(),
        }
    }
}

/// Restores a page of `expected_len` bytes from `payload` and `codec_id`.
pub fn decompress_page(payload: &[u8], codec_id: u16, expected_len: usize) -> Result<Vec<u8>, &'static str> {
    match codec_id {
        CODEC_RAW => {
            if payload.len() != expected_len {
                return Err("raw page length mismatch");
            }
            Ok(payload.to_vec())
        }
        CODEC_ALL_ZERO => {
            if payload.len() < 4 {
                return Err("truncated all-zero page header");
            }
            let declared = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
            if declared != expected_len {
                return Err("all-zero page length mismatch");
            }
            Ok(vec![0u8; expected_len])
        }
        CODEC_FAST_LZ => lz_decompress(payload, expected_len),
        _ => Err("unknown compression codec id"),
    }
}

#[inline]
fn is_all_zero(data: &[u8]) -> bool {
    let (prefix, middle, suffix) = unsafe { data.align_to::<u64>() };
    prefix.iter().all(|&b| b == 0)
        && middle.iter().all(|&w| w == 0)
        && suffix.iter().all(|&b| b == 0)
}

const HASH_BITS: usize = 12;
const HASH_SIZE: usize = 1 << HASH_BITS;
const MIN_MATCH: usize = 4;
const MAX_OFFSET: usize = 65_535;

#[inline]
fn hash4(src: &[u8], pos: usize) -> usize {
    let v = u32::from_le_bytes([src[pos], src[pos + 1], src[pos + 2], src[pos + 3]]);
    ((v.wrapping_mul(2_654_435_761)) >> (32 - HASH_BITS)) as usize
}

/// Compact byte-oriented LZ77 compressor.
/// Token header byte `tag`:
/// - `0x00..=0x7F`: `(tag + 1)` literal bytes follow (`1..=128`).
/// - `0x80..=0xFF`: match of length `((tag & 0x7F) + 4)` (`4..=131`), followed by u16 LE back-offset (`1..=65535`).
fn lz_compress(src: &[u8]) -> Vec<u8> {
    let n = src.len();
    let mut out = Vec::with_capacity(n / 2);
    let mut table = [usize::MAX; HASH_SIZE];
    let mut pos = 0usize;
    let mut lit_start = 0usize;

    while pos + MIN_MATCH <= n {
        let h = hash4(src, pos);
        let cand = table[h];
        table[h] = pos;

        if cand < pos && (pos - cand) <= MAX_OFFSET && src[cand..cand + 4] == src[pos..pos + 4] {
            // Flush pending literals before emitting match token.
            flush_literals(&src[lit_start..pos], &mut out);

            let mut mlen = MIN_MATCH;
            let max_len = (n - pos).min(131);
            while mlen < max_len && src[cand + mlen] == src[pos + mlen] {
                mlen += 1;
            }
            let offset = (pos - cand) as u16;
            out.push(0x80 | ((mlen - MIN_MATCH) as u8));
            out.extend_from_slice(&offset.to_le_bytes());

            pos += mlen;
            lit_start = pos;
        } else {
            pos += 1;
        }
    }

    flush_literals(&src[lit_start..n], &mut out);
    out
}

fn flush_literals(mut lits: &[u8], out: &mut Vec<u8>) {
    while !lits.is_empty() {
        let chunk = lits.len().min(128);
        out.push((chunk - 1) as u8);
        out.extend_from_slice(&lits[..chunk]);
        lits = &lits[chunk..];
    }
}

fn lz_decompress(src: &[u8], expected_len: usize) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::with_capacity(expected_len);
    let mut i = 0usize;
    while i < src.len() {
        let tag = src[i];
        i += 1;
        if (tag & 0x80) == 0 {
            let count = (tag as usize) + 1;
            if i + count > src.len() || out.len() + count > expected_len {
                return Err("corrupt literal run in FastLz stream");
            }
            out.extend_from_slice(&src[i..i + count]);
            i += count;
        } else {
            if i + 2 > src.len() {
                return Err("truncated match offset in FastLz stream");
            }
            let mlen = ((tag & 0x7F) as usize) + MIN_MATCH;
            let offset = u16::from_le_bytes([src[i], src[i + 1]]) as usize;
            i += 2;
            if offset == 0 || offset > out.len() || out.len() + mlen > expected_len {
                return Err("invalid match offset/length in FastLz stream");
            }
            for _ in 0..mlen {
                let b = out[out.len() - offset];
                out.push(b);
            }
        }
    }
    if out.len() != expected_len {
        return Err("decompressed length mismatch");
    }
    Ok(out)
}
