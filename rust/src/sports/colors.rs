pub type Rgb = [u8; 3];

const DARKEST: u8 = 72;
const LIGHTEST: u8 = 215;
const DISTINCT: f64 = 150.0;
const NEUTRAL_LIGHT: Rgb = [0xb3, 0xb3, 0xb3];
const NEUTRAL: Rgb = [0x6b, 0x72, 0x80];

pub fn parse(text: &str) -> Option<Rgb> {
    let text = text.trim().trim_start_matches('#');
    if text.len() != 6 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(text, 16).ok()?;
    let [_, r, g, b] = value.to_be_bytes();
    Some([r, g, b])
}

pub fn hex([r, g, b]: Rgb) -> String {
    format!("{r:02x}{g:02x}{b:02x}")
}

fn too_light(color: Rgb) -> bool {
    color.iter().all(|c| *c >= LIGHTEST)
}

fn usable(color: Rgb) -> bool {
    !too_light(color) && color.iter().any(|c| *c >= DARKEST)
}

pub fn distance(a: Rgb, b: Rgb) -> f64 {
    let delta = |i: usize| f64::from(a[i]) - f64::from(b[i]);
    let red = (f64::from(a[0]) + f64::from(b[0])) / 2.0;
    let weighted = (2.0 + red / 256.0) * delta(0).powi(2)
        + 4.0 * delta(1).powi(2)
        + (2.0 + (255.0 - red) / 256.0) * delta(2).powi(2);
    weighted.sqrt()
}

fn tints(color: Option<Rgb>, alternate: Option<Rgb>) -> Vec<Rgb> {
    let given: Vec<Rgb> = color.into_iter().chain(alternate).collect();
    let mut tints: Vec<Rgb> = given.iter().copied().filter(|c| usable(*c)).collect();
    if given.iter().any(|c| too_light(*c)) {
        tints.push(NEUTRAL_LIGHT);
    }
    if tints.is_empty() || given.iter().any(|c| !usable(*c) && !too_light(*c)) {
        tints.push(NEUTRAL);
    }
    tints
}

pub type TeamColors = (Option<Rgb>, Option<Rgb>);

pub fn pair(away: TeamColors, home: TeamColors) -> (Rgb, Rgb) {
    let away = tints(away.0, away.1);
    let home = tints(home.0, home.1);
    let mut choices = Vec::new();
    for (h, home) in home.iter().enumerate() {
        for (a, away) in away.iter().enumerate() {
            choices.push((a + 2 * h, *away, *home));
        }
    }
    choices.sort_by_key(|(rank, ..)| *rank);
    let clear = choices
        .iter()
        .find(|(_, away, home)| distance(*away, *home) >= DISTINCT);
    let widest = choices
        .iter()
        .max_by(|a, b| distance(a.1, a.2).total_cmp(&distance(b.1, b.2)));
    clear
        .or(widest)
        .map_or((NEUTRAL, NEUTRAL_LIGHT), |(_, away, home)| (*away, *home))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sports::{League, espn, fixture};

    fn pick(away: [&str; 2], home: [&str; 2]) -> (String, String) {
        let (a, h) = pair(
            (parse(away[0]), parse(away[1])),
            (parse(home[0]), parse(home[1])),
        );
        (hex(a), hex(h))
    }

    #[test]
    fn keeps_primaries_that_differ() {
        assert_eq!(
            pick(["002a5c", "c60c30"], ["e31837", "ffb612"]),
            ("002a5c".into(), "e31837".into())
        );
    }

    #[test]
    fn switches_the_away_team_first_when_primaries_look_alike() {
        assert_eq!(
            pick(["aa0000", "b3995d"], ["e31837", "ffb612"]),
            ("b3995d".into(), "e31837".into())
        );
        assert_eq!(
            pick(["a40227", "ffffff"], ["a71930", "000000"]),
            (hex(NEUTRAL_LIGHT), "a71930".into())
        );
        assert_eq!(
            pick(["aa0000", ""], ["e31837", "ffb612"]),
            ("aa0000".into(), "ffb612".into())
        );
    }

    #[test]
    fn avoids_near_black_and_near_white() {
        assert_eq!(
            pick(["0a2343", "fc4c02"], ["ffffff", "12284c"]),
            ("fc4c02".into(), "12284c".into())
        );
        let (nets, broken) = pick(["000000", "ffffff"], ["zzz", ""]);
        assert_eq!(nets, hex(NEUTRAL_LIGHT));
        assert_eq!(broken, hex(NEUTRAL));
    }

    #[test]
    fn every_pairing_of_awkward_colors_is_usable_and_apart() {
        let mut awkward = [0; 4];
        for league in League::ALL {
            let teams = espn::teams(&fixture(&format!("{}-teams", league.slug()))).unwrap();
            for away in &teams {
                let (color, alternate) = away.colors;
                let (color, alternate) = (color.unwrap(), alternate.unwrap());
                awkward[0] += usize::from(too_light(color));
                awkward[1] += usize::from(!usable(color) && !too_light(color));
                awkward[2] += usize::from(!usable(color) && !usable(alternate));
                for home in teams.iter().filter(|home| home.id != away.id) {
                    let alike = distance(color, home.colors.0.unwrap()) < 60.0;
                    awkward[3] += usize::from(usable(color) && alike);
                    let (a, h) = pair(away.colors, home.colors);
                    assert!(usable(a) && usable(h), "{} {}", away.abbr, home.abbr);
                    assert!(
                        distance(a, h) >= 120.0,
                        "{league:?} {} {} at {} {}: {}",
                        away.abbr,
                        home.abbr,
                        hex(a),
                        hex(h),
                        distance(a, h)
                    );
                }
            }
        }
        assert!(awkward.iter().all(|cases| *cases >= 2), "{awkward:?}");
    }

    #[test]
    fn rejects_malformed_colors() {
        assert_eq!(parse("#0A0b0c"), Some([10, 11, 12]));
        for bad in ["", "12345", "1234567", "+12345", "gggggg", "ééé"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }
}
