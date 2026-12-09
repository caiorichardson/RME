//! Page-aligned heap buffer required for Windows `FILE_FLAG_NO_BUFFERING` I/O
//! and deterministic page frame management.

use std::alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error};
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;

/// Default NVMe physical/logical sector alignment on Windows 11 NTFS.
pub const SECTOR_ALIGNMENT: usize = 4096;

/// Heap-allocated buffer guaranteed to be aligned to at least `alignment` bytes
/// (always a power of two >= `SECTOR_ALIGNMENT`) and zeroed on drop.
pub struct AlignedBuffer {
    ptr: NonNull<u8>,
    len: usize,
    layout: Layout,
}

// SAFETY: `AlignedBuffer` exclusively owns its heap allocation and has no thread-affine state.
unsafe impl Send for AlignedBuffer {}
// SAFETY: Shared references only allow `&[u8]` reads; mutations require `&mut self`.
unsafe impl Sync for AlignedBuffer {}

impl AlignedBuffer {
    /// Allocates a zero-initialized buffer of `len` bytes aligned to `alignment`.
    ///
    /// # Panics
    /// Panics if `len == 0`, `alignment` is not a power of two, or `len` is not a multiple of `alignment`.
    pub fn new_zeroed(len: usize, alignment: usize) -> Self {
        assert!(len > 0, "AlignedBuffer length must be non-zero");
        assert!(alignment.is_power_of_two(), "alignment must be a power of two");
        assert!(
            len.is_multiple_of(alignment),
            "AlignedBuffer length ({len}) must be a multiple of alignment ({alignment})"
        );
        let align = alignment.max(SECTOR_ALIGNMENT);
        let layout = Layout::from_size_align(len, align).expect("valid aligned buffer layout");
        // SAFETY: `layout` has non-zero size and power-of-two alignment.
        let raw = unsafe { alloc_zeroed(layout) };
        let Some(ptr) = NonNull::new(raw) else {
            handle_alloc_error(layout);
        };
        Self { ptr, len, layout }
    }

    /// Creates a page-aligned copy of `data`, padding trailing bytes up to `padded_len` with zeros.
    pub fn from_slice_padded(data: &[u8], padded_len: usize, alignment: usize) -> Self {
        assert!(data.len() <= padded_len, "data exceeds padded_len");
        let mut buf = Self::new_zeroed(padded_len, alignment);
        buf.as_mut_slice()[..data.len()].copy_from_slice(data);
        buf
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `ptr` points to `len` initialized bytes for the lifetime of `self`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `&mut self` guarantees exclusive access to the `len`-byte allocation.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Clone for AlignedBuffer {
    fn clone(&self) -> Self {
        let mut copy = Self::new_zeroed(self.len, self.layout.align());
        copy.as_mut_slice().copy_from_slice(self.as_slice());
        copy
    }
}

impl Deref for AlignedBuffer {
    type Target = [u8];
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl DerefMut for AlignedBuffer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.as_mut_slice()
    }
}

impl Drop for AlignedBuffer {
    fn drop(&mut self) {
        // Scrub frame contents before freeing so sensitive page data is not left on the heap.
        for byte in self.as_mut_slice() {
            // SAFETY: `byte` is a valid, aligned mutable reference inside our owned allocation.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        // SAFETY: `self.ptr` was allocated with `self.layout` using the global allocator.
        unsafe { dealloc(self.ptr.as_ptr(), self.layout) };
    }
}
