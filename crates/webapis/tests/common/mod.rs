use js::Realm;
use webapis::{Document, register_document};

pub fn realm(markup: &str) -> Realm {
    let mut realm = Realm::new();
    register_document(
        &mut realm,
        Document::from_html_document(&html::parse_raw_html(markup)),
    )
    .unwrap();
    realm
}
