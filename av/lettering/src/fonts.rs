//! Fonts, and the letters of one of them at one weight.

use harfrust::{Buffer, ShapeOptions, ShaperFont};
use skrifa::font::Source;
use skrifa::font::name::NameId;
use skrifa::raw::model::glyph::outline::PathElement;
use skrifa::{DrawMemory, Font, GlyphId, ScalerFont};
use std::path::Path;

/// Fonts to choose from. The first one is always there.
pub struct Fonts {
    files: Vec<FontFile>,
}

struct FontFile {
    family: String,
    /// The weight it has when nobody asks for another one; a font can have only this one.
    weight: f32,
    font: Font,
}

/// A font at one weight, with everything measured in parts of the em (up is positive).
#[derive(Clone)]
pub struct Face {
    font: Font,
    units: f32,
}

/// A font as somebody chooses it: a family at one weight.
#[derive(Debug, Clone, PartialEq)]
pub struct Offer {
    pub family: String,
    pub weight: f32,
    /// The place of its file, for [`Fonts::data`].
    pub file: usize,
}

/// One glyph of a shaped word.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shaped {
    pub glyph: u32,
    /// Where its origin is, from the start of the word.
    pub x: f32,
    pub y: f32,
    pub advance: f32,
    /// The byte of the word it comes from.
    pub at: usize,
}

impl Fonts {
    /// The first font is the one for a name that is not there: a wrong font is better than no
    /// text. `None` when the data is not a font.
    pub fn new(first: Vec<u8>) -> Option<Fonts> {
        let mut fonts = Fonts { files: Vec::new() };
        fonts.add(first).then_some(fonts)
    }

    /// Adds every `.ttf` and `.otf` file of a directory and returns the files that are not fonts.
    pub fn add_directory(&mut self, directory: &Path) -> std::io::Result<Vec<String>> {
        let mut paths = std::fs::read_dir(directory)?
            .map(|entry| entry.map(|e| e.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        paths.sort();
        let mut broken = Vec::new();
        for path in paths {
            let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if !["ttf", "otf"].contains(&extension.to_ascii_lowercase().as_str()) {
                continue;
            }
            if !self.add(std::fs::read(&path)?) {
                broken.push(path.display().to_string());
            }
        }
        Ok(broken)
    }

    /// Adds the file of a font. False when the data is not one.
    pub fn add(&mut self, data: Vec<u8>) -> bool {
        let Some(font) = Font::new(data, 0) else {
            return false;
        };
        let family = [NameId::TYPOGRAPHIC_FAMILY_NAME, NameId::FAMILY_NAME]
            .into_iter()
            .find_map(|id| Some(font.names().get(id)?.english_or_first()?.name()))
            .map(|name| name.chars().collect::<String>());
        let Some(family) = family else {
            return false;
        };
        let weight = font.default_attributes().weight.value();
        self.files.push(FontFile {
            family,
            weight,
            font,
        });
        true
    }

    /// The font of this family nearest to the weight, or `None` when the family is not known.
    pub fn find(&self, family: &str, weight: f32) -> Option<Face> {
        let distance = |file: &FontFile| (file.weight - weight).abs();
        self.files
            .iter()
            .filter(|file| file.family.to_lowercase() == family.to_lowercase())
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
            .map(|file| file.at(weight))
    }

    /// Every font there is to choose. One that can have any weight is offered in the usual ones.
    pub fn offers(&self) -> Vec<Offer> {
        let mut offers = Vec::new();
        for (file, font) in self.files.iter().enumerate() {
            let axes = font.font.axes();
            let range = axes.iter().find(|axis| axis.tag() == "wght");
            let range = range.map(|axis| axis.min_value()..=axis.max_value());
            let usual = [400.0, 700.0, 900.0].into_iter();
            let usual = usual.filter(|weight| range.as_ref().is_some_and(|r| r.contains(weight)));
            let mut weights: Vec<f32> = usual.collect();
            if weights.is_empty() {
                weights.push(font.weight);
            }
            offers.extend(weights.into_iter().map(|weight| Offer {
                family: font.family.clone(),
                weight,
                file,
            }));
        }
        offers
    }

    /// The file of an offer as it is.
    pub fn data(&self, file: usize) -> Option<&[u8]> {
        match self.files.get(file)?.font.source() {
            Source::Blob(data) => Some(data.as_ref()),
            Source::TableFunction(_) => None,
        }
    }

    /// The first font.
    pub fn fallback(&self) -> Face {
        self.files[0].at(self.files[0].weight)
    }

    pub fn fallback_family(&self) -> &str {
        &self.files[0].family
    }
}

impl FontFile {
    fn at(&self, weight: f32) -> Face {
        let font = self
            .font
            .instance_builder()
            .variations([("wght", weight)])
            .build();
        let units = f32::from(font.units_per_em().max(1));
        Face { font, units }
    }
}

impl Face {
    /// The glyphs of a word and its width.
    pub fn shape(&self, word: &str) -> (Vec<Shaped>, f32) {
        let mut buffer = Buffer::new();
        buffer.push_str(word);
        buffer.guess_segment_properties();
        let font = ShaperFont::new(&self.font);
        if harfrust::shape(&font, &mut buffer, ShapeOptions::default()).is_err() {
            return (Vec::new(), 0.0);
        }
        let mut x = 0.0;
        let glyphs = buffer
            .glyph_infos()
            .iter()
            .zip(buffer.glyph_positions())
            .map(|(info, position)| {
                let advance = position.x_advance as f32 / self.units;
                let shaped = Shaped {
                    glyph: info.glyph_id,
                    x: x + position.x_offset as f32 / self.units,
                    y: position.y_offset as f32 / self.units,
                    advance,
                    at: info.cluster as usize,
                };
                x += advance;
                shaped
            })
            .collect();
        (glyphs, x)
    }

    /// Characters of the text this font cannot write.
    pub fn missing(&self, text: &str) -> Vec<char> {
        let map = self.font.charmap();
        let mut missing: Vec<char> = text
            .chars()
            .filter(|c| !c.is_whitespace() && map.map_unicode(*c).is_none())
            .collect();
        missing.sort_unstable();
        missing.dedup();
        missing
    }

    /// The outline of a glyph; empty for a space.
    pub fn outline(&self, glyph: u32) -> Vec<PathElement> {
        let mut path = Vec::new();
        // Without a size it comes in the units of the font, not rounded to a grid.
        let scaler = ScalerFont::force_unhinted(self.font.clone(), None);
        if let Some(outline) = scaler.outline(GlyphId::new(glyph)) {
            // A glyph that cannot be drawn is left empty like a space.
            if outline.draw(DrawMemory::Scratch, &mut path).is_err() {
                path.clear();
            }
        }
        for element in &mut path {
            shrink(element, self.units);
        }
        path
    }

    pub fn space(&self) -> f32 {
        self.shape(" ").1
    }

    /// The height of a capital letter.
    pub fn capital(&self) -> f32 {
        self.reach("H").map_or(0.7, |[_, top]| top) // a font without letters
    }

    /// How far a small letter goes below the line at most, and above it.
    pub fn small(&self) -> [f32; 2] {
        let bottom = self.reach("p").map_or(0.0, |[bottom, _]| -bottom);
        let top = self.reach("d").map_or(0.7, |[_, top]| top);
        [bottom, top]
    }

    /// How far a text goes below the line and above it, with the tails, commas and accents of
    /// Slovak, Czech, Hungarian and German. Letters of others can go further, a ç or an ą.
    pub fn room(&self) -> [f32; 2] {
        let tails = ["g", "j", "p", "q", "y", "Q", ",", ";"];
        let accents = ["Á", "Ä", "Ľ", "Ô", "Ž", "Ů", "Ő", "Ű"];
        let room = [0.0, self.capital()];
        let letters = tails.iter().chain(&accents);
        letters
            .filter_map(|letter| self.reach(letter))
            .fold(room, |[deep, high], [bottom, top]| {
                [deep.max(-bottom), high.max(top)]
            })
    }

    /// The bottom and the top of a letter, from the line it stands on.
    fn reach(&self, letter: &str) -> Option<[f32; 2]> {
        let glyph = self.shape(letter).0.first().map_or(0, |g| g.glyph);
        let outline = self.outline(glyph);
        let heights = crate::field::points(&outline).map(|p| [p[1]; 2]);
        heights.reduce(|a, b| [a[0].min(b[0]), a[1].max(b[1])])
    }
}

fn shrink(element: &mut PathElement, by: f32) {
    let numbers: &mut [&mut f32] = match element {
        PathElement::MoveTo { x, y } | PathElement::LineTo { x, y } => &mut [x, y],
        PathElement::QuadTo { cx0, cy0, x, y } => &mut [cx0, cy0, x, y],
        PathElement::CurveTo {
            cx0,
            cy0,
            cx1,
            cy1,
            x,
            y,
        } => &mut [cx0, cy0, cx1, cy1, x, y],
        PathElement::Close => &mut [],
    };
    for number in numbers {
        **number /= by;
    }
}

#[cfg(test)]
const BUILT_IN: [&[u8]; 2] = [
    include_bytes!("../fonts/Anton-Regular.ttf"),
    include_bytes!("../fonts/BigShoulders.ttf"),
];

#[cfg(test)]
impl Fonts {
    /// For the tests of this crate.
    pub(crate) fn built_in() -> Fonts {
        let mut fonts = Fonts::new(BUILT_IN[0].to_vec()).unwrap();
        assert!(fonts.add(BUILT_IN[1].to_vec()));
        fonts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_family_is_found_by_the_name_in_the_font_in_any_case() {
        let fonts = Fonts::built_in();
        assert!(fonts.find("Anton", 400.0).is_some());
        assert!(fonts.find("big shoulders", 400.0).is_some());
        assert!(fonts.find("Comic Sans", 400.0).is_none());
        assert_eq!(fonts.fallback_family(), "Anton");
    }

    #[test]
    fn the_weight_changes_a_variable_font() {
        let fonts = Fonts::built_in();
        let width = |weight| fonts.find("Big Shoulders", weight).unwrap().shape("HHH").1;
        assert!(
            width(900.0) > width(100.0) * 1.1,
            "{} {}",
            width(900.0),
            width(100.0)
        );
    }

    #[test]
    fn every_font_is_offered_in_the_weights_that_it_has() {
        let fonts = Fonts::built_in();
        let offers = fonts.offers();
        let told = offers.iter().map(|one| (&*one.family, one.weight));
        let expected = [
            ("Anton", 400.0),
            ("Big Shoulders", 400.0),
            ("Big Shoulders", 700.0),
            ("Big Shoulders", 900.0),
        ];
        assert_eq!(told.collect::<Vec<_>>(), expected);
        for offer in &offers {
            let data = fonts.data(offer.file).unwrap();
            assert_eq!(data, BUILT_IN[offer.file], "{offer:?}");
        }
        assert_eq!(offers.last().unwrap().file, 1);
        assert_eq!(fonts.data(2), None);
    }

    #[test]
    fn of_a_family_with_files_the_nearest_weight_is_taken() {
        let file = |weight, data: &[u8]| FontFile {
            family: "X".into(),
            weight,
            font: Font::new(data.to_vec(), 0).unwrap(),
        };
        let fonts = Fonts {
            files: vec![file(300.0, BUILT_IN[0]), file(700.0, BUILT_IN[1])],
        };
        let units = |weight| fonts.find("X", weight).unwrap().units;
        let (light, bold) = (
            fonts.files[0].at(300.0).units,
            fonts.files[1].at(700.0).units,
        );
        assert_ne!(light, bold, "the two files can be told apart");
        assert_eq!((units(100.0), units(450.0)), (light, light));
        assert_eq!((units(550.0), units(900.0)), (bold, bold));
    }

    #[test]
    fn a_separate_accent_stands_above_its_letter() {
        let face = Fonts::built_in().find("Big Shoulders", 700.0).unwrap();
        let (glyphs, width) = face.shape("M\u{30c}");
        let [letter, accent] = glyphs[..] else {
            panic!("{glyphs:?}");
        };
        // The ends of what is drawn, seen from the start of the word.
        let ends = |shaped: Shaped, axis: usize| {
            let outline = face.outline(shaped.glyph);
            let at = [shaped.x, shaped.y][axis];
            let points = crate::field::points(&outline).map(|p| p[axis] + at);
            points.fold((f32::MAX, f32::MIN), |(l, h), v| (l.min(v), h.max(v)))
        };
        let middle = |(low, high): (f32, f32)| (low + high) / 2.0;
        let aside = middle(ends(accent, 0)) - middle(ends(letter, 0));
        assert!(aside.abs() < 0.05, "{glyphs:?}");
        let above = ends(accent, 1).0 - face.capital();
        assert!((0.0..0.2).contains(&above), "{above} {glyphs:?}");
        assert!(
            (width - letter.advance).abs() < 1e-5,
            "it takes no room of its own"
        );
    }

    #[test]
    fn slovak_letters_are_shaped_one_glyph_each_in_order() {
        let face = Fonts::built_in().fallback();
        let word = "Veseľme";
        let (glyphs, width) = face.shape(word);
        assert_eq!(glyphs.len(), 7);
        assert!(glyphs.windows(2).all(|pair| pair[0].x < pair[1].x));
        let last = glyphs.last().unwrap();
        assert!((last.x + last.advance - width).abs() < 1e-5);
        assert_eq!(last.at, word.len() - 1);
        assert_eq!(face.missing("Ľščťžýáíéúäôň"), Vec::<char>::new());
        assert_eq!(face.missing("a中b 中"), vec!['中']);
    }

    #[test]
    fn a_capital_has_a_plausible_height_and_a_space_a_width() {
        let face = Fonts::built_in().fallback();
        assert!((0.6..1.1).contains(&face.capital()), "{}", face.capital());
        assert!((0.1..0.4).contains(&face.space()), "{}", face.space());
        let [deep, high] = face.room();
        let accent = high - face.capital();
        assert!((0.1..0.4).contains(&accent), "{accent}");
        assert!((0.1..0.4).contains(&deep), "{deep}");
        assert!(!face.outline(face.shape("H").0[0].glyph).is_empty());
        assert!(face.outline(face.shape(" ").0[0].glyph).is_empty());
    }

    #[test]
    fn an_outline_is_as_fine_as_the_font_draws_it() {
        // The font measures in whole units, thousands to the em. A scaler asked for a small size
        // rounds to 1/64 of a pixel, and the round letters come out dented.
        for fonts in [("Anton", 400.0), ("Big Shoulders", 650.0)] {
            let face = Fonts::built_in().find(fonts.0, fonts.1).unwrap();
            let outline = face.outline(face.shape("S").0[0].glyph);
            let coarse = |v: f32| (v * 64.0 - (v * 64.0).round()).abs() < 1e-3;
            let ends = outline.iter().filter_map(|element| match *element {
                PathElement::QuadTo { x, y, .. } => Some([x, y]),
                _ => None,
            });
            let ends: Vec<_> = ends.collect();
            let on_grid = ends.iter().filter(|p| coarse(p[0]) && coarse(p[1])).count();
            assert!(
                on_grid * 4 < ends.len(),
                "{fonts:?}: {on_grid} of {}",
                ends.len()
            );
        }
    }

    #[test]
    fn a_directory_adds_its_fonts_and_reports_a_file_that_is_none() {
        let directory = std::env::temp_dir().join(format!("ws-fonts-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("broken.ttf"), b"not a font").unwrap();
        std::fs::write(directory.join("licence.txt"), b"text").unwrap();
        std::fs::write(directory.join("a.TTF"), BUILT_IN[1]).unwrap();
        let mut fonts = Fonts { files: Vec::new() };
        let broken = fonts.add_directory(&directory).unwrap();
        std::fs::remove_dir_all(&directory).unwrap();
        assert!(fonts.find("Big Shoulders", 400.0).is_some());
        assert_eq!(broken.len(), 1);
        assert!(broken[0].ends_with("broken.ttf"));
        assert!(Fonts::new(b"not a font".to_vec()).is_none());
    }
}
