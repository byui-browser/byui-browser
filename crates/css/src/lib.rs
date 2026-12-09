//! CSS parsing, cascade, inheritance, and computed styles.
//!
//! Stylesheets are tokenized per CSS Syntax Level 3 ([`tokenizer`]) and parsed
//! from tokens. The parser is intentionally forgiving, like a browser parser:
//! it keeps valid rules when a neighboring rule is malformed and reports
//! malformed pieces as [`ParseError`] values.
//!
//! [`style_document`] runs the cascade. It compiles each stylesheet's
//! selectors once, indexes rules by their rightmost ID, class, attribute, or
//! tag, and only tests an element against rules that could match it.
//! [`PreparedStyles`] retains that compiled index and keyframes across calls,
//! avoiding repeated preparation when sampling animation frames. Rebuild it
//! when stylesheet contents or the media environment change.
//!
//! [`style_document_at`] also samples CSS animations (`@keyframes` and the
//! `animation-*` properties) at a moment of the document timeline; see
//! [`animation`] for what is supported.

#![forbid(unsafe_code)]

pub mod animation;
mod animation_timeline;
mod background;
mod cascade;
mod color;
mod color_mix;
mod computed;
pub mod container;
pub mod fonts;
pub mod grid;
mod mask;
mod matching;
mod parser;
mod presentational;
mod registered;
mod rule_index;
pub mod selector;
pub mod shorthands;
mod specificity;
mod stylesheet;
pub mod tokenizer;
mod user_agent;
mod validate;
pub mod values;

pub use animation_timeline::{
    AnimationEvent, AnimationEventKind, AnimationInfo, AnimationRegistry,
};
pub use background::{background_image_urls, image_set_choice, rewrite_urls, url_argument};
pub use cascade::{
    AUTHOR_STYLED_PROPERTY, PreparedStyles, media_query_matches, style_document, style_document_at,
    style_document_with_context, style_document_with_state, style_document_with_state_at,
    style_document_with_state_context_at,
};
pub use color::{CssColor, parse_color};
pub use color_mix::{resolve_color_functions, resolve_color_mix};
pub use computed::{ComputedStyles, PseudoElement};
pub use container::{ContainerBox, ContainerKind, ContainerSizes};
pub use fonts::{FontFaceRule, FontSource, font_face_rules, parse_font_family_list};
pub use matching::{SelectorMatcher, SelectorState};
pub use parser::{parse_stylesheet, parse_stylesheet_with_errors};
pub use selector::{
    AttributeOperator, AttributeSelector, Combinator, ComplexSelector, CompoundSelector,
    PseudoSelector, SelectorList, SelectorParseError, SimpleSelector, TypeSelector,
    parse_selector_list,
};
pub use specificity::specificity;
pub use stylesheet::{
    AtRule, Declaration, Dom, Keyframe, ParseError, Rule, Selector, Specificity, StyleContext,
    Stylesheet,
};
pub use user_agent::{user_agent_default_color, user_agent_stylesheet};
