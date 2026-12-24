use super::{MAX_PIXELS, dimensions, image_type};
use std::{borrow::Cow, io::Cursor, ops::Range};
use zune_jpeg::{
    JpegDecoder,
    zune_core::{colorspace::ColorSpace, options::DecoderOptions},
};

const MAX_SCANS: usize = 32;
const PNG_MEMORY: usize = 80 * 1024 * 1024;

struct Pixels {
    width: usize,
    height: usize,
    channels: usize,
    data: Vec<u8>,
    profile: Option<Vec<u8>>,
}

pub fn too_large(data: &[u8], side: u32) -> bool {
    matches!(image_type(data), Some("image/jpeg" | "image/png"))
        && dimensions(data).is_some_and(|(width, height)| width.max(height) > side)
}

pub fn shrink(data: &[u8], side: u32) -> Option<Vec<u8>> {
    let pixels = match image_type(data)? {
        "image/jpeg" => decode_jpeg(data)?,
        "image/png" => decode_png(data)?,
        _ => return None,
    };
    encode(&scale(&pixels, side as usize)?)
}

fn allowed(width: usize, height: usize) -> bool {
    width > 0 && height > 0 && width as u64 * height as u64 <= MAX_PIXELS
}

fn decode_jpeg(data: &[u8]) -> Option<Pixels> {
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGB)
        .jpeg_set_max_scans(MAX_SCANS);
    let mut decoder = JpegDecoder::new_with_options(Cursor::new(data), options);
    decoder.decode_headers().ok()?;
    let (width, height) = decoder.dimensions()?;
    let source = decoder.input_colorspace()?;
    if !allowed(width, height) || !matches!(source, ColorSpace::YCbCr | ColorSpace::Luma) {
        return None;
    }
    let data = decoder.decode().ok()?;
    let profile = decoder.icc_profile().filter(|_| source != ColorSpace::Luma);
    Some(Pixels {
        width,
        height,
        channels: 3,
        data,
        profile,
    })
}

fn decode_png(data: &[u8]) -> Option<Pixels> {
    let limits = png::Limits { bytes: PNG_MEMORY };
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(data), limits);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    let (width, height) = (info.width as usize, info.height as usize);
    if !allowed(width, height) || info.animation_control.is_some() {
        return None;
    }
    let profile = info.icc_profile.as_deref().map(<[u8]>::to_vec);
    let channels = reader.output_color_type().0.samples();
    let size = width * height * channels;
    if reader.output_buffer_size()? != size {
        return None;
    }
    let mut data = vec![0; size];
    reader.next_frame(&mut data).ok()?;
    Some(Pixels {
        width,
        height,
        channels,
        data,
        profile,
    })
}

struct Share {
    from: Range<usize>,
    weights: Vec<f32>,
}

fn shares(source: usize, target: usize) -> Vec<Share> {
    let step = source as f64 / target as f64;
    (0..target)
        .map(|index| {
            let (start, end) = (index as f64 * step, (index + 1) as f64 * step);
            let from = start as usize..(end.ceil() as usize).min(source);
            let weights = from
                .clone()
                .map(|at| ((end.min((at + 1) as f64) - start.max(at as f64)) / step) as f32)
                .collect();
            Share { from, weights }
        })
        .collect()
}

fn scale(pixels: &Pixels, side: usize) -> Option<Pixels> {
    let longer = pixels.width.max(pixels.height);
    if side == 0 || longer <= side {
        return None;
    }
    let fit = |length: usize| ((length * side + longer / 2) / longer).max(1);
    let (width, height, channels) = (fit(pixels.width), fit(pixels.height), pixels.channels);
    let transparent = matches!(channels, 2 | 4);
    let colors = channels - usize::from(transparent);
    let columns = shares(pixels.width, width);
    let mut data = Vec::with_capacity(width * height * channels);
    let mut sums = vec![0f32; width * channels];
    for rows in shares(pixels.height, height) {
        sums.fill(0.0);
        for (row, down) in rows.from.zip(rows.weights) {
            let line = &pixels.data[row * pixels.width * channels..][..pixels.width * channels];
            for (sum, column) in sums.chunks_exact_mut(channels).zip(&columns) {
                let sources = line[column.from.start * channels..column.from.end * channels]
                    .chunks_exact(channels);
                for (source, across) in sources.zip(&column.weights) {
                    let mut weight = down * across;
                    if transparent {
                        sum[colors] += weight * f32::from(source[colors]);
                        weight *= f32::from(source[colors]) / 255.0;
                    }
                    for (sum, value) in sum[..colors].iter_mut().zip(source) {
                        *sum += weight * f32::from(*value);
                    }
                }
            }
        }
        for sum in sums.chunks_exact(channels) {
            let cover = if transparent {
                sum[colors] / 255.0
            } else {
                1.0
            };
            let color = |value: &f32| match cover {
                0.0 => 0,
                cover => (value / cover).round() as u8,
            };
            data.extend(sum[..colors].iter().map(color));
            if transparent {
                data.push(sum[colors].round() as u8);
            }
        }
    }
    Some(Pixels {
        width,
        height,
        channels,
        data,
        profile: pixels.profile.clone(),
    })
}

fn encode(pixels: &Pixels) -> Option<Vec<u8>> {
    let mut info = png::Info::with_size(pixels.width as u32, pixels.height as u32);
    info.icc_profile = pixels.profile.as_deref().map(Cow::Borrowed);
    info.bit_depth = png::BitDepth::Eight;
    info.color_type = match pixels.channels {
        1 => png::ColorType::Grayscale,
        2 => png::ColorType::GrayscaleAlpha,
        3 => png::ColorType::Rgb,
        _ => png::ColorType::Rgba,
    };
    let mut out = Vec::new();
    let mut writer = png::Encoder::with_info(&mut out, info)
        .ok()?
        .write_header()
        .ok()?;
    writer.write_image_data(&pixels.data).ok()?;
    writer.finish().ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASELINE: &[u8] = include_bytes!("fixtures/baseline.jpg");
    const PROGRESSIVE: &[u8] = include_bytes!("fixtures/progressive.jpg");
    const GRAY: &[u8] = include_bytes!("fixtures/gray.jpg");
    const CMYK: &[u8] = include_bytes!("fixtures/cmyk.jpg");

    fn image(width: usize, height: usize, channels: usize, data: Vec<u8>) -> Pixels {
        Pixels {
            width,
            height,
            channels,
            data,
            profile: None,
        }
    }

    fn near(found: &[u8], wanted: [u8; 3]) -> bool {
        found.iter().zip(wanted).all(|(a, b)| a.abs_diff(b) <= 12)
    }

    #[test]
    fn jpegs_become_small_pngs_with_the_same_colors() {
        for jpeg in [BASELINE, PROGRESSIVE] {
            assert!(too_large(jpeg, 16) && !too_large(jpeg, 64));
            let small = shrink(jpeg, 16).unwrap();
            assert_eq!(dimensions(&small), Some((16, 8)));
            let small = decode_png(&small).unwrap();
            let pixel = |x: usize, y: usize| &small.data[(y * 16 + x) * 3..][..3];
            assert!(near(pixel(2, 1), [200, 30, 30]), "{:?}", pixel(2, 1));
            assert!(near(pixel(13, 1), [30, 170, 40]), "{:?}", pixel(13, 1));
            assert!(near(pixel(2, 6), [40, 60, 200]), "{:?}", pixel(2, 6));
            assert!(near(pixel(13, 6), [230, 210, 60]), "{:?}", pixel(13, 6));
        }
        let gray = decode_png(&shrink(GRAY, 16).unwrap()).unwrap();
        assert!(near(&gray.data[..3], [81; 3]), "{:?}", &gray.data[..3]);
    }

    #[test]
    fn what_cannot_be_decoded_faithfully_is_left_alone() {
        assert!(too_large(CMYK, 16));
        assert_eq!(shrink(CMYK, 16), None);
        assert_eq!(shrink(&BASELINE[..200], 16), None);
        assert_eq!(shrink(b"GIF89a\x40\0\x40\0", 16), None);
        assert_eq!(shrink(BASELINE, 64), None, "already small enough");
        let mut animated = Vec::new();
        let mut encoder = png::Encoder::new(&mut animated, 32, 32);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_animated(2, 0).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[0; 1024]).unwrap();
        writer.write_image_data(&[255; 1024]).unwrap();
        writer.finish().unwrap();
        assert_eq!(shrink(&animated, 16), None);
    }

    #[test]
    fn a_small_file_that_claims_a_huge_picture_is_not_decoded() {
        let mut jpeg = BASELINE.to_vec();
        let frame = jpeg.windows(2).position(|w| w == [0xff, 0xc0]).unwrap();
        jpeg[frame + 5..frame + 9].copy_from_slice(&[0x40, 0, 0x40, 0]);
        assert_eq!(dimensions(&jpeg), Some((0x4000, 0x4000)));
        assert_eq!(shrink(&jpeg, 16), None);
        let flat = encode(&image(32, 32, 1, vec![7; 1024])).unwrap();
        let mut png = flat.clone();
        png[16..24].copy_from_slice(&[0, 0, 0x40, 0, 0, 0, 0x40, 0]);
        assert_eq!(shrink(&png, 16), None);
        assert!(shrink(&flat, 16).is_some());
    }

    #[test]
    fn every_source_pixel_counts_by_its_area() {
        let row = scale(&image(3, 1, 1, vec![0, 90, 240]), 2).unwrap();
        assert_eq!((row.width, row.height), (2, 1));
        assert_eq!(row.data, [30, 190]);
        let clear = image(2, 1, 4, vec![200, 100, 50, 255, 0, 0, 0, 0]);
        assert_eq!(scale(&clear, 1).unwrap().data, [200, 100, 50, 128]);
        let thin = scale(&image(1000, 1, 3, vec![9; 3000]), 10).unwrap();
        assert_eq!((thin.width, thin.height), (10, 1));
        assert!(thin.data.iter().all(|value| *value == 9));
    }

    #[test]
    fn a_color_profile_is_kept() {
        let mut large = image(32, 32, 3, vec![5; 3072]);
        large.profile = Some(b"a profile".to_vec());
        let small = shrink(&encode(&large).unwrap(), 16).unwrap();
        assert_eq!(decode_png(&small).unwrap().profile, large.profile);
    }
}
