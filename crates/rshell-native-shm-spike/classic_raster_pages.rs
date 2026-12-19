//! Visible-frame scratch is deliberately kept separate from the process heap.
//! A large Vec freed at menu close can leave its pages resident in malloc's
//! arena; this mapping belongs to exactly one raster and is released on drop.

use std::{io, ptr::NonNull};

pub(crate) struct RasterPages {
    start: NonNull<u8>,
    length: usize,
}

impl RasterPages {
    pub(crate) fn zeroed(length: usize) -> io::Result<Self> {
        if length == 0 || length > isize::MAX as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid raster size",
            ));
        }
        // SAFETY: this is a fresh read/write anonymous mapping with no file,
        // fixed address, or other aliases. Linux initializes every byte to zero.
        let address = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if address == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let Some(start) = NonNull::new(address.cast::<u8>()) else {
            // SAFETY: mmap succeeded above, even if address zero cannot form
            // a Rust slice; discard that exact mapping without touching it.
            unsafe { libc::munmap(address, length) };
            return Err(io::Error::other("mmap returned an unusable raster address"));
        };
        Ok(Self { start, length })
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        // SAFETY: our independently owned, initialized mapping stays live
        // for the borrow. No file, other object, or C code writes to it.
        unsafe { std::slice::from_raw_parts(self.start.as_ptr(), self.length) }
    }

    pub(crate) fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: &mut self uniquely borrows the complete live mapping.
        unsafe { std::slice::from_raw_parts_mut(self.start.as_ptr(), self.length) }
    }
}

impl Drop for RasterPages {
    fn drop(&mut self) {
        // SAFETY: sole owner, called once, after all returned slice borrows.
        unsafe { libc::munmap(self.start.as_ptr().cast(), self.length) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_mapping_is_zeroed_and_only_live_borrows_write_it() -> io::Result<()> {
        let n = 640 * 720 * 4;
        let mut raster = RasterPages::zeroed(n)?;
        assert_eq!(raster.bytes().len(), n);
        assert!(raster.bytes().iter().all(|b| *b == 0));
        for b in raster.bytes_mut().iter_mut().step_by(4096) {
            *b = 77;
        }
        assert_eq!(raster.bytes()[4096], 77);
        drop(raster);
        let fresh = RasterPages::zeroed(n)?;
        assert!(fresh.bytes().iter().all(|b| *b == 0));
        Ok(())
    }

    #[test]
    fn reject_invalid_lengths_before_mapping() {
        assert!(RasterPages::zeroed(0).is_err());
        assert!(RasterPages::zeroed(usize::MAX).is_err());
    }
}
