use crate::art;
use crate::icons::{aumid, bitmap};
use bytes::Bytes;
use std::io::Cursor;
use std::ops::{Range, RangeInclusive};

const SIDE: usize = 300;
const COVER_ROWS: Range<usize> = 0..234;
const COVER_LEFT: RangeInclusive<usize> = 30..=36;
const COVER_RIGHT: RangeInclusive<usize> = 263..=269;
const LOGO_ROWS: Range<usize> = 247..300;
const LOGO_COLUMNS: RangeInclusive<usize> = 54..=245;

pub fn clean_cover(source: &str, data: Bytes) -> Bytes {
    if aumid::known_name(source) != Some("Spotify") {
        return data;
    }
    without_banner(&data).map_or(data, Bytes::from)
}

fn without_banner(data: &[u8]) -> Option<Vec<u8>> {
    if art::image_type(data) != Some("image/png")
        || art::dimensions(data) != Some((SIDE as u32, SIDE as u32))
    {
        return None;
    }
    let pixels = decode(data)?;
    let (columns, rows) = cover(&pixels)?;
    let cropped: Vec<u8> = rows
        .clone()
        .flat_map(|y| &pixels[y * SIDE + columns.start..y * SIDE + columns.end])
        .flatten()
        .copied()
        .collect();
    bitmap::encode_png(columns.len() as u32, rows.len() as u32, &cropped)
}

fn decode(data: &[u8]) -> Option<Vec<[u8; 4]>> {
    let mut reader = png::Decoder::new(Cursor::new(data)).read_info().ok()?;
    if reader.output_color_type() != (png::ColorType::Rgba, png::BitDepth::Eight) {
        return None;
    }
    let mut raw = vec![0; SIDE * SIDE * 4];
    if reader.output_buffer_size()? != raw.len() {
        return None;
    }
    reader.next_frame(&mut raw).ok()?;
    Some(raw.as_chunks::<4>().0.to_vec())
}

fn cover(pixels: &[[u8; 4]]) -> Option<(Range<usize>, Range<usize>)> {
    let row = |y: usize| &pixels[y * SIDE..(y + 1) * SIDE];
    let (left, right) = visible_columns(&pixels[..COVER_ROWS.end * SIDE])?;
    let columns = left + 1..right + 1;
    let rows = COVER_ROWS.start + 1..COVER_ROWS.end;
    let logo = &pixels[LOGO_ROWS.start * SIDE..LOGO_ROWS.end * SIDE];
    let matches = COVER_LEFT.contains(&left)
        && COVER_RIGHT.contains(&right)
        && rows
            .clone()
            .all(|y| row(y)[columns.clone()].iter().all(|p| p[3] == u8::MAX))
        && (COVER_ROWS.end..LOGO_ROWS.start).all(|y| row(y).iter().all(|p| p[3] == 0))
        && visible_columns(logo) == Some((*LOGO_COLUMNS.start(), *LOGO_COLUMNS.end()))
        && logo
            .iter()
            .all(|p| p[3] != u8::MAX || p[..3] == [u8::MAX; 3]);
    matches.then_some((columns, rows))
}

fn visible_columns(rows: &[[u8; 4]]) -> Option<(usize, usize)> {
    let visible = || {
        (0..rows.len())
            .filter(|i| rows[*i][3] != 0)
            .map(|i| i % SIDE)
    };
    Some((visible().min()?, visible().max()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESKTOP: &str = "Spotify.exe";
    const STORE: &str = "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify";
    const CLEAR: [u8; 4] = [0; 4];

    fn shade(x: usize, y: usize) -> [u8; 4] {
        [x as u8, y as u8, (x + y) as u8, 255]
    }

    fn png(side: usize, pixels: &[[u8; 4]]) -> Bytes {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, side as u32, side as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(pixels.as_flattened()).unwrap();
        writer.finish().unwrap();
        out.into()
    }

    fn banner(left: usize) -> Vec<[u8; 4]> {
        let mut pixels = vec![CLEAR; SIDE * SIDE];
        for y in COVER_ROWS {
            for x in left..=266 {
                pixels[y * SIDE + x] = shade(x, y);
                if x == left || y == 0 {
                    pixels[y * SIDE + x][3] = 173;
                }
            }
        }
        for y in LOGO_ROWS {
            for x in LOGO_COLUMNS.step_by(3).chain([*LOGO_COLUMNS.end()]) {
                pixels[y * SIDE + x] = [255; 4];
            }
        }
        pixels
    }

    fn untouched(source: &str, data: Bytes) {
        assert_eq!(clean_cover(source, data.clone()), data);
    }

    #[test]
    fn banner_layout_is_cropped_to_the_cover() {
        let known_folder = r"{F1B32785-6FBA-4FCF-9D55-7B8E7F157091}\Spotify\Spotify.exe";
        for source in [DESKTOP, STORE, known_folder] {
            for left in [32, 33] {
                let cropped = clean_cover(source, png(SIDE, &banner(left)));
                let width = 266 - left;
                assert_eq!(art::dimensions(&cropped), Some((width as u32, 233)));
                let mut reader = png::Decoder::new(Cursor::new(&cropped[..]))
                    .read_info()
                    .unwrap();
                let mut raw = vec![0; reader.output_buffer_size().unwrap()];
                reader.next_frame(&mut raw).unwrap();
                let expected: Vec<_> = (1..234)
                    .flat_map(|y| (left + 1..=266).map(move |x| shade(x, y)))
                    .collect();
                assert_eq!(raw, expected.as_flattened());
            }
        }
    }

    #[test]
    fn ordinary_covers_are_untouched() {
        let full: Vec<_> = (0..SIDE * SIDE)
            .map(|i| shade(i % SIDE, i / SIDE))
            .collect();
        untouched(DESKTOP, png(SIDE, &full));
        for solid in [CLEAR, [0, 0, 0, 255], [255; 4]] {
            untouched(DESKTOP, png(SIDE, &vec![solid; SIDE * SIDE]));
        }
    }

    #[test]
    fn near_misses_of_the_layout_are_untouched() {
        let at = |x: usize, y: usize| y * SIDE + x;
        for (index, pixel) in [
            (at(10, 100), [1, 2, 3, 255]),
            (at(290, 100), [1, 2, 3, 255]),
            (at(150, 100), CLEAR),
            (at(150, 240), [255; 4]),
            (at(20, 270), [255; 4]),
            (at(54, 270), [0, 0, 0, 255]),
        ] {
            let mut pixels = banner(33);
            pixels[index] = pixel;
            untouched(DESKTOP, png(SIDE, &pixels));
        }
        let mut no_logo = banner(33);
        no_logo[LOGO_ROWS.start * SIDE..].fill(CLEAR);
        untouched(DESKTOP, png(SIDE, &no_logo));
    }

    #[test]
    fn other_sizes_are_untouched() {
        for side in [1, 299, 301, 640] {
            untouched(DESKTOP, png(side, &vec![[9, 9, 9, 255]; side * side]));
        }
        let mut huge = png(SIDE, &banner(33)).to_vec();
        huge[16..24].copy_from_slice(&[0x7f, 255, 255, 255, 0x7f, 255, 255, 255]);
        untouched(DESKTOP, huge.into());
    }

    #[test]
    fn broken_data_is_returned_as_it_was() {
        let good = png(SIDE, &banner(33));
        for end in [0, 8, 24, 33, 60, good.len() / 2] {
            untouched(DESKTOP, good.slice(..end));
        }
        let mut damaged = good.to_vec();
        let middle = damaged.len() / 2;
        damaged[middle] ^= 0xff;
        untouched(DESKTOP, damaged.into());
        untouched(DESKTOP, Bytes::from_static(b"\xff\xd8\xff\xe0 no jpeg"));
        untouched(DESKTOP, Bytes::from_static(b"no image"));
    }

    #[test]
    fn other_players_are_untouched() {
        let data = png(SIDE, &banner(33));
        for source in ["msedge.exe", "Chrome", "308046B0AF4A39CB", "unknown", ""] {
            untouched(source, data.clone());
        }
    }
}
