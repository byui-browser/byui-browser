//! `document.cookie`, backed by the browser's cookie jar when one is set.
//!
//! The browser connects a document to its session cookie jar with
//! [`Document::set_cookie_store`], so cookies a script writes are sent with
//! later HTTP requests (and cookies from `Set-Cookie` responses are visible to
//! scripts unless they are `HttpOnly`). A document without a store, such as a
//! hand-built test document, keeps a private per-document list of
//! `name=value` pairs instead.

use std::sync::{Arc, Mutex};

use js::{Object, Value};

use crate::document::Document;

/// Browser-owned cookie storage for one document's `document.cookie`.
///
/// Implementations apply the HTML Standard's rules for the document's URL:
/// the getter returns the cookie-string of non-`HttpOnly` cookies the
/// document's URL may read, and the setter stores one `Set-Cookie`-style
/// string with script access (so it cannot overwrite an `HttpOnly` cookie).
/// Implementations must check the browser's cookie permission themselves.
pub trait CookieStore: Send + Sync {
    /// Returns the `name=value; name2=value2` cookie-string for the document.
    fn cookie_string(&self) -> String;
    /// Applies one `document.cookie = value` assignment. Invalid or rejected
    /// values are ignored, as in browsers.
    fn set_cookie_string(&self, value: &str);
}

/// One cookie in a document's private fallback list.
struct LocalCookie {
    name: String,
    value: String,
}

/// Defines the `cookie` accessor on the script `document` object.
pub(crate) fn install_cookie(object: &Object, document: &Arc<Mutex<Document>>) {
    let jar: Arc<Mutex<Vec<LocalCookie>>> = Arc::default();
    let read_jar = Arc::clone(&jar);
    let read_document = Arc::clone(document);
    let write_document = Arc::clone(document);
    object.define_accessor(
        "cookie",
        Arc::new(move || {
            let store = read_document.lock().unwrap().cookie_store();
            if let Some(store) = store {
                return Ok(Value::String(store.cookie_string()));
            }
            let jar = read_jar.lock().unwrap();
            Ok(Value::String(
                jar.iter()
                    .map(|cookie| {
                        if cookie.name.is_empty() {
                            cookie.value.clone()
                        } else {
                            format!("{}={}", cookie.name, cookie.value)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("; "),
            ))
        }),
        Some(Arc::new(move |value| {
            let text = value.to_string();
            let store = write_document.lock().unwrap().cookie_store();
            match store {
                Some(store) => store.set_cookie_string(&text),
                None => set_local_cookie(&mut jar.lock().unwrap(), &text),
            }
            Ok(())
        })),
    );
}

/// Applies one `document.cookie = "..."` assignment to a fallback `jar`.
fn set_local_cookie(jar: &mut Vec<LocalCookie>, text: &str) {
    let mut parts = text.split(';');
    let pair = parts.next().unwrap_or_default();
    let (name, value) = match pair.split_once('=') {
        Some((name, value)) => (name.trim(), value.trim()),
        None => ("", pair.trim()),
    };
    let expired = parts.any(|attribute| {
        let (key, value) = attribute.split_once('=').unwrap_or((attribute, ""));
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        (key == "max-age" && value.parse::<f64>().is_ok_and(|age| age <= 0.0))
            || (key == "expires" && expires_in_past(value))
    });
    jar.retain(|cookie| cookie.name != name);
    if !expired {
        jar.push(LocalCookie {
            name: name.to_owned(),
            value: value.to_owned(),
        });
    }
}

/// Whether an `expires` attribute names a year before 2000, the form pages
/// use to delete cookies (`Thu, 01 Jan 1970 00:00:00 GMT`). Other dates are
/// treated as in the future because no date parser is available here.
fn expires_in_past(value: &str) -> bool {
    value
        .split(|character: char| !character.is_ascii_digit())
        .filter_map(|part| {
            (part.len() == 4)
                .then(|| part.parse::<u32>().ok())
                .flatten()
        })
        .any(|year| year < 2000)
}
