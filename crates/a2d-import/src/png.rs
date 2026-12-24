//! PNG encoding shared by the importers that hand a package its texture pages.

use a2d_core::DecodeError;

/// Encodes decoded pixels as a PNG.
pub(crate) fn encode_png(width: u32, height: u32, rgba: &[u8], label: &str) -> Result<Vec<u8>, DecodeError> {
    let expected = width as usize * height as usize * 4;
    if rgba.len() != expected {
        return Err(DecodeError::corrupt(format!(
            "texture {label} is {width}x{height} but carries {} bytes, not {expected}",
            rgba.len()
        )));
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| DecodeError::corrupt(format!("could not start PNG for {label}: {e}")))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| DecodeError::corrupt(format!("could not encode PNG for {label}: {e}")))?;
    }
    Ok(out)
}

/// The size of a PNG the viewer can decode, proven by decoding it; a package
/// stores the bytes unchanged. The bytes are untrusted, so the size is capped
/// before anything is allocated for it.
pub(crate) fn check_png(bytes: &[u8]) -> Result<(u32, u32), String> {
    const LARGEST: u32 = 16384;
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().map_err(|e| format!("not a readable PNG: {e}"))?;
    let (width, height) = (reader.info().width, reader.info().height);
    if width > LARGEST || height > LARGEST {
        return Err(format!("it is {width}x{height}, above the {LARGEST} limit"));
    }
    let size = reader.output_buffer_size().ok_or("its decoded size overflows")?;
    reader.next_frame(&mut vec![0; size]).map_err(|e| format!("not a readable PNG: {e}"))?;
    Ok((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_buffer_of_the_wrong_length_is_refused_and_a_right_one_encodes() {
        assert!(encode_png(2, 2, &[0; 15], "t").is_err());
        let bytes = encode_png(1, 1, &[1, 2, 3, 4], "t").expect("encodes");
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn a_page_above_the_size_limit_is_refused() {
        let png = |w, h| encode_png(w, h, &vec![0; w as usize * h as usize * 4], "t").expect("encodes");
        assert_eq!(check_png(&png(16384, 1)), Ok((16384, 1)));
        assert!(check_png(&png(16385, 1)).unwrap_err().contains("limit"));
        assert!(check_png(&png(1, 16385)).unwrap_err().contains("limit"));
    }
}
