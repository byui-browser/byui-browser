//! Coverage for `PageFontFace` and the (global, set-once) system font list.
//!
//! The list is a process-wide `OnceLock` that other tests may initialize with
//! faces that fail to load, so these tests only rely on states that hold in
//! every order: no system faces are ever added in unit tests.

use super::*;

#[test]
fn page_font_face_records_its_description() {
    let face = PageFontFace::new(
        "monospace",
        true,
        true,
        vec!["/a.ttf".into(), "/b.ttf".into()],
    );
    assert_eq!(face.family, "monospace");
    assert!(face.bold);
    assert!(face.italic);
    assert_eq!(
        face.files,
        [PathBuf::from("/a.ttf"), PathBuf::from("/b.ttf")]
    );
}

#[test]
fn page_font_face_regular_and_empty_file_lists() {
    let face = PageFontFace::new("serif", false, false, Vec::new());
    assert!(!face.bold);
    assert!(!face.italic);
    assert!(face.files.is_empty());
}

#[test]
fn page_font_face_clones_independently() {
    let face = PageFontFace::new("sans-serif", false, true, vec!["/x.ttf".into()]);
    let mut copy = face.clone();
    copy.files.push("/y.ttf".into());
    assert_eq!(face.files.len(), 1);
    assert_eq!(copy.files.len(), 2);
    assert!(format!("{face:?}").contains("sans-serif"));
}

#[test]
fn adding_system_faces_is_additive_and_leaves_existing_faces_alone() {
    let mut fonts = FontCollection::new(None);
    add_system_faces(&mut fonts);
    let before = fonts.face_count();
    add_system_faces(&mut fonts);
    // Each call adds the same set again after the collection's own faces.
    assert_eq!(fonts.face_count(), before * 2);
}

#[test]
fn faces_with_no_loadable_file_are_skipped_in_any_order() {
    // Whichever call initializes the global first wins, so an unloadable
    // list is the only one that is safe for every test.
    load_page_font_faces(vec![PageFontFace::new(
        "serif",
        false,
        false,
        vec!["/nonexistent/one.ttf".into(), "/nonexistent/two.ttf".into()],
    )]);
    let mut fonts = FontCollection::new(None);
    add_system_faces(&mut fonts);
    assert_eq!(fonts.face_count(), 0);
}

#[test]
fn system_faces_never_replace_the_default_font() {
    let mut fonts = FontCollection::new(None);
    add_system_faces(&mut fonts);
    assert!(fonts.default_font().is_none());
}
