//! Connects a page's `document.cookie` to the browser session's cookie jar.
//!
//! Without this, cookies a script writes (for example a token set by a
//! JavaScript challenge page before it reloads) would never be sent with the
//! next navigation. The document is treated as a top-level, same-site
//! context, which is the only kind this browser has. The URL is the one the
//! document was loaded from; `history.pushState` path changes are not
//! tracked, so `Path` matching uses the original document path.

use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::SystemTime;

use net::Url;
use security::Origin;
use security::cookies::{CookieAccess, CookieJar, CookieRequest};
use security::permissions::PermissionPolicy;

/// `document.cookie` storage for the document at `url`.
pub(crate) struct DocumentCookieStore {
    url: Url,
    cookies: Arc<Mutex<CookieJar>>,
    permission_policy: Arc<RwLock<PermissionPolicy>>,
}

impl DocumentCookieStore {
    /// A store for the document at `url`, or `None` when the URL is not
    /// HTTP(S) (such documents have no cookies).
    pub(crate) fn new(
        url: &Url,
        cookies: Arc<Mutex<CookieJar>>,
        permission_policy: Arc<RwLock<PermissionPolicy>>,
    ) -> Option<Self> {
        matches!(url.scheme(), "http" | "https").then(|| Self {
            url: url.clone(),
            cookies,
            permission_policy,
        })
    }

    /// Whether the user allows cookies for the document's origin.
    fn permitted(&self) -> bool {
        let Some(host) = self.url.host_str() else {
            return false;
        };
        let origin = Origin::new(self.url.scheme(), host, self.url.port());
        self.permission_policy
            .read()
            .is_ok_and(|policy| crate::cookies_allowed(&policy, &origin))
    }

    fn request(&self) -> CookieRequest<'_> {
        CookieRequest {
            url: &self.url,
            site_for_cookies: Some(&self.url),
            redirect_chain: &[],
            top_level_navigation: false,
            safe_method: true,
            access: CookieAccess::Script,
        }
    }
}

impl webapis::CookieStore for DocumentCookieStore {
    fn cookie_string(&self) -> String {
        if !self.permitted() {
            return String::new();
        }
        let jar = self.cookies.lock().unwrap_or_else(PoisonError::into_inner);
        jar.header_for_request(&self.request(), SystemTime::now())
            .unwrap_or_default()
    }

    fn set_cookie_string(&self, value: &str) {
        if !self.permitted() {
            return;
        }
        let mut jar = self.cookies.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(error) = jar.store_set_cookie(&self.request(), value, SystemTime::now()) {
            log::debug!("document.cookie assignment rejected: {error:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use webapis::CookieStore;

    fn store(url: &str, jar: &Arc<Mutex<CookieJar>>) -> DocumentCookieStore {
        DocumentCookieStore::new(
            &Url::parse(url).unwrap(),
            Arc::clone(jar),
            Arc::new(RwLock::new(PermissionPolicy::new())),
        )
        .unwrap()
    }

    #[test]
    fn script_cookies_share_the_session_jar_and_respect_http_only() {
        let jar = Arc::new(Mutex::new(CookieJar::new()));
        let url = Url::parse("https://app.test/search").unwrap();
        let http = CookieRequest {
            url: &url,
            site_for_cookies: Some(&url),
            redirect_chain: &[],
            top_level_navigation: true,
            safe_method: true,
            access: CookieAccess::Http,
        };
        jar.lock()
            .unwrap()
            .store_set_cookie(&http, "SID=secret; HttpOnly; Path=/", SystemTime::now())
            .unwrap();
        let page = store("https://app.test/search", &jar);
        page.set_cookie_string("TOKEN=abc; path=/");
        // Script cannot read or overwrite the HttpOnly cookie.
        page.set_cookie_string("SID=forged; path=/");
        assert_eq!(page.cookie_string(), "TOKEN=abc");
        // A later HTTP request carries both cookies.
        let header = jar
            .lock()
            .unwrap()
            .header_for_request(&http, SystemTime::now())
            .unwrap();
        assert!(header.contains("TOKEN=abc"));
        assert!(header.contains("SID=secret"));
        // Another site's document does not see them.
        assert_eq!(store("https://other.test/", &jar).cookie_string(), "");
    }

    #[test]
    fn non_http_documents_have_no_cookie_store() {
        let jar = Arc::new(Mutex::new(CookieJar::new()));
        assert!(
            DocumentCookieStore::new(
                &Url::parse("about:blank").unwrap(),
                jar,
                Arc::new(RwLock::new(PermissionPolicy::new())),
            )
            .is_none()
        );
    }
}
