use std::borrow::Cow;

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
        let compressed = (bgra.len() >= 64 * 1024)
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
