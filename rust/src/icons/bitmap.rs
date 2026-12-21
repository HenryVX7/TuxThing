pub const MAX_SIDE: u32 = 256;
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];

pub fn is_png(data: &[u8]) -> bool {
    data.starts_with(&PNG_SIGNATURE)
}

pub fn mask_stride(width: u32) -> usize {
    width.div_ceil(32) as usize * 4
}

fn fits(width: u32, height: u32) -> bool {
    (1..=MAX_SIDE).contains(&width) && (1..=MAX_SIDE).contains(&height)
}

fn masked(mask: &[u8], stride: usize, width: u32, index: usize) -> bool {
    let (y, x) = (index / width as usize, index % width as usize);
    mask[y * stride + x / 8] & (0x80 >> (x % 8)) != 0
}

pub fn rgba(width: u32, height: u32, bgra: &[u8], mask: Option<&[u8]>) -> Option<Vec<u8>> {
    if !fits(width, height) {
        return None;
    }
    let pixels = width as usize * height as usize;
    let stride = mask_stride(width);
    if bgra.len() != pixels * 4 || mask.is_some_and(|m| m.len() != stride * height as usize) {
        return None;
    }
    let pixels_bgra = bgra.as_chunks::<4>().0;
    let straight = pixels_bgra.iter().any(|p| p[3] != 0);
    let mut out = Vec::with_capacity(pixels * 4);
    for (index, pixel) in pixels_bgra.iter().enumerate() {
        let alpha = match mask {
            _ if straight => pixel[3],
            Some(mask) if masked(mask, stride, width, index) => 0,
            _ => u8::MAX,
        };
        out.extend_from_slice(&[pixel[2], pixel[1], pixel[0], alpha]);
    }
    Some(out)
}

pub fn monochrome(width: u32, double_height: u32, bits: &[u8]) -> Option<(u32, Vec<u8>, &[u8])> {
    let height = double_height / 2;
    let stride = mask_stride(width);
    if !double_height.is_multiple_of(2)
        || !fits(width, height)
        || bits.len() != stride * height as usize * 2
    {
        return None;
    }
    let (and, xor) = bits.split_at(stride * height as usize);
    let pixels = width as usize * height as usize;
    let mut bgra = Vec::with_capacity(pixels * 4);
    for index in 0..pixels {
        let shade = if masked(xor, stride, width, index) {
            u8::MAX
        } else {
            0
        };
        bgra.extend_from_slice(&[shade, shade, shade, 0]);
    }
    Some((height, bgra, and))
}

#[cfg(any(windows, test))]
pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    if !fits(width, height) || rgba.len() != width as usize * height as usize * 4 {
        return None;
    }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(rgba).ok()?;
    writer.finish().ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(data: &[u8]) -> (u32, u32, Vec<u8>) {
        let mut reader = png::Decoder::new(std::io::Cursor::new(data))
            .read_info()
            .unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgba);
        pixels.truncate(info.buffer_size());
        (info.width, info.height, pixels)
    }

    #[test]
    fn keeps_straight_alpha_and_swaps_channels() {
        let bgra = [1, 2, 3, 128, 10, 20, 30, 0];
        let mask = [0xC0, 0, 0, 0];
        let out = rgba(2, 1, &bgra, Some(&mask)).unwrap();
        assert_eq!(out, [3, 2, 1, 128, 30, 20, 10, 0]);
    }

    #[test]
    fn takes_alpha_from_the_mask_when_the_colour_has_none() {
        let bgra = [9, 8, 7, 0, 9, 8, 7, 0, 9, 8, 7, 0, 9, 8, 7, 0];
        let mask = [0b0100_0000, 0, 0, 0, 0b1000_0000, 0, 0, 0];
        let out = rgba(2, 2, &bgra, Some(&mask)).unwrap();
        let alphas: Vec<u8> = out.as_chunks::<4>().0.iter().map(|p| p[3]).collect();
        assert_eq!(alphas, [255, 0, 0, 255]);
        assert_eq!(&out[..3], [7, 8, 9]);
    }

    #[test]
    fn mask_rows_are_padded_to_four_bytes() {
        let width = 33;
        let stride = mask_stride(width);
        assert_eq!(stride, 8);
        let mut mask = vec![0; stride * 2];
        mask[stride + 4] = 0x80;
        let bgra = vec![0; width as usize * 2 * 4];
        let out = rgba(width, 2, &bgra, Some(&mask)).unwrap();
        let transparent: Vec<usize> = out
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, p)| p[3] == 0)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(transparent, [width as usize + 32]);
    }

    #[test]
    fn without_alpha_or_mask_every_pixel_is_opaque() {
        let out = rgba(1, 1, &[5, 6, 7, 0], None).unwrap();
        assert_eq!(out, [7, 6, 5, 255]);
    }

    #[test]
    fn rejects_mismatched_or_oversized_bitmaps() {
        assert_eq!(rgba(2, 1, &[0; 4], None), None);
        assert_eq!(rgba(1, 1, &[0; 4], Some(&[0; 3])), None);
        assert_eq!(rgba(0, 1, &[], None), None);
        let side = MAX_SIDE + 1;
        assert_eq!(rgba(side, 1, &vec![0; side as usize * 4], None), None);
        assert_eq!(encode_png(2, 2, &[0; 4]), None);
    }

    #[test]
    fn splits_monochrome_icons_into_mask_and_colour() {
        let and = [0b0100_0000, 0, 0, 0];
        let xor = [0b1000_0000, 0, 0, 0];
        let bits = [and, xor].concat();
        let (height, bgra, mask) = monochrome(2, 2, &bits).unwrap();
        assert_eq!(height, 1);
        let out = rgba(2, height, &bgra, Some(mask)).unwrap();
        assert_eq!(out, [255, 255, 255, 255, 0, 0, 0, 0]);
        assert!(monochrome(2, 3, &[0; 12]).is_none());
    }

    #[test]
    fn encodes_a_png_that_decodes_to_the_same_pixels() {
        let bgra: Vec<u8> = (0..=u8::MAX).collect();
        let pixels = rgba(8, 8, &bgra, None).unwrap();
        let data = encode_png(8, 8, &pixels).unwrap();
        assert!(is_png(&data));
        assert_eq!(decode(&data), (8, 8, pixels));
        assert!(!is_png(b"GIF89a"));
    }
}
