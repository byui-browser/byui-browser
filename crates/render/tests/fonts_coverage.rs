//! Coverage for system font faces in [`render::FontCollection`]: generic
//! family stand-ins, web-over-system preference, and face selection.
//!
//! Tests that need a real font return early on machines without one of the
//! candidate files, like the unit tests in `fonts.rs`.

use layout::{FontId, FontMetrics};
use render::{FontCollection, OutlineFont, generic_family_for};

fn font() -> Option<OutlineFont> {
    OutlineFont::load_first([
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        "C:/Windows/Fonts/arial.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSerif-Regular.ttf",
    ])
}

fn select(fonts: &FontCollection, names: &[&str], weight: u16, italic: bool) -> FontId {
    let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
    fonts.select_font(&names, weight, italic)
}

// ---- generic_family_for ----------------------------------------------

#[test]
fn generic_names_map_to_themselves() {
    assert_eq!(generic_family_for("sans-serif"), Some("sans-serif"));
    assert_eq!(generic_family_for("serif"), Some("serif"));
    assert_eq!(generic_family_for("monospace"), Some("monospace"));
}

#[test]
fn sans_serif_aliases() {
    for name in [
        "system-ui",
        "ui-sans-serif",
        "ui-rounded",
        "arial",
        "arimo",
        "helvetica",
        "liberation sans",
    ] {
        assert_eq!(generic_family_for(name), Some("sans-serif"), "{name}");
    }
}

#[test]
fn serif_aliases() {
    for name in [
        "ui-serif",
        "times",
        "times new roman",
        "tinos",
        "liberation serif",
    ] {
        assert_eq!(generic_family_for(name), Some("serif"), "{name}");
    }
}

#[test]
fn monospace_aliases() {
    for name in [
        "ui-monospace",
        "courier",
        "courier new",
        "cousine",
        "liberation mono",
    ] {
        assert_eq!(generic_family_for(name), Some("monospace"), "{name}");
    }
}

#[test]
fn generic_family_matching_ignores_ascii_case() {
    assert_eq!(generic_family_for("ARIAL"), Some("sans-serif"));
    assert_eq!(generic_family_for("Helvetica"), Some("sans-serif"));
    assert_eq!(generic_family_for("Times New Roman"), Some("serif"));
    assert_eq!(generic_family_for("COURIER NEW"), Some("monospace"));
    assert_eq!(generic_family_for("Sans-Serif"), Some("sans-serif"));
    assert_eq!(generic_family_for("System-UI"), Some("sans-serif"));
}

#[test]
fn unknown_or_malformed_family_names_have_no_stand_in() {
    for name in [
        "",
        " ",
        "Roboto",
        "Comic Sans MS",
        "Arial Black",
        "Arial Narrow",
        " arial",
        "arial ",
        "\"arial\"",
        "cursive",
        "fantasy",
        "emoji",
        "math",
        "Helvetica Neue",
        "ärial",
    ] {
        assert_eq!(generic_family_for(name), None, "{name:?}");
    }
}

// ---- add_system_font and face counts ---------------------------------

#[test]
fn system_faces_count_toward_the_face_total() {
    let Some(font) = font() else {
        return;
    };
    let mut fonts = FontCollection::new(None);
    assert_eq!(fonts.face_count(), 0);
    fonts.add_system_font("sans-serif", (400, 400), false, font.clone());
    assert_eq!(fonts.face_count(), 1);
    fonts.add_font("Web", (400, 400), false, font);
    assert_eq!(fonts.face_count(), 2);
}

#[test]
fn collection_without_faces_selects_the_default_font() {
    let fonts = FontCollection::new(None);
    assert_eq!(select(&fonts, &["sans-serif"], 400, false), FontId::DEFAULT);
    assert_eq!(select(&fonts, &[], 400, false), FontId::DEFAULT);
}

#[test]
fn system_faces_are_exposed_through_outline() {
    let Some(font) = font() else {
        return;
    };
    let mut fonts = FontCollection::new(None);
    fonts.add_system_font("serif", (400, 400), false, font);
    assert!(fonts.outline(FontId(1)).is_some());
    assert!(fonts.outline(FontId::DEFAULT).is_none());
}

#[test]
fn reversed_weight_ranges_are_normalized() {
    let Some(font) = font() else {
        return;
    };
    let mut fonts = FontCollection::new(None);
    fonts.add_system_font("sans-serif", (700, 300), false, font.clone());
    fonts.add_system_font("sans-serif", (900, 900), false, font);
    // The first face covers 300..=700, so 500 is in range and wins over 900.
    assert_eq!(select(&fonts, &["sans-serif"], 500, false), FontId(1));
    assert_eq!(select(&fonts, &["sans-serif"], 900, false), FontId(2));
}

// ---- stand-ins and fall-through ---------------------------------------

#[test]
fn platform_names_use_their_generic_system_faces() {
    let Some(font) = font() else {
        return;
    };
    let mut fonts = FontCollection::new(None);
    fonts.add_system_font("serif", (400, 400), false, font.clone()); // 1
    fonts.add_system_font("sans-serif", (400, 400), false, font.clone()); // 2
    fonts.add_system_font("monospace", (400, 400), false, font); // 3
    for (name, id) in [
        ("Arial", 2),
        ("Helvetica", 2),
        ("system-ui", 2),
        ("Liberation Sans", 2),
        ("Times New Roman", 1),
        ("TIMES", 1),
        ("ui-serif", 1),
        ("Courier New", 3),
        ("ui-monospace", 3),
        ("sans-serif", 2),
        ("serif", 1),
        ("monospace", 3),
    ] {
        assert_eq!(select(&fonts, &[name], 400, false), FontId(id), "{name}");
    }
}

#[test]
fn unknown_families_fall_through_to_the_next_name() {
    let Some(font) = font() else {
        return;
    };
    let mut fonts = FontCollection::new(None);
    fonts.add_system_font("serif", (400, 400), false, font.clone());
    fonts.add_system_font("sans-serif", (400, 400), false, font);
    assert_eq!(
        select(&fonts, &["Roboto Flex", "Open Sans", "serif"], 400, false),
        FontId(1)
    );
    // Without any usable name the default font is used, not the first face.
    assert_eq!(
        select(&fonts, &["Roboto Flex", "cursive"], 400, false),
        FontId::DEFAULT
    );
}

#[test]
fn first_resolvable_family_wins_over_later_ones() {
    let Some(font) = font() else {
        return;
    };
    let mut fonts = FontCollection::new(None);
    fonts.add_system_font("serif", (400, 400), false, font.clone());
    fonts.add_system_font("sans-serif", (400, 400), false, font);
    assert_eq!(
        select(&fonts, &["Helvetica", "Times"], 400, false),
        FontId(2)
    );
    assert_eq!(
        select(&fonts, &["Times", "Helvetica"], 400, false),
        FontId(1)
    );
}

#[test]
fn a_missing_generic_does_not_loop_or_borrow_another_generic() {
    let Some(font) = font() else {
        return;
    };
    let mut fonts = FontCollection::new(None);
    fonts.add_system_font("sans-serif", (400, 400), false, font);
    // No serif or monospace system face: no stand-in, so the default font.
    assert_eq!(select(&fonts, &["serif"], 400, false), FontId::DEFAULT);
    assert_eq!(select(&fonts, &["Courier"], 400, false), FontId::DEFAULT);
    // The next listed family is still tried.
    assert_eq!(select(&fonts, &["serif", "Arial"], 400, false), FontId(1));
}

#[test]
fn an_exact_family_name_beats_the_generic_stand_in() {
    let Some(font) = font() else {
        return;
    };
    let mut fonts = FontCollection::new(None);
    fonts.add_system_font("sans-serif", (400, 400), false, font.clone()); // 1
    fonts.add_system_font("Arial", (400, 400), false, font); // 2
    assert_eq!(select(&fonts, &["arial"], 400, false), FontId(2));
    assert_eq!(select(&fonts, &["Helvetica"], 400, false), FontId(1));
}

// ---- web over system ---------------------------------------------------

#[test]
fn web_faces_beat_system_faces_of_the_same_name_in_any_order() {
    let Some(font) = font() else {
        return;
    };
    // System face added after the web face.
    let mut fonts = FontCollection::new(None);
    fonts.add_font("Arial", (400, 400), false, font.clone()); // 1 web
    fonts.add_system_font("Arial", (400, 400), false, font.clone()); // 2 system
    assert_eq!(select(&fonts, &["Arial"], 400, false), FontId(1));
    // System face added before the web face.
    let mut fonts = FontCollection::new(None);
    fonts.add_system_font("Arial", (400, 400), false, font.clone()); // 1 system
    fonts.add_font("arial", (400, 400), false, font); // 2 web
    assert_eq!(select(&fonts, &["Arial"], 400, false), FontId(2));
}

#[test]
fn web_face_wins_even_with_a_worse_weight_match() {
    let Some(font) = font() else {
        return;
    };
    let mut fonts = FontCollection::new(None);
    fonts.add_system_font("Arial", (700, 700), false, font.clone()); // exact weight
    fonts.add_font("Arial", (400, 400), false, font); // web, wrong weight
    assert_eq!(select(&fonts, &["Arial"], 700, false), FontId(2));
}

#[test]
fn a_web_face_named_like_a_generic_wins_for_its_aliases() {
    let Some(font) = font() else {
        return;
    };
    let mut fonts = FontCollection::new(None);
    fonts.add_system_font("sans-serif", (400, 400), false, font.clone()); // 1
    fonts.add_font("sans-serif", (400, 400), false, font); // 2
    assert_eq!(select(&fonts, &["Helvetica"], 400, false), FontId(2));
    assert_eq!(select(&fonts, &["sans-serif"], 400, false), FontId(2));
}

#[test]
fn web_face_for_a_different_family_does_not_hide_system_faces() {
    let Some(font) = font() else {
        return;
    };
    let mut fonts = FontCollection::new(None);
    fonts.add_font("Brand Sans", (400, 400), false, font.clone()); // 1
    fonts.add_system_font("sans-serif", (400, 400), false, font); // 2
    assert_eq!(select(&fonts, &["Brand Sans"], 400, false), FontId(1));
    assert_eq!(select(&fonts, &["sans-serif"], 400, false), FontId(2));
    assert_eq!(select(&fonts, &["Arial"], 400, false), FontId(2));
}

// ---- weight, style, synthesis -----------------------------------------

#[test]
fn system_faces_are_chosen_by_style_then_nearest_weight() {
    let Some(font) = font() else {
        return;
    };
    let mut fonts = FontCollection::new(None);
    fonts.add_system_font("sans-serif", (400, 400), false, font.clone()); // 1
    fonts.add_system_font("sans-serif", (700, 700), false, font.clone()); // 2
    fonts.add_system_font("sans-serif", (400, 400), true, font.clone()); // 3
    fonts.add_system_font("sans-serif", (700, 700), true, font); // 4
    assert_eq!(select(&fonts, &["sans-serif"], 400, false), FontId(1));
    assert_eq!(select(&fonts, &["sans-serif"], 700, false), FontId(2));
    assert_eq!(select(&fonts, &["sans-serif"], 400, true), FontId(3));
    assert_eq!(select(&fonts, &["sans-serif"], 700, true), FontId(4));
    // Weights outside the available ones pick the nearest in the CSS order.
    assert_eq!(select(&fonts, &["Arial"], 900, false), FontId(2));
    assert_eq!(select(&fonts, &["Arial"], 100, false), FontId(1));
    assert_eq!(select(&fonts, &["Arial"], 600, true), FontId(4));
}

#[test]
fn italic_request_without_an_italic_face_uses_an_upright_one_and_synthesizes() {
    let Some(font) = font() else {
        return;
    };
    let mut fonts = FontCollection::new(None);
    fonts.add_system_font("sans-serif", (400, 400), false, font);
    let chosen = select(&fonts, &["Helvetica"], 400, true);
    assert_eq!(chosen, FontId(1));
    assert_eq!(fonts.font_synthesis(chosen, 400, true), (false, true));
    assert_eq!(fonts.font_synthesis(chosen, 700, false), (true, false));
    assert_eq!(fonts.font_synthesis(chosen, 400, false), (false, false));
    assert_eq!(fonts.font_synthesis(chosen, 700, true), (true, true));
}

#[test]
fn bold_system_face_needs_no_synthetic_bold() {
    let Some(font) = font() else {
        return;
    };
    let mut fonts = FontCollection::new(None);
    fonts.add_system_font("sans-serif", (700, 700), true, font);
    let chosen = select(&fonts, &["sans-serif"], 700, true);
    assert_eq!(fonts.font_synthesis(chosen, 700, true), (false, false));
}

#[test]
fn extend_faces_keeps_system_faces_and_the_web_preference() {
    let Some(font) = font() else {
        return;
    };
    let mut system = FontCollection::new(None);
    system.add_system_font("sans-serif", (400, 400), false, font.clone());
    system.add_system_font("serif", (400, 400), false, font.clone());
    let mut page = FontCollection::new(None);
    page.add_font("sans-serif", (400, 400), false, font);
    page.extend_faces(&system);
    assert_eq!(page.face_count(), 3);
    // The page's web face still wins for the family it names.
    assert_eq!(select(&page, &["sans-serif"], 400, false), FontId(1));
    // The copied system serif face still serves its aliases.
    assert_eq!(select(&page, &["Times New Roman"], 400, false), FontId(3));
}

#[test]
fn extend_faces_into_an_empty_collection_serves_generic_stand_ins() {
    let Some(font) = font() else {
        return;
    };
    let mut system = FontCollection::new(None);
    system.add_system_font("monospace", (400, 400), false, font);
    let mut page = FontCollection::new(None);
    page.extend_faces(&system);
    assert_eq!(
        select(&page, &["Courier New", "serif"], 400, false),
        FontId(1)
    );
}
