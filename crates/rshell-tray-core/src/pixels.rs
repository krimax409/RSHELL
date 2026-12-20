use std::{
    borrow::Cow,
    io::{self, Write},
};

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

// qoi::encode_to_vec initializes the codec's worst-case output length,
// even for a flat color. Never allocate bytes beyond our retention limit;
// a stream that would not be retained can stop as soon as it crosses it.
struct LimitedQoi {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for LimitedQoi {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let need = self
            .bytes
            .len()
            .checked_add(data.len())
            .filter(|&n| n <= self.limit)
            .ok_or_else(|| io::Error::other("QOI exceeds retention limit"))?;
        if need > self.bytes.capacity() {
            let capacity = need
                .max(self.bytes.capacity().saturating_mul(2))
                .min(self.limit);
            self.bytes
                .try_reserve_exact(capacity - self.bytes.len())
                .map_err(io::Error::other)?;
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode_small(bgra: &[u8], width: u32, height: u32) -> Option<Box<[u8]>> {
    let mut dst = LimitedQoi {
        bytes: Vec::new(),
        limit: bgra.len() / 2,
    };
    qoi::Encoder::new(bgra, width, height)
        .ok()?
        .encode_to_stream(&mut dst)
        .ok()?;
    Some(dst.bytes.into_boxed_slice())
}

impl TrayPixels {
    pub fn new(width: u32, height: u32, bgra: Vec<u8>) -> Self {
        // Leave small icons free of codec overhead. Only retain compressed bytes when
        // there is a substantial saving, and discard the encoder's spare capacity.
        let compressed = (bgra.len() >= 64 * 1024)
            .then(|| encode_small(&bgra, width, height))
            .flatten();
        let storage = match compressed {
            Some(data) => TrayPixelStorage::Qoi(data),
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
    fn bounded_stream_keeps_exact_codec_output_and_raw_fallback() {
        for (width, height) in [(16, 16), (256, 256), (512, 512)] {
            let mut rng = 43u32;
            for flat_rows in [0, height / 2, height - 1, height] {
                let source: Vec<u8> = (0..width * height)
                    .flat_map(|i| {
                        if i / width < flat_rows {
                            return [37, 112, 78, 159];
                        }
                        rng ^= rng << 13;
                        rng ^= rng >> 17;
                        rng ^= rng << 5;
                        rng.to_le_bytes()
                    })
                    .collect();
                let original = qoi::encode_to_vec(&source, width, height).unwrap();
                let actual = TrayPixels::new(width, height, source.clone());
                let keep_qoi = source.len() >= 64 * 1024 && original.len() <= source.len() / 2;
                match (&actual.storage, keep_qoi) {
                    (TrayPixelStorage::Qoi(buf), true) => assert_eq!(&**buf, original),
                    (TrayPixelStorage::Raw(buf), false) => assert_eq!(buf, &source),
                    _ => panic!("changed compression/retention policy"),
                }
                assert_eq!(&*actual.bgra().unwrap(), source);
            }
        }
    }

    #[test]
    fn capped_writer_never_accepts_an_over_limit_write() {
        let mut writer = LimitedQoi {
            bytes: Vec::new(),
            limit: 9,
        };
        writer.write_all(&[1; 8]).unwrap();
        assert!(writer.write_all(&[2; 2]).is_err());
        assert_eq!(writer.bytes, [1; 8]);
        writer.write_all(&[3]).unwrap();
        assert_eq!(writer.bytes.capacity(), 9);
        assert!(writer.write_all(&[4]).is_err());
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
