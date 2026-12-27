//! How the terminal looks: a theme, and a choice for people who see colours differently. The web app has the
//! same names. Kept in `terminal.json` in the state folder, for this computer only.
//!
//! No colour carries a meaning alone: steps have signs, changed lines + and -, modes their names. The
//! tests hold all colours to a contrast, and those that must not be mixed up to a distance as they are
//! seen with each kind of colour blindness.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::tui::text::{bold, colored, plain, span, Color, Line, Style, Theme};
use crate::Common;

/// A theme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeName {
    /// Light or dark, as the terminal is
    #[default]
    Auto,
    /// For a light background
    Light,
    /// For a dark background
    Dark,
    /// Stronger colours on a light background
    LightHighContrast,
    /// Stronger colours on a dark background
    DarkHighContrast,
}

/// What the colours have to work for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum ColorVision {
    /// The usual colours
    #[default]
    Default,
    /// Without red against green (protanopia, deuteranopia): blue and orange
    RedGreen,
    /// Without blue against yellow (tritanopia): teal and red
    BlueYellow,
    /// Without any colour
    Monochrome,
}

/// Both choices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub theme: ThemeName,
    pub color_vision: ColorVision,
}

/// A choice as it is written.
pub fn name(v: impl ValueEnum) -> String {
    v.to_possible_value().map(|p| p.get_name().to_string()).unwrap_or_default()
}

/// What a choice is, in a few words.
pub fn help(v: impl ValueEnum) -> String {
    v.to_possible_value().and_then(|p| p.get_help().map(|h| h.to_string())).unwrap_or_default()
}

pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("terminal.json")
}

/// Where the choice is kept.
pub fn folder(common: &Common) -> PathBuf {
    common.data_dir.clone().unwrap_or_else(|| stewpot_core::EngineConfig::from_home().data_dir)
}

impl Look {
    /// What was chosen: `STEWPOT_THEME` and `STEWPOT_COLOR_VISION` first, then the file. What cannot be
    /// read is as if nothing was chosen; colours are no reason to stop.
    pub fn load(data_dir: &Path) -> Look {
        let mut l: Look = std::fs::read(path(data_dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let var = |n: &str| std::env::var(n).unwrap_or_default();
        l.theme = ThemeName::from_str(&var("STEWPOT_THEME"), true).unwrap_or(l.theme);
        l.color_vision = ColorVision::from_str(&var("STEWPOT_COLOR_VISION"), true).unwrap_or(l.color_vision);
        l
    }

    pub fn save(self, data_dir: &Path) -> Result<()> {
        let p = path(data_dir);
        std::fs::create_dir_all(data_dir)?;
        std::fs::write(&p, serde_json::to_string_pretty(&self)? + "\n").with_context(|| p.display().to_string())
    }

    /// The colours: `light` is what the terminal has, for a theme that follows it.
    pub fn theme(self, light: bool) -> Theme {
        let var = |n: &str| std::env::var(n).unwrap_or_default();
        let light = match self.theme {
            ThemeName::Auto => light,
            t => matches!(t, ThemeName::Light | ThemeName::LightHighContrast),
        };
        Theme { color: var("NO_COLOR").is_empty(), truecolor: matches!(var("COLORTERM").as_str(), "truecolor" | "24bit"), light, high: self.high(), vision: self.color_vision }
    }

    fn high(self) -> bool {
        matches!(self.theme, ThemeName::LightHighContrast | ThemeName::DarkHighContrast)
    }
}

/// The colours of a theme in the order of [`Color`], and then of text on a coloured background.
#[rustfmt::skip]
pub fn palette(light: bool, high: bool, vision: ColorVision) -> [u32; 10] {
    use ColorVision::*;
    match (light, high, vision) {
        //                                 ember     herb      red       blue      code      ink       user      added     removed   text
        (false, false, Default)    => [0xFF6B2C, 0x6FBF8B, 0xFF6B6B, 0x7FB2FF, 0xF2C078, 0x17161A, 0x35323A, 0x16381F, 0x4A1C1E, 0xF2F2F2],
        (true,  false, Default)    => [0xC8440A, 0x1F7A45, 0xC02626, 0x1D5FBF, 0x8A4B08, 0xFFFFFF, 0xEDE9E4, 0xDDF4E3, 0xFBE0DF, 0x17161A],
        (false, true,  Default)    => [0xFF9A66, 0x8CE6AC, 0xFF9C9C, 0xA6CBFF, 0xFFD79A, 0x000000, 0x33303A, 0x0A3A18, 0x501014, 0xFFFFFF],
        (true,  true,  Default)    => [0x8A2B00, 0x0B5228, 0x8E0F14, 0x0A3F8C, 0x633200, 0xFFFFFF, 0xE6E1DA, 0xCDF0D6, 0xFFD6D4, 0x000000],
        (false, false, RedGreen)   => [0xEEEECC, 0x5AB4F0, 0xF08A24, 0xC9A6F5, 0xE6D3B0, 0x17161A, 0x35323A, 0x10335A, 0x55300A, 0xF2F2F2],
        (true,  false, RedGreen)   => [0x330011, 0x0060B0, 0xB34700, 0x6A3FB5, 0x5C5346, 0xFFFFFF, 0xEDE9E4, 0xD3E6FB, 0xFFE3C2, 0x17161A],
        (false, true,  RedGreen)   => [0xFFFFDD, 0x7CC8FF, 0xFFA84D, 0xD9BFFF, 0xF0E0C4, 0x000000, 0x33303A, 0x0B3260, 0x5A3000, 0xFFFFFF],
        (true,  true,  RedGreen)   => [0x220011, 0x00427D, 0x853200, 0x4E2A91, 0x463F35, 0xFFFFFF, 0xE6E1DA, 0xC4DEFA, 0xFFDBB0, 0x000000],
        (false, false, BlueYellow) => [0xE8D9D0, 0x35C4B5, 0xFF6680, 0xA9B8C9, 0xE3C9CF, 0x17161A, 0x35323A, 0x0B3B38, 0x54162A, 0xF2F2F2],
        (true,  false, BlueYellow) => [0x4A3A33, 0x00746B, 0xC4123F, 0x44596E, 0x6B4650, 0xFFFFFF, 0xEDE9E4, 0xCDF1EC, 0xFFDCE3, 0x17161A],
        (false, true,  BlueYellow) => [0xF5EAE2, 0x55E0D0, 0xFF96A8, 0xC0CEDD, 0xF0D8DD, 0x000000, 0x33303A, 0x063F3B, 0x5C1029, 0xFFFFFF],
        (true,  true,  BlueYellow) => [0x33271F, 0x004F49, 0x8C0A2B, 0x2E4256, 0x52333C, 0xFFFFFF, 0xE6E1DA, 0xBCEBE5, 0xFFD0DA, 0x000000],
        (false, false, Monochrome) => [0xFFFFFF, 0xD8D8D8, 0xFFFFFF, 0xD8D8D8, 0xC8C8C8, 0x17161A, 0x353535, 0x4A4A4A, 0x262626, 0xF2F2F2],
        (true,  false, Monochrome) => [0x000000, 0x3A3A3A, 0x000000, 0x3A3A3A, 0x4A4A4A, 0xFFFFFF, 0xE8E8E8, 0xD2D2D2, 0xF2F2F2, 0x17161A],
        (false, true,  Monochrome) => [0xFFFFFF, 0xE6E6E6, 0xFFFFFF, 0xE6E6E6, 0xDDDDDD, 0x000000, 0x303030, 0x454545, 0x1C1C1C, 0xFFFFFF],
        (true,  true,  Monochrome) => [0x000000, 0x222222, 0x000000, 0x222222, 0x333333, 0xFFFFFF, 0xE8E8E8, 0xCFCFCF, 0xF4F4F4, 0x000000],
    }
}

/// The nearest of the 240 fixed colours of a terminal with 256.
pub fn nearest(rgb: u32) -> u8 {
    const STEPS: [i64; 6] = [0, 95, 135, 175, 215, 255];
    let parts = |c: u32| [c >> 16 & 255, c >> 8 & 255, c & 255].map(i64::from);
    let far = |a: [i64; 3]| parts(rgb).iter().zip(a).map(|(x, y)| (x - y).pow(2)).sum::<i64>();
    let cube = (0..216usize).map(|i| (16 + i, [STEPS[i / 36], STEPS[i / 6 % 6], STEPS[i % 6]]));
    let greys = (0..24usize).map(|i| (232 + i, [8 + 10 * i as i64; 3]));
    cube.chain(greys).min_by_key(|(_, c)| far(*c)).map_or(0, |(i, _)| i as u8)
}

/// What the colours are used for, to look at.
pub fn sample() -> Vec<Line> {
    let on = |s: &str, bg| span(format!("{s:<34}"), Style { bg: Some(bg), ..Style::default() });
    vec![
        vec![colored("● ", Color::Herb), bold("Run "), plain("cargo test   "), colored("! ", Color::Red), bold("Run "), plain("cargo lint   "), colored("◌ ", Color::Ember), bold("Edit "), plain("src/app.rs")],
        vec![plain("  "), on("12 - let total = price + count;", Color::DelBg)],
        vec![plain("  "), on("12 + let total = price * count;", Color::AddBg)],
        vec![plain("  modes: "), colored("plan", Color::Blue), plain("  "), colored("manual", Color::Herb), plain("  "), colored("auto", Color::Ember), plain("  "), colored("dangerous", Color::Red), plain("   code: "), colored("cart.total()", Color::Code)],
    ]
}

/// `stewpot theme`.
pub fn main(common: &Common, theme: Option<ThemeName>, vision: Option<ColorVision>) -> Result<()> {
    let dir = folder(common);
    let changed = theme.is_some() || vision.is_some();
    let mut l = Look::load(&dir);
    (l.theme, l.color_vision) = (theme.unwrap_or(l.theme), vision.unwrap_or(l.color_vision));
    if changed {
        l.save(&dir)?;
    }
    println!("Theme {}, color vision {}", name(l.theme), name(l.color_vision));
    let mut t = l.theme(crate::tui::is_light_terminal());
    t.color &= std::io::IsTerminal::is_terminal(&std::io::stdout());
    sample().iter().for_each(|s| println!("{}", t.paint(s)));
    if !changed {
        println!("\nThemes: {}", ThemeName::value_variants().iter().map(|v| name(*v)).collect::<Vec<_>>().join(", "));
        println!("Color vision: {}", ColorVision::value_variants().iter().map(|v| name(*v)).collect::<Vec<_>>().join(", "));
        println!("Change it with `stewpot theme dark --color-vision red-green`, or /theme and /vision in a session.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    type Matrix = [[f64; 3]; 3];
    /// Machado, Oliveira and Fernandes 2009, at full strength.
    const PROTANOPIA: Matrix = [[0.152286, 1.052583, -0.204868], [0.114503, 0.786281, 0.099216], [-0.003882, -0.048116, 1.051998]];
    const DEUTERANOPIA: Matrix = [[0.367322, 0.860646, -0.227968], [0.280085, 0.672501, 0.047413], [-0.011820, 0.042940, 0.968881]];
    const TRITANOPIA: Matrix = [[1.255528, -0.076749, -0.178779], [-0.078411, 0.930809, 0.147602], [0.004733, 0.691367, 0.303900]];
    const ALL: Matrix = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

    fn linear(rgb: u32) -> [f64; 3] {
        [rgb >> 16 & 255, rgb >> 8 & 255, rgb & 255].map(|c| f64::from(c) / 255.0).map(|c| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) })
    }

    fn light(rgb: u32) -> f64 {
        let [r, g, b] = linear(rgb);
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    fn contrast(a: u32, b: u32) -> f64 {
        let (a, b) = (light(a), light(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    fn lab(rgb: u32, seen: &Matrix) -> [f64; 3] {
        let c = linear(rgb);
        let [r, g, b] = seen.map(|row| row.iter().zip(c).map(|(m, x)| m * x).sum::<f64>().clamp(0.0, 1.0));
        let f = |t: f64| if t > 0.008856 { t.cbrt() } else { 7.787 * t + 16.0 / 116.0 };
        let (x, y, z) = (f((0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047), f(0.2126 * r + 0.7152 * g + 0.0722 * b), f((0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883));
        [116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z)]
    }

    fn apart(a: u32, b: u32, seen: &Matrix) -> f64 {
        lab(a, seen).iter().zip(lab(b, seen)).map(|(x, y)| (x - y).powi(2)).sum::<f64>().sqrt()
    }

    fn all() -> impl Iterator<Item = (bool, bool, ColorVision)> {
        [false, true].into_iter().flat_map(|l| [false, true].into_iter().flat_map(move |h| ColorVision::value_variants().iter().map(move |v| (l, h, *v))))
    }

    #[test]
    fn all_text_can_be_read() {
        for (light, high, vision) in all() {
            let p = palette(light, high, vision);
            let need = if high { 7.0 } else { 4.5 };
            let grounds: &[u32] = if light { &[0xFFFFFF] } else { &[0x000000, 0x1E1E1E] };
            for c in &p[..5] {
                for g in grounds {
                    assert!(contrast(*c, *g) >= need, "{light} {high} {vision:?}: {c:06x} on {g:06x} has {:.1}", contrast(*c, *g));
                }
            }
            assert!(contrast(p[5], p[0]) >= need, "ink on ember");
            for g in &p[6..9] {
                assert!(contrast(p[9], *g) >= need, "{light} {high} {vision:?}: text on {g:06x}");
            }
        }
    }

    #[test]
    fn what_means_something_else_looks_different() {
        for (light, high, vision) in all() {
            let [ember, herb, red, .., added, removed, _] = palette(light, high, vision);
            let eyes: &[Matrix] = match vision {
                ColorVision::Default => &[ALL],
                ColorVision::RedGreen => &[ALL, PROTANOPIA, DEUTERANOPIA],
                ColorVision::BlueYellow => &[ALL, TRITANOPIA],
                // Only light and dark are left, so signs and weight have to do it.
                ColorVision::Monochrome => continue,
            };
            for e in eyes {
                for (a, b, least) in [(herb, red, 40.0), (ember, herb, 30.0), (ember, red, if vision == ColorVision::Default { 14.0 } else { 30.0 }), (added, removed, 20.0)] {
                    assert!(apart(a, b, e) >= least, "{light} {high} {vision:?}: {a:06x} and {b:06x} are {:.0} apart", apart(a, b, e));
                }
            }
        }
        // The usual colours do not do for everybody, which is what the others are for.
        let usual = palette(false, false, ColorVision::Default);
        assert!(apart(usual[7], usual[8], &DEUTERANOPIA) < 20.0);
    }

    #[test]
    fn a_choice_is_kept_and_a_broken_file_is_no_trouble() {
        let t = tempfile::tempdir().unwrap();
        let l = Look { theme: ThemeName::DarkHighContrast, color_vision: ColorVision::RedGreen };
        l.save(t.path()).unwrap();
        assert_eq!(std::fs::read_to_string(path(t.path())).unwrap(), "{\n  \"theme\": \"dark-high-contrast\",\n  \"color_vision\": \"red-green\"\n}\n");
        assert_eq!(Look::load(t.path()), l);
        std::fs::write(path(t.path()), "{\"theme\": \"pink\"}").unwrap();
        assert_eq!(Look::load(t.path()), Look::default());
        // A theme that says which it is does not follow the terminal.
        assert!(!l.theme(true).light && Look::default().theme(true).light);
    }

    #[test]
    fn colours_of_a_simple_terminal() {
        assert_eq!([0xFFFFFF, 0x000000, 0xFF0000, 0x808080].map(nearest), [231, 16, 196, 244]);
    }
}
