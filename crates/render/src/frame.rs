//! Finished pixel-frame representation.

/// A finished RGBA8 frame in row-major device-pixel order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Frame width in device pixels.
    pub width: u32,
    /// Frame height in device pixels.
    pub height: u32,
    /// `width * height * 4` bytes of RGBA8 pixel data.
    pub pixels: Vec<u8>,
}

impl Frame {
    /// Encodes the frame as a PNG file, for offscreen screenshots in tests,
    /// examples, and tools.
    ///
    /// Returns the encoded bytes, or `None` when the frame is empty or its
    /// pixel buffer does not hold exactly `width * height * 4` bytes.
    pub fn encode_png(&self) -> Option<Vec<u8>> {
        let expected = (self.width as usize)
            .checked_mul(self.height as usize)?
            .checked_mul(4)?;
        if self.width == 0 || self.height == 0 || self.pixels.len() != expected {
            log::debug!(
                "cannot encode a {}x{} frame with {} bytes as PNG",
                self.width,
                self.height,
                self.pixels.len()
            );
            return None;
        }
        let mut bytes = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(&mut bytes);
        image::ImageEncoder::write_image(
            encoder,
            &self.pixels,
            self.width,
            self.height,
            image::ExtendedColorType::Rgba8,
        )
        .ok()?;
        Some(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::Frame;

    #[test]
    fn encode_png_round_trips_pixels() {
        let frame = Frame {
            width: 2,
            height: 1,
            pixels: vec![255, 0, 0, 255, 0, 0, 255, 128],
        };
        let bytes = frame.encode_png().expect("png");
        let decoded = image::load_from_memory(&bytes)
            .expect("decode")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 1));
        assert_eq!(decoded.into_raw(), frame.pixels);
    }

    #[test]
    fn encode_png_rejects_mismatched_buffers() {
        let frame = Frame {
            width: 2,
            height: 2,
            pixels: vec![0; 4],
        };
        assert!(frame.encode_png().is_none());
    }
}
