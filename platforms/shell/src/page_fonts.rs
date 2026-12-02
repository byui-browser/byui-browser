//! Installed system fonts that page text can ask for by family name.
//!
//! Each platform shell lists the faces backing the generic families
//! (`sans-serif`, `serif`, `monospace`) through
//! [`crate::Platform::page_font_faces`]; the shell loads them once at startup
//! and adds them to every page's [`FontCollection`], where
//! [`render::generic_family_for`] also maps common platform names such as
//! Arial or Courier New onto them.

use std::path::PathBuf;
use std::sync::OnceLock;

use render::{FontCollection, OutlineFont};

/// One installed face of a family page text can name, described by the
/// platform shell.
#[derive(Debug, Clone)]
pub struct PageFontFace {
    /// The family this face serves, usually a generic family: `sans-serif`,
    /// `serif`, or `monospace`. Matched ignoring ASCII case.
    pub family: &'static str,
    /// Whether this is the family's bold (700) face rather than its regular
    /// (400) face. Weights without their own face are synthesized.
    pub bold: bool,
    /// Whether this is the family's italic face. Upright faces are slanted
    /// when italic text has no italic face.
    pub italic: bool,
    /// Font files to try, best first; the first that loads is used. A face
    /// whose files all fail to load is skipped.
    pub files: Vec<PathBuf>,
}

impl PageFontFace {
    /// A face of `family` with the given style, loaded from the first of
    /// `files` that parses.
    pub fn new(family: &'static str, bold: bool, italic: bool, files: Vec<PathBuf>) -> Self {
        Self {
            family,
            bold,
            italic,
            files,
        }
    }
}

/// A loaded system face: family, weight range, italic, and font.
type LoadedFace = (&'static str, (u16, u16), bool, OutlineFont);

/// The system faces set once by [`load_page_font_faces`].
static SYSTEM_FACES: OnceLock<Vec<LoadedFace>> = OnceLock::new();

/// Loads `faces`, keeping each one whose files hold a usable font. Only the
/// first call has an effect; until it runs (as in unit tests), pages have no
/// system faces besides the default page font.
pub(crate) fn load_page_font_faces(faces: Vec<PageFontFace>) {
    SYSTEM_FACES.get_or_init(|| {
        let wanted = faces.len();
        let loaded: Vec<LoadedFace> = faces
            .into_iter()
            .filter_map(|face| {
                let font = OutlineFont::load_first(&face.files);
                if font.is_none() {
                    log::debug!(
                        "no file loaded for system face {:?} (bold {}, italic {})",
                        face.family,
                        face.bold,
                        face.italic
                    );
                }
                let weight = if face.bold { 700 } else { 400 };
                font.map(|font| (face.family, (weight, weight), face.italic, font))
            })
            .collect();
        log::debug!("loaded {} of {wanted} system page font faces", loaded.len());
        loaded
    });
}

/// Adds the loaded system faces to `fonts`, after its web fonts.
pub(crate) fn add_system_faces(fonts: &mut FontCollection) {
    for (family, weight, italic, font) in SYSTEM_FACES.get().into_iter().flatten() {
        fonts.add_system_font(family, *weight, *italic, font.clone());
    }
}

#[cfg(test)]
#[path = "page_fonts_coverage_tests.rs"]
mod coverage_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faces_whose_files_do_not_load_are_skipped() {
        let missing = PageFontFace::new(
            "sans-serif",
            false,
            false,
            vec!["/nonexistent/font.ttf".into()],
        );
        load_page_font_faces(vec![missing]);
        let mut fonts = FontCollection::new(None);
        add_system_faces(&mut fonts);
        assert_eq!(fonts.face_count(), 0);
    }
}
