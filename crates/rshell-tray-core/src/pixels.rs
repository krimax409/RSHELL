use std::{
    borrow::Cow,
    sync::{Arc, Weak},
};

const LARGE_RAW_BYTES: usize = 64 * 1024;

/// Lossless storage for the original tray raster. Device sizes are not known to the
/// SNI thread, and scaling an already resized image would change its pixels.
#[derive(Debug, PartialEq, Eq)]
pub struct TrayPixels {
    width: u32,
    height: u32,
    storage: TrayPixelStorage,
}

#[derive(Debug, PartialEq, Eq)]
enum TrayPixelStorage {
    Raw(Vec<u8>),
    Qoi(Box<[u8]>),
}

impl TrayPixels {
    pub fn new(width: u32, height: u32, bgra: Vec<u8>) -> Self {
        // Leave small icons free of codec overhead. Only retain compressed bytes when
        // there is a substantial saving, and discard the encoder's spare capacity.
        let compressed = (bgra.len() >= LARGE_RAW_BYTES)
            .then(|| qoi::encode_to_vec(&bgra, width, height).ok())
            .flatten()
            .filter(|data| data.len() <= bgra.len() / 2);
        let storage = match compressed {
            Some(data) => TrayPixelStorage::Qoi(data.into_boxed_slice()),
            None => TrayPixelStorage::Raw(bgra),
        };
        Self {
            width,
            height,
            storage,
        }
    }

    pub(crate) fn is_large_raw(&self) -> bool {
        matches!(&self.storage, TrayPixelStorage::Raw(bytes) if bytes.len() >= LARGE_RAW_BYTES)
    }

    pub(crate) fn reuse_large_raw(
        old: &Weak<Self>,
        width: u32,
        height: u32,
        bytes: &[u8],
    ) -> Option<Arc<Self>> {
        let old = old.upgrade()?;
        if old.dimensions() == (width, height)
            && bytes.len() >= LARGE_RAW_BYTES
            && matches!(&old.storage, TrayPixelStorage::Raw(raw) if raw == bytes)
        {
            Some(old)
        } else {
            None
        }
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Straight-alpha BGRA at the original size, borrowed for raw small icons.
    pub fn bgra(&self) -> Result<Cow<'_, [u8]>, qoi::Error> {
        match &self.storage {
            TrayPixelStorage::Raw(bytes) => Ok(Cow::Borrowed(bytes.as_slice())),
            // The lossless encoder preserves all four BGRA bytes unchanged.
            TrayPixelStorage::Qoi(bytes) => {
                qoi::decode_to_vec(bytes).map(|(_, pixels)| Cow::Owned(pixels))
            }
        }
    }

    /// Retained image payload, excluding this value and its Arc bookkeeping.
    pub fn stored_bytes(&self) -> usize {
        match &self.storage {
            TrayPixelStorage::Raw(bytes) => bytes.capacity(),
            TrayPixelStorage::Qoi(bytes) => bytes.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_large_raw_reuses_pointer_only_while_owner_holds_it() {
        let mut rng = 43u32;
        let mut pixels: Vec<u8> = (0..256 * 256)
            .flat_map(|_| {
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                rng.to_le_bytes()
            })
            .collect();
        let old = Arc::new(TrayPixels::new(256, 256, pixels.clone()));
        assert!(old.is_large_raw());
        let weak = Arc::downgrade(&old);
        assert_eq!(Arc::strong_count(&old), 1);
        let same = TrayPixels::reuse_large_raw(&weak, 256, 256, &pixels).unwrap();
        assert!(Arc::ptr_eq(&old, &same));
        drop(same);
        assert!(TrayPixels::reuse_large_raw(&weak, 128, 512, &pixels).is_none());
        let final_byte = pixels.last_mut().unwrap();
        *final_byte ^= 1;
        assert!(TrayPixels::reuse_large_raw(&weak, 256, 256, &pixels).is_none());
        *pixels.last_mut().unwrap() ^= 1;
        drop(old);
        assert!(TrayPixels::reuse_large_raw(&weak, 256, 256, &pixels).is_none());
    }

    #[test]
    fn small_and_compressed_are_not_raw_reuse_candidates() {
        for side in [16, 512] {
            let pixels = vec![255; side as usize * side as usize * 4];
            let old = Arc::new(TrayPixels::new(side, side, pixels.clone()));
            assert!(!old.is_large_raw());
            assert!(
                TrayPixels::reuse_large_raw(&Arc::downgrade(&old), side, side, &pixels).is_none()
            );
        }
    }

    #[test]
    fn large_incompressible_tray_sources_stay_raw() {
        let mut state = 0x1234_abcd_u32;
        let source: Vec<u8> = (0..512 * 512 * 4)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state >> 24) as u8
            })
            .collect();
        let pixels = TrayPixels::new(512, 512, source.clone());
        assert_eq!(pixels.storage, TrayPixelStorage::Raw(source));
    }
}
