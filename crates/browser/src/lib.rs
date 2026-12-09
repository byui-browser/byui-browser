//! Browser-side composition of HTML, JavaScript, and Web APIs.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};

use js::{JsResult, Realm, Value};
use net::{Request, RequestController, SchemeProviders};
use security::{
    CookieJar, Origin, RendererSecurityContext,
    file_access::{FileAccessCapability, FileAccessError, TrustedDirectorySelection},
    permissions::{PermissionKind, PermissionPolicy, PermissionState},
};
use storage::{
    NetworkPartitionStore, OriginStorage, PersistentOriginStorage, SharedStorage, StorageError,
    shared_storage,
};
use webapis::local_storage::register_local_storage_with_url;
use webapis::session_storage::register_session_storage;
use webapis::{
    AlertSink, ConsoleSink, Document, LocationNavigate, ViewportSize, dispatch_window_keydown,
    dispatch_window_keyup, register_alert, register_console, register_location_with_navigation,
    register_print, register_shared_document_with_location, register_window_with_security_context,
    report_window_error,
};

pub mod byui_provider;
mod document_cookies;
pub mod document_policy;
mod document_security;
pub mod fetch_capabilities;
pub mod file_provider;
mod input;
mod load;
pub mod refresh;
mod scripts;
mod storage_bridge;
mod subresources;

pub use input::{KeyInput, KeyModifiers, KeyOutcome};
pub use webapis::editing::TextControlState;

pub use storage_bridge::{
    StorageAction, StorageAvailability, StorageBridgeError, StorageEntry, StorageKind,
    StorageSnapshot,
};

pub use load::{
    LoadError, Navigation, PageLoader, error_page, error_page_stylesheet, load_page,
    load_page_observed, load_page_timed, normalize_address, security_context_for_url,
    security_context_for_url_with_policy,
};

/// Browser-owned resource limits for one local-file session.
///
/// The limits bound the length of each individual file, the total response
/// bytes served by a session, the duration of each read, and aggregate
/// buffering between blocking readers and response consumers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FileAccessLimits {
    /// Maximum number of bytes in one local file admitted for `GET` or `HEAD`.
    pub max_file_size: u64,
    /// Maximum cumulative response-body bytes delivered by this session.
    /// `HEAD` responses consume no bytes from this budget.
    pub max_session_bytes: u64,
    /// Maximum elapsed time for setup and streaming of one admitted `GET`.
    pub max_read_duration: Duration,
    /// Maximum aggregate bytes queued between blocking local-file readers and
    /// response-body consumers for this session.
    pub max_buffered_bytes: u64,
    /// Optional lifetime for each issued local-file grant. Expiry cancels
    /// pending and live work through the normal revocation path.
    pub grant_lifetime: Option<Duration>,
}

/// Browser-owned interpretation policy for responses from a local-file session.
///
/// The currently supported static mode permits only extension-classified HTML,
/// CSS, and passive raster images. It does not authorize JavaScript, SVG,
/// unknown binary data, or local-file subresources; a future script-capable
/// mode requires document/container identity enforcement end to end.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileAccessContentPolicy {
    /// Render only static, top-level documents and passive response types.
    StaticDocument,
}

impl Default for FileAccessLimits {
    /// Uses a conservative 64 MiB maximum individual file size.
    fn default() -> Self {
        Self {
            max_file_size: 64 * 1024 * 1024,
            max_session_bytes: 256 * 1024 * 1024,
            max_read_duration: Duration::from_secs(30),
            max_buffered_bytes: 512 * 1024,
            grant_lifetime: None,
        }
    }
}

/// Explicit configuration for the browser's local-file capability.
#[derive(Clone)]
pub struct FileAccessConfiguration {
    capability: Arc<FileAccessCapability>,
    grants: file_provider::FileAccessGrantSource,
    navigation_authorizations: Arc<file_provider::FileNavigationAuthorizations>,
    limits: FileAccessLimits,
    content_policy: FileAccessContentPolicy,
}

impl FileAccessConfiguration {
    /// Creates a local-file configuration from trusted platform selections.
    ///
    /// This is the browser's filesystem-capability boundary. The platform team
    /// creates each [`TrustedDirectorySelection`] from one user-approved
    /// selection operation. Selection construction verifies that its canonical
    /// path and retained directory handle identify the same directory; this
    /// API then consumes the selection without reopening its pathname.
    /// `limits` is browser-owned and is never derived from web content or
    /// caller-controlled request metadata.
    pub fn from_trusted_directory_selections(
        selected_directories: impl IntoIterator<Item = TrustedDirectorySelection>,
        limits: FileAccessLimits,
    ) -> Result<Self, FileAccessError> {
        if limits.max_file_size == 0
            || limits.max_session_bytes == 0
            || limits.max_read_duration.is_zero()
            || limits.max_buffered_bytes == 0
            || limits
                .grant_lifetime
                .is_some_and(|lifetime| lifetime.is_zero())
        {
            log::warn!("file access configuration rejected: limits must be non-zero");
            return Err(FileAccessError::InvalidPath);
        }
        let capability = Arc::new(
            FileAccessCapability::from_trusted_directory_selections(selected_directories)
                .inspect_err(|error| {
                    log::error!("file access initialization failed: {error}");
                })?,
        );
        log::debug!(
            "file access configured (max file {} bytes, session {} bytes)",
            limits.max_file_size,
            limits.max_session_bytes
        );
        let navigation_authorizations =
            Arc::new(file_provider::FileNavigationAuthorizations::new());
        let grants = file_provider::FileAccessGrantSource::new(
            capability.issue_grant(),
            Arc::clone(&navigation_authorizations),
            limits.grant_lifetime,
        );
        Ok(Self {
            capability,
            grants,
            navigation_authorizations,
            limits,
            content_policy: FileAccessContentPolicy::StaticDocument,
        })
    }

    /// Returns the browser-owned grant source for this configuration.
    ///
    /// The browser or platform owner may revoke this source when its
    /// user-approved permission expires. Revocation denies future opens and
    /// cancels pending setup plus live response bodies from this session.
    pub fn grant_source(&self) -> file_provider::FileAccessGrantSource {
        self.grants.clone()
    }

    /// Returns the interpretation policy enforced for this local-file session.
    pub fn content_policy(&self) -> FileAccessContentPolicy {
        self.content_policy
    }

    /// Creates a request authorized as one top-level local-file navigation.
    ///
    /// This browser-owned operation is required in addition to
    /// [`net::RequestMode::Navigate`]. The returned authorization is consumed
    /// when the file provider admits the request, cannot be replayed, and is
    /// cleared if this configuration's grant source is replaced or revoked.
    pub fn navigation_request(
        &self,
        url: impl Into<String>,
    ) -> Result<Request, file_provider::FileNavigationError> {
        if !self.grants.is_active() {
            log::warn!("file navigation refused: file access session is revoked");
            return Err(file_provider::FileNavigationError::SessionRevoked);
        }
        let mut request = Request::get(url);
        request
            .set_mode(net::RequestMode::Navigate)
            .expect("GET requests may always use navigation mode");
        self.navigation_authorizations.authorize(request.id())?;
        Ok(request)
    }

    /// Ends this local-file session after a navigation-away or tab close.
    ///
    /// The operation revokes future file opens, clears pending navigations,
    /// and cancels setup plus live response bodies owned by this session.
    pub fn close(&self) {
        log::debug!("file access session closing");
        self.grants.revoke();
    }

    /// Revokes this local-file session when its document navigates away.
    ///
    /// This is equivalent to [`Self::close`]. It is a separate browser-facing
    /// operation so navigation code can express its lifecycle transition.
    pub fn navigation_away(&self) {
        self.close();
    }

    /// Ends the local-file session during explicit browser shutdown.
    ///
    /// This cancels pending and live work, clears unused navigation
    /// authorizations, and records a path-free shutdown audit event.
    pub fn shutdown(&self) {
        log::debug!("file access session shutting down");
        self.grants.shutdown();
    }
}

/// Builds a browser request controller with the built-in page provider and an
/// optional explicitly configured local-file capability and browser services.
///
/// When `file_access` is `None`, no `file:` provider is installed. When it is
/// present, callers must supply a trusted [`FileAccessConfiguration`]; this
/// function does not infer roots from process state. Local-file navigations
/// must be created through [`FileAccessConfiguration::navigation_request`],
/// not by setting [`net::RequestMode::Navigate`] on an ordinary request.
/// Browser services use isolated session cookies and service-worker
/// registrations, and permit requests carrying browser client context. This
/// standalone constructor owns isolated session state; use
/// [`BrowserRuntime::request_controller`] for controllers that must share a
/// browser session across navigations.
pub fn request_controller(file_access: Option<FileAccessConfiguration>) -> Arc<RequestController> {
    request_controller_with_observer(file_access, None)
}

/// Builds a browser request controller and optionally reports network lifecycle events.
///
/// The observer is diagnostic-only and receives redacted URLs, never request
/// or response bodies, headers, credentials, or errors.
pub fn request_controller_with_observer(
    file_access: Option<FileAccessConfiguration>,
    observer: Option<Arc<dyn net::NetworkObserver>>,
) -> Arc<RequestController> {
    request_controller_with_observer_and_policy(
        file_access,
        observer,
        Arc::new(RwLock::new(PermissionPolicy::new())),
    )
}

/// Builds a browser request controller using the supplied shared permission
/// policy for browser-owned capabilities such as cookies.
pub fn request_controller_with_observer_and_policy(
    file_access: Option<FileAccessConfiguration>,
    observer: Option<Arc<dyn net::NetworkObserver>>,
    permission_policy: Arc<RwLock<PermissionPolicy>>,
) -> Arc<RequestController> {
    request_controller_with_cookie_jar(
        file_access,
        observer,
        permission_policy,
        Arc::new(Mutex::new(CookieJar::new())),
        fetch_capabilities::BrowserServiceWorkerStore::new("browser-default"),
        NetworkPartitionStore::in_memory(),
        None,
    )
}

/// Builds a request controller whose cookies live in `cookies`, sending the
/// client hints origins opted in to from `client_hints` when given.
fn request_controller_with_cookie_jar(
    file_access: Option<FileAccessConfiguration>,
    observer: Option<Arc<dyn net::NetworkObserver>>,
    permission_policy: Arc<RwLock<PermissionPolicy>>,
    cookies: Arc<Mutex<CookieJar>>,
    service_workers: fetch_capabilities::BrowserServiceWorkerStore,
    network_partitions: NetworkPartitionStore,
    client_hints: Option<Arc<net::ClientHints>>,
) -> Arc<RequestController> {
    let mut providers = SchemeProviders::new().with_page(byui_provider::provider());
    log::debug!(
        "building request controller (file provider: {})",
        if file_access.is_some() {
            "enabled"
        } else {
            "disabled"
        }
    );
    if let Some(file_access) = file_access {
        providers = providers.with_file(file_provider::provider(
            file_access.capability,
            file_access.grants,
            file_access.navigation_authorizations,
            file_access.limits,
            file_access.content_policy,
        ));
    }
    let capabilities = Arc::new(
        fetch_capabilities::BrowserFetchCapabilities::with_cookie_jar(
            "browser-default",
            permission_policy,
            cookies,
        )
        .with_service_worker_store(service_workers)
        .with_network_partition_store(network_partitions),
    );
    let builder = RequestController::builder(net::Config::default())
        .with_browser_capabilities(capabilities)
        .with_scheme_providers(providers);
    let builder = match observer {
        Some(observer) => builder.with_network_observer(observer),
        None => builder,
    };
    let builder = match client_hints {
        Some(client_hints) => builder.with_client_hints(client_hints),
        None => builder,
    };
    Arc::new(
        builder
            .build()
            .expect("network controller should initialize"),
    )
}

/// A browser page and the resources referenced by its HTML source.
///
/// [`load_page`] fetches the resources through the request controller and
/// resolves relative links against the document URL, so native shells do not
/// depend on the process working directory. CSS `@import` inside a stylesheet
/// is not followed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// Final URL the document was served from, after redirects. Empty when the
    /// page has no network origin, such as the built-in error page; such a
    /// page gets an isolated security context.
    pub url: String,
    /// HTML document source.
    pub html: String,
    /// Stylesheet sources in document order: one entry per
    /// `<link rel="stylesheet">` that loaded and per `<style>` element. Later
    /// entries win ties in the cascade.
    pub stylesheets: Vec<String>,
    /// Script sources in document order: one entry per `<script>` element,
    /// holding its inline text or the fetched body of its `src`. A `src` that
    /// failed to load is an empty entry, so entries stay aligned with elements.
    pub scripts: Vec<String>,
    /// Other downloaded subresources, such as images.
    pub resources: PageResources,
}

/// Downloaded images and web fonts plus the browser-owned response policy for
/// a [`Page`]. Stylesheets and scripts are stored directly on the page.
///
/// Pages built by hand (tests, built-in pages) use
/// `PageResources::default()`, which holds nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageResources {
    /// Browser-owned response policy carried into subresource and script requests.
    /// Hand-built pages without response headers may leave this unset.
    pub document_policy: Option<Arc<net::DocumentPolicy>>,
    /// One entry per distinct `<img src>` that downloaded successfully, in
    /// document order. The list is shared, so cloning a page does not copy
    /// image data, and shells can recognize the same page's images by
    /// pointer (`Arc::ptr_eq`) to reuse decoded pictures.
    pub images: Arc<[ImageResource]>,
    /// One entry per `@font-face` rule whose font downloaded, in stylesheet
    /// order. Shared like [`Self::images`].
    pub fonts: Arc<[FontResource]>,
    /// The character encoding label the document response declared in its
    /// `Content-Type` `charset` (for example `"ISO-8859-1"`), which decoded
    /// [`Page::html`]. `None` means UTF-8. Form submission encodes
    /// `application/x-www-form-urlencoded` data with this encoding.
    pub character_encoding: Option<String>,
    /// The style sheet of each `<link rel="stylesheet">` and `<style>`
    /// element the page loader read, in document order; the parts of
    /// [`Page::stylesheets`] tied to their elements.
    ///
    /// When set, a page session decides which sheets apply from the live
    /// document (scripts can add, remove, disable, or re-`media` them; see
    /// [`PageSession::rendering_stylesheets`]) and fires `load`/`error` at
    /// each link. `None`, as for hand-built pages, keeps
    /// [`Page::stylesheets`] as the fixed list of sheets.
    pub stylesheet_elements: Option<Arc<[ElementStylesheet]>>,
}

/// The style sheet the page loader read for one `<link rel="stylesheet">`
/// or `<style>` element; see [`PageResources::stylesheet_elements`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElementStylesheet {
    /// The element's node index ([`html::NodeID::get`]) in a parse of
    /// [`Page::html`].
    pub node: usize,
    /// A link's `href` attribute as written; `None` for `<style>`.
    pub href: Option<String>,
    /// The URL the sheet was finally served from (the document URL for
    /// `<style>`); empty when it failed to load.
    pub url: String,
    /// The sheet's text in cascade order, imports first, with `url()`s
    /// absolute; `None` when the link's sheet failed to load or was
    /// blocked.
    pub sources: Option<Vec<String>>,
}

/// A web font downloaded for an `@font-face` rule. The bytes are still in
/// their file format (WOFF2, WOFF, TrueType, OpenType); parsing is up to the
/// renderer.
#[derive(Clone, PartialEq, Eq)]
pub struct FontResource {
    /// The rule's `font-family` descriptor, unquoted.
    pub family: String,
    /// The rule's inclusive `font-weight` range, such as `(400, 400)`.
    pub weight: (u16, u16),
    /// Whether the rule's `font-style` is italic or oblique.
    pub italic: bool,
    /// The URL the font was finally served from, after redirects.
    pub url: String,
    /// The response body.
    pub bytes: Arc<[u8]>,
}

impl std::fmt::Debug for FontResource {
    /// Shows the size of the body instead of every byte.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FontResource")
            .field("family", &self.family)
            .field("weight", &self.weight)
            .field("italic", &self.italic)
            .field("url", &self.url)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

/// An image file downloaded for a page. The bytes are still encoded (PNG,
/// JPEG, SVG, ...); decoding is up to the renderer.
#[derive(Clone, PartialEq, Eq)]
pub struct ImageResource {
    /// The `<img>` element's `src` attribute, trimmed but otherwise as
    /// written. Layout identifies images by this text
    /// (`layout::ImageKey::Src`).
    pub src: String,
    /// The URL the image was finally served from, after redirects.
    pub url: String,
    /// The response body.
    pub bytes: Arc<[u8]>,
}

impl std::fmt::Debug for ImageResource {
    /// Shows the size of the body instead of every byte.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageResource")
            .field("src", &self.src)
            .field("url", &self.url)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

/// Returns the browser's default log file: `logs/browser.log` inside
/// [`application_data_directory`], e.g.
/// `~/.local/share/byui-browser/logs/browser.log` on Linux.
///
/// The entry points pass this to
/// `common::logging::init_from_command_line_with_default_file`, which writes
/// it alongside standard error and keeps the previous run as
/// `logs/browser.previous.log`. Fails only when the data directory cannot
/// be determined (for example, no home directory); the folder itself is
/// created when the log is opened.
pub fn default_log_file() -> io::Result<PathBuf> {
    Ok(application_data_directory()?
        .join("logs")
        .join("browser.log"))
}

/// One line for `--help` saying where the default log file goes, given the
/// result of [`default_log_file`].
pub fn log_file_help(default_log: Option<&Path>) -> String {
    match default_log {
        Some(path) => format!(
            "Log file: {} (the run before is kept as {})",
            path.display(),
            common::logging::previous_log_path(path).display()
        ),
        None => "Log file: none (the data directory is unavailable)".to_owned(),
    }
}

/// Returns the browser-owned application-data directory for the current OS.
///
/// The renderer and webpage must never provide this path. Tests should inject
/// a temporary directory instead of using this process-wide location.
pub fn application_data_directory() -> io::Result<PathBuf> {
    log::trace!("resolving application data directory");
    #[cfg(target_os = "macos")]
    {
        home_directory().map(|home| {
            home.join("Library")
                .join("Application Support")
                .join("BYUI Browser")
        })
    }

    #[cfg(target_os = "windows")]
    {
        let root = std::env::var_os("APPDATA")
            .or_else(|| std::env::var_os("LOCALAPPDATA"))
            .map(PathBuf::from)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "application data directory is unavailable",
                )
            })?;
        Ok(root.join("BYUI Browser"))
    }

    #[cfg(target_os = "linux")]
    {
        let root = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                home_directory()
                    .ok()
                    .map(|home| home.join(".local").join("share"))
            })
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "application data directory is unavailable",
                )
            })?;
        Ok(root.join("byui-browser"))
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        home_directory().map(|home| home.join(".byui-browser"))
    }
}

#[cfg(not(target_os = "windows"))]
fn home_directory() -> io::Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "home directory is unavailable"))
}

/// Whether `policy` lets `origin` use HTTP cookies.
///
/// Cookies are allowed by default, as in mainstream browsers: only an
/// explicit [`PermissionState::Denied`] decision (for example from
/// [`BrowserRuntime::deny_permission`] or
/// [`BrowserRuntime::revoke_permission`]) blocks them. Cross-site requests
/// additionally need the initiating document's origin to be allowed, and
/// `SameSite` rules still apply.
pub fn cookies_allowed(policy: &PermissionPolicy, origin: &Origin) -> bool {
    policy.decision(origin, PermissionKind::Cookies) != Some(PermissionState::Denied)
}

/// Browser-owned state shared by renderer realms during one browser session.
#[derive(Debug, Clone)]
pub struct BrowserRuntime {
    storage: SharedStorage,
    permission_policy: Arc<RwLock<PermissionPolicy>>,
    cookies: Arc<Mutex<CookieJar>>,
    service_workers: fetch_capabilities::BrowserServiceWorkerStore,
    network_partitions: NetworkPartitionStore,
}

impl BrowserRuntime {
    /// Opens persistent storage below the browser application-data directory.
    ///
    /// The backend creates an additional `storage` directory below `root`.
    /// Callers must provide a browser-owned path, never a renderer-supplied
    /// path.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, StorageError> {
        let root = root.as_ref();
        let storage = PersistentOriginStorage::open(root.join("storage")).inspect_err(|error| {
            log::error!(
                "storage initialization failed in {}: {error}",
                root.display()
            );
        })?;
        let network_partitions = NetworkPartitionStore::open(root.join("network-partitions"))
            .inspect_err(|error| {
                log::error!(
                    "network partition storage initialization failed in {}: {error}",
                    root.display()
                );
            })?;
        log::info!("runtime opened: data directory {}", root.display());
        Ok(Self {
            storage: shared_storage(storage),
            permission_policy: Arc::new(RwLock::new(PermissionPolicy::new())),
            cookies: Arc::new(Mutex::new(CookieJar::new())),
            service_workers: fetch_capabilities::BrowserServiceWorkerStore::new("browser-default"),
            network_partitions,
        })
    }

    /// Creates a runtime with application-lifetime storage for tests.
    #[must_use]
    pub fn in_memory() -> Self {
        log::debug!("runtime opened with in-memory storage");
        Self {
            storage: shared_storage(OriginStorage::new()),
            permission_policy: Arc::new(RwLock::new(PermissionPolicy::new())),
            cookies: Arc::new(Mutex::new(CookieJar::new())),
            service_workers: fetch_capabilities::BrowserServiceWorkerStore::new("browser-default"),
            network_partitions: NetworkPartitionStore::in_memory(),
        }
    }

    /// Builds a controller sharing this session's cookies and permission policy.
    ///
    /// Retain the runtime across navigations and tabs. Clones share cookie state;
    /// separate runtimes are isolated. Cookies are never persisted to disk.
    pub fn request_controller(
        &self,
        file_access: Option<FileAccessConfiguration>,
    ) -> Arc<RequestController> {
        self.request_controller_with_observer(file_access, None)
    }

    /// Builds a session-sharing controller with optional redacted diagnostics.
    /// The observer does not receive cookie values or response bodies.
    pub fn request_controller_with_observer(
        &self,
        file_access: Option<FileAccessConfiguration>,
        observer: Option<Arc<dyn net::NetworkObserver>>,
    ) -> Arc<RequestController> {
        request_controller_with_cookie_jar(
            file_access,
            observer,
            self.permission_policy(),
            Arc::clone(&self.cookies),
            self.service_workers(),
            self.network_partitions.clone(),
            None,
        )
    }

    /// Builds a session-sharing controller without local-file access that
    /// also sends the client hints origins opted in to from `client_hints`.
    pub(crate) fn request_controller_with_client_hints(
        &self,
        observer: Option<Arc<dyn net::NetworkObserver>>,
        client_hints: Option<Arc<net::ClientHints>>,
    ) -> Arc<RequestController> {
        request_controller_with_cookie_jar(
            None,
            observer,
            self.permission_policy(),
            Arc::clone(&self.cookies),
            self.service_workers(),
            self.network_partitions.clone(),
            client_hints,
        )
    }

    /// Grants `permission` to `origin` for the lifetime of this browser
    /// runtime and all of its cloned renderer handles.
    pub fn grant_permission(&self, origin: Origin, permission: PermissionKind) {
        self.permission_policy
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .grant(origin, permission);
    }

    /// Explicitly denies `permission` for `origin` for the lifetime of this
    /// browser runtime and all of its cloned renderer handles.
    pub fn deny_permission(&self, origin: Origin, permission: PermissionKind) {
        self.permission_policy
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .deny(origin, permission);
    }

    /// Revokes access for existing and future documents by recording a denial.
    ///
    /// Use [`Self::reset_permission`] to forget a preference and restore the
    /// browser default instead. Operations already authorized may finish.
    pub fn revoke_permission(&self, origin: &Origin, permission: PermissionKind) {
        self.permission_policy
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .deny(origin.clone(), permission);
    }

    /// Forgets a recorded permission preference, restoring document defaults.
    ///
    /// Ordinary HTTP(S) and internal pages default to allowing storage, and
    /// HTTP(S) pages to allowing cookies (see [`cookies_allowed`]);
    /// geolocation defaults to denied. This can restore storage or cookie
    /// access, so
    /// use [`Self::deny_permission`] or [`Self::revoke_permission`] to block it.
    pub fn reset_permission(&self, origin: &Origin, permission: PermissionKind) {
        self.permission_policy
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .revoke(origin, permission);
    }

    /// Returns the shared policy used to create renderer contexts.
    ///
    /// Pass this handle to [`request_controller_with_observer_and_policy`] so
    /// browser-owned request capabilities observe the same grants and denials.
    #[must_use]
    pub fn permission_policy(&self) -> Arc<RwLock<PermissionPolicy>> {
        Arc::clone(&self.permission_policy)
    }

    /// Returns the session's browser-owned service-worker registrations.
    ///
    /// Controllers created from this runtime share the returned store, so a
    /// registration, deactivation, or removal affects future requests from
    /// every session controller.
    #[must_use]
    pub fn service_workers(&self) -> fetch_capabilities::BrowserServiceWorkerStore {
        self.service_workers.clone()
    }

    /// Creates a renderer security context using this runtime's shared
    /// permission policy. Existing contexts observe subsequent policy changes
    /// on each operation without changing their document identity.
    ///
    /// Same-document URL changes do not call this method; a new document
    /// navigation should call it with the final document URL.
    #[must_use]
    pub fn security_context_for_url(&self, url: &str) -> RendererSecurityContext {
        security_context_for_url(url).with_permission_policy(self.permission_policy())
    }

    /// Parses a page, installs its Web APIs, and evaluates its scripts.
    ///
    /// The caller supplies the trusted renderer context created by browser
    /// navigation. JavaScript cannot choose the origin or storage key. The
    /// JavaScript engine's standard `localStorage` object syntax remains a
    /// follow-up; the registered host-function path is available now.
    ///
    /// The returned values are the script completion values. Listeners
    /// registered by those scripts are dropped with the temporary realm. Use
    /// [`BrowserRuntime::open_page_session`] when a later click must reach
    /// `document.addEventListener`.
    /// All scripts are attempted even after an error. Returns the first script
    /// or checkpoint error after evaluation finishes, if any.
    pub fn evaluate_page_scripts(
        &self,
        html_source: &str,
        console: Arc<dyn ConsoleSink>,
        alert_sink: Arc<dyn AlertSink>,
        controller: Arc<RequestController>,
        security_context: RendererSecurityContext,
    ) -> JsResult<Vec<Value>> {
        self.boot_page(
            PageInput {
                html_source,
                scripts: None,
                url: None,
                document_policy: None,
                character_encoding: None,
                stylesheets: None,
                stylesheet_elements: None,
                images: None,
            },
            Arc::new(|_, _| {}),
            console,
            alert_sink,
            controller,
            security_context,
            1.0,
            None,
            None,
        )
        .and_then(
            |booted| match booted.session.initial_script_errors.into_iter().next() {
                Some(error) => Err(error),
                None => Ok(booted.results),
            },
        )
    }

    /// Parses a page, evaluates its scripts, and keeps the document alive.
    ///
    /// The session shares listener storage with the script-visible `document`,
    /// so [`PageSession::dispatch_click`] runs listeners the scripts
    /// registered. The caller supplies the trusted renderer context created
    /// by browser navigation.
    /// Script errors do not prevent the session from opening or later scripts
    /// from running; inspect [`PageSession::initial_script_errors`] for them.
    pub fn open_page_session(
        &self,
        html_source: &str,
        console: Arc<dyn ConsoleSink>,
        alert_sink: Arc<dyn AlertSink>,
        controller: Arc<RequestController>,
        security_context: RendererSecurityContext,
    ) -> JsResult<PageSession> {
        self.boot_page(
            PageInput {
                html_source,
                scripts: None,
                url: None,
                document_policy: None,
                character_encoding: None,
                stylesheets: None,
                stylesheet_elements: None,
                images: None,
            },
            Arc::new(|_, _| {}),
            console,
            alert_sink,
            controller,
            security_context,
            1.0,
            None,
            None,
        )
        .map(|booted| booted.session)
    }

    /// Opens a session for a loaded [`Page`], running its linked script
    /// against the page's own document.
    ///
    /// Scripts run in document order from [`Page::scripts`], which holds the
    /// inline or fetched source of every `<script>` element. Element IDs in the
    /// session match a layout of `page.html`, so a layout hit test can be
    /// passed to [`PageSession::dispatch_click_at`].
    /// Script errors are retained in [`PageSession::initial_script_errors`];
    /// they do not abort loading or discard DOM changes and event listeners.
    ///
    /// Loading follows HTML's order: parser-blocking scripts (with
    /// `document.currentScript` set), `readyState` `"interactive"`, `defer`
    /// scripts, `DOMContentLoaded`, `async` scripts, then any scripts the
    /// page inserted while loading (waiting up to ten seconds for their
    /// downloads), `readyState` `"complete"`, `load`, and `pageshow`. Timers
    /// and animation frames are left for the session's event loop; see
    /// [`PageSession::run_pending_tasks`].
    pub fn open_page(
        &self,
        page: &Page,
        console: Arc<dyn ConsoleSink>,
        alert_sink: Arc<dyn AlertSink>,
        controller: Arc<RequestController>,
        security_context: RendererSecurityContext,
    ) -> JsResult<PageSession> {
        self.open_page_with_device_pixel_ratio(
            page,
            console,
            alert_sink,
            controller,
            security_context,
            1.0,
        )
    }

    /// Opens a loaded page and routes its `Location` navigation requests to
    /// `navigate`. The callback runs on the page script thread and should
    /// enqueue work for the browser's navigation loop rather than load
    /// synchronously.
    pub fn open_page_with_navigation(
        &self,
        page: &Page,
        console: Arc<dyn ConsoleSink>,
        alert_sink: Arc<dyn AlertSink>,
        controller: Arc<RequestController>,
        security_context: RendererSecurityContext,
        navigate: LocationNavigate,
    ) -> JsResult<PageSession> {
        self.open_page_with_viewport_and_navigation(
            page,
            console,
            alert_sink,
            controller,
            security_context,
            1.0,
            None,
            navigate,
        )
    }

    /// Opens a loaded page with the output device scale, optional viewport,
    /// and `Location` navigation handler exposed to its scripts.
    ///
    /// `device_pixel_ratio` is device pixels per CSS pixel and must be finite
    /// and greater than zero. `viewport` is in CSS pixels; without one,
    /// `window.innerWidth` and `window.innerHeight` are zero. `navigate` runs
    /// on the page script thread and should enqueue work for the browser's
    /// navigation loop rather than load synchronously.
    #[allow(clippy::too_many_arguments)]
    pub fn open_page_with_viewport_and_navigation(
        &self,
        page: &Page,
        console: Arc<dyn ConsoleSink>,
        alert_sink: Arc<dyn AlertSink>,
        controller: Arc<RequestController>,
        security_context: RendererSecurityContext,
        device_pixel_ratio: f64,
        viewport: Option<ViewportSize>,
        navigate: LocationNavigate,
    ) -> JsResult<PageSession> {
        self.boot_page(
            PageInput {
                html_source: &page.html,
                scripts: Some(&page.scripts),
                url: Some(&page.url),
                document_policy: page.resources.document_policy.as_deref(),
                character_encoding: page.resources.character_encoding.as_deref(),
                stylesheets: Some(&page.stylesheets),
                stylesheet_elements: page.resources.stylesheet_elements.as_deref(),
                images: Some(Arc::clone(&page.resources.images)),
            },
            navigate,
            console,
            alert_sink,
            controller,
            security_context,
            device_pixel_ratio,
            viewport,
            None,
        )
        .map(|booted| booted.session)
    }

    /// Opens a loaded page and reports JavaScript `fetch()` details to an
    /// optional observer for DevTools inspection.
    #[allow(clippy::too_many_arguments)]
    pub fn open_page_with_fetch_observer(
        &self,
        page: &Page,
        console: Arc<dyn ConsoleSink>,
        alert_sink: Arc<dyn AlertSink>,
        controller: Arc<RequestController>,
        security_context: RendererSecurityContext,
        device_pixel_ratio: f64,
        viewport: Option<ViewportSize>,
        navigate: LocationNavigate,
        fetch_observer: Option<webapis::FetchObserver>,
    ) -> JsResult<PageSession> {
        self.boot_page(
            PageInput {
                html_source: &page.html,
                scripts: Some(&page.scripts),
                url: Some(&page.url),
                document_policy: page.resources.document_policy.as_deref(),
                character_encoding: page.resources.character_encoding.as_deref(),
                stylesheets: Some(&page.stylesheets),
                stylesheet_elements: page.resources.stylesheet_elements.as_deref(),
                images: Some(Arc::clone(&page.resources.images)),
            },
            navigate,
            console,
            alert_sink,
            controller,
            security_context,
            device_pixel_ratio,
            viewport,
            fetch_observer,
        )
        .map(|booted| booted.session)
    }

    /// Opens a loaded page with the current output device scale exposed to
    /// its scripts as `window.devicePixelRatio`.
    ///
    /// `device_pixel_ratio` is the number of device pixels per CSS pixel. It
    /// must be finite and greater than zero. Existing callers can continue to
    /// use [`BrowserRuntime::open_page`], which supplies the default value of
    /// `1.0`.
    pub fn open_page_with_device_pixel_ratio(
        &self,
        page: &Page,
        console: Arc<dyn ConsoleSink>,
        alert_sink: Arc<dyn AlertSink>,
        controller: Arc<RequestController>,
        security_context: RendererSecurityContext,
        device_pixel_ratio: f64,
    ) -> JsResult<PageSession> {
        self.open_page_with_viewport_and_navigation(
            page,
            console,
            alert_sink,
            controller,
            security_context,
            device_pixel_ratio,
            None,
            Arc::new(|_, _| {}),
        )
    }

    /// Opens a loaded page with the output device scale and viewport
    /// dimensions exposed to its scripts.
    ///
    /// `device_pixel_ratio` is device pixels per CSS pixel and must be finite
    /// and greater than zero. `viewport` is expressed in CSS pixels and is the
    /// values used for `window.innerWidth` and `window.innerHeight` by the
    /// CSSOM View API.
    #[allow(clippy::too_many_arguments)]
    pub fn open_page_with_viewport(
        &self,
        page: &Page,
        console: Arc<dyn ConsoleSink>,
        alert_sink: Arc<dyn AlertSink>,
        controller: Arc<RequestController>,
        security_context: RendererSecurityContext,
        device_pixel_ratio: f64,
        viewport: ViewportSize,
    ) -> JsResult<PageSession> {
        self.open_page_with_viewport_and_navigation(
            page,
            console,
            alert_sink,
            controller,
            security_context,
            device_pixel_ratio,
            Some(viewport),
            Arc::new(|_, _| {}),
        )
    }

    // Keep the existing boot pipeline explicit: each argument is a distinct
    // renderer service or trusted document input, and the optional URL is the
    // only addition needed to seed the document's session history.
    #[allow(clippy::too_many_arguments)]
    fn boot_page(
        &self,
        input: PageInput<'_>,
        navigate: LocationNavigate,
        console: Arc<dyn ConsoleSink>,
        alert_sink: Arc<dyn AlertSink>,
        controller: Arc<RequestController>,
        security_context: RendererSecurityContext,
        device_pixel_ratio: f64,
        viewport: Option<ViewportSize>,
        fetch_observer: Option<webapis::FetchObserver>,
    ) -> JsResult<BootedPage> {
        let security_context = security_context.with_permission_policy(self.permission_policy());
        log::trace!("booting page: {} bytes of html", input.html_source.len());
        let initial_url = input
            .url
            .filter(|url| !url.is_empty())
            .unwrap_or("about:blank");
        let document_url = net::Url::parse(initial_url)
            .unwrap_or_else(|_| net::Url::parse("about:blank").expect("valid about:blank URL"));
        let policy = input.document_policy.cloned().unwrap_or_else(|| {
            document_policy::policy_from_headers(&document_url, &net::Headers::new())
        });
        let static_document = document_url.scheme() == "file";
        let source =
            document_security::sanitize_html(input.html_source, &document_url, Some(&policy));
        let html_document = html::parse_raw_html(source);
        // Scripts and this session share one document, so the shell can lay
        // out what scripts changed.
        let mut script_document = Document::from_html_document(&html_document);
        script_document.set_inline_style_policy(
            document_policy::allows_inline(&policy, net::RequestDestination::Style),
            document_policy::allows_inline_attribute(&policy, net::RequestDestination::Style),
        );
        if let Some(label) = input.character_encoding {
            script_document.set_character_encoding(label);
        }
        if let Some(store) = document_cookies::DocumentCookieStore::new(
            &document_url,
            Arc::clone(&self.cookies),
            self.permission_policy(),
        ) {
            script_document.set_cookie_store(Arc::new(store));
        }
        // Pages from the loader take their style sheets from the live
        // document; others keep the sheets they were built with.
        script_document.set_style_sheet_base_url(document_url.clone());
        script_document.set_style_context(page_style_context(viewport, device_pixel_ratio));
        let attached = match input.stylesheet_elements {
            Some(elements) if !static_document => {
                attach_stylesheets(&mut script_document, &html_document, elements)
            }
            _ => {
                if let Some(sheets) = input.stylesheets {
                    script_document.use_fixed_style_sheets(sheets.to_vec());
                }
                Vec::new()
            }
        };
        let dynamic_styles = input.stylesheet_elements.is_some() && !static_document;
        let document = Arc::new(Mutex::new(script_document));
        let mut realm = Realm::new();
        // Optimized execution is opt-in (BYUI_JS_BACKEND); scripts that
        // cannot use it keep running in the VM, so the report is only logged.
        log::debug!(
            "{}",
            realm
                .set_jit_backend(js::jit::BackendRequest::from_env())
                .diagnosis()
        );
        register_window_with_security_context(&mut realm, security_context.clone())?;
        register_print(&mut realm, Arc::clone(&console))?;
        register_console(&mut realm, console)?;
        register_alert(&mut realm, alert_sink)?;
        let window = webapis::register_window_with_document_policy(
            &mut realm,
            initial_url,
            device_pixel_ratio,
            viewport,
            document_policy::allows_eval(&policy),
        )?;
        webapis::register_fetch_with_document_policy(
            &mut realm,
            Arc::clone(&controller),
            Some(initial_url),
            fetch_observer,
            Some(policy.clone()),
        )?;
        // Installs the live `Location` accessor on the window registered above.
        let navigate: LocationNavigate = if static_document {
            Arc::new(|_, _| {
                log::debug!("static local document navigation denied");
            })
        } else {
            let navigation_policy = policy.clone();
            Arc::new(move |url, behavior| {
                let url = navigation_policy.upgrade_url(url);
                if document_policy::allows_navigation(&navigation_policy, &url) {
                    navigate(url, behavior);
                } else {
                    log::debug!("CSP navigation denied: {url}");
                }
            })
        };
        // Links and forms that target a new tab bypass `Location`, so this
        // document's `beforeunload` does not run for them.
        document
            .lock()
            .unwrap()
            .set_new_context_navigation(Arc::clone(&navigate));
        let location =
            register_location_with_navigation(&mut realm, document_url.clone(), navigate)?;
        register_shared_document_with_location(&mut realm, Arc::clone(&document), location)?;
        register_local_storage_with_url(
            &mut realm,
            Arc::clone(&self.storage),
            security_context.clone(),
            initial_url,
        )?;
        register_session_storage(&mut realm, security_context.clone())?;

        // Without caller-supplied sources only inline script text is available.
        let sources = if static_document {
            Vec::new()
        } else {
            match input.scripts {
                Some(scripts) => scripts.to_vec(),
                None => html_document.script_sources(),
            }
        };
        // One entry per `<script>` element, aligned with `sources`.
        let elements = parser_script_elements(&html_document);
        let sources: Vec<String> = if input.document_policy.is_some() {
            // Revalidate source identity at the execution boundary as well
            // as at load time, including hand-built Page values.
            sources
                .into_iter()
                .enumerate()
                .map(|(index, source)| {
                    let nonce = elements
                        .get(index)
                        .and_then(|element| element.nonce.as_deref());
                    let allowed = match elements.get(index).map(|element| &element.src) {
                        Some(Some(src)) => {
                            document_policy::allows_parser_inserted_script(&policy, nonce)
                                && document_url.join(src).is_ok_and(|url| {
                                    scripts::script_url_allowed(&document_url, &policy, &url, nonce)
                                })
                        }
                        Some(None) => document_policy::allows_inline_script(&policy, nonce),
                        None => false,
                    };
                    if allowed { source } else { String::new() }
                })
                .collect()
        } else {
            sources
        };

        let lifecycle = webapis::install_document_lifecycle(&document)?;
        let scripts = scripts::ScriptLoader::new(scripts::ScriptLoaderParts {
            document: Arc::clone(&document),
            evaluator: realm.script_evaluator(),
            lifecycle: lifecycle.clone(),
            window: window.clone(),
            controller: Arc::clone(&controller),
            document_url: document_url.clone(),
            policy: policy.clone(),
        });
        if !static_document {
            scripts.install(&document);
        }
        let subresources = dynamic_styles.then(|| {
            subresources::SubresourceLoader::new(subresources::SubresourceLoaderParts {
                document: Arc::clone(&document),
                lifecycle: lifecycle.clone(),
                window: window.clone(),
                controller: Arc::clone(&controller),
                document_url: document_url.clone(),
                policy: policy.clone(),
                stylesheets: &attached,
                page_images: input.images.clone().unwrap_or_default(),
            })
        });

        // HTML script ordering: parser-blocking scripts in document order,
        // then readyState "interactive" and deferred scripts, then
        // DOMContentLoaded, then async scripts
        // (already downloaded by the loader, so they run in document order).
        let order = parser_script_order(&elements, sources.len());
        log::debug!("evaluating {} page scripts", order.len());
        let mut results = vec![Value::Undefined; sources.len()];
        let mut initial_script_errors = Vec::new();
        let mut run_parser_script = |index: usize, errors: &mut Vec<js::JsError>| {
            let source = &sources[index];
            let element = elements.get(index);
            log::trace!("evaluating script {index}: {} bytes", source.len());
            let object =
                element.and_then(|element| lifecycle.element_object(element.node).ok().flatten());
            let previous = lifecycle.set_current_script(object.clone());
            // Errors name the script by its URL, or the page and the
            // script's position among the page's scripts when inline.
            let name = match element.and_then(|element| element.src.as_deref()) {
                Some(src) => document_url
                    .join(src)
                    .map_or_else(|_| src.to_owned(), |url| url.to_string()),
                None => format!("{initial_url} (inline script {index})"),
            };
            let result = realm.evaluate_named_script(source, Some(&name));
            lifecycle.set_current_script(previous);
            let checkpoint = webapis::run_window_microtasks(&window);
            let hashchange_checkpoint = webapis::run_window_hashchange_events(&window);
            match (result, checkpoint.and(hashchange_checkpoint)) {
                (Ok(result), Ok(_)) => results[index] = result,
                (Err(error), _) => {
                    let _ = report_window_error(&window, &error, initial_url);
                    log::warn!("page script failed: {}", error.describe());
                    errors.push(error);
                }
                (Ok(_), Err(error)) => {
                    let _ = report_window_error(&window, &error, initial_url);
                    log::warn!("page script checkpoint failed: {error}");
                    errors.push(error);
                }
            }
            scripts.mark_markup_scripts_started();
            // An external parser script fires `load` once it has run.
            if let (Some(element), Some(object)) = (element, object)
                && element.src.is_some()
                && !source.is_empty()
            {
                if let Err(error) = lifecycle.dispatch_element_event(&object, element.node, "load")
                {
                    log::warn!("script load event failed: {error}");
                }
                let _ = webapis::run_window_microtasks(&window);
            }
        };
        for &index in &order.blocking {
            run_parser_script(index, &mut initial_script_errors);
        }
        // "The end" of parsing: the document becomes interactive before
        // deferred scripts run.
        lifecycle.set_ready_state(webapis::DocumentReadyState::Interactive)?;
        webapis::run_window_microtasks(&window)?;
        for &index in &order.deferred {
            run_parser_script(index, &mut initial_script_errors);
        }
        lifecycle.dispatch_dom_content_loaded(&window)?;
        webapis::run_window_microtasks(&window)?;
        for &index in &order.asynchronous {
            run_parser_script(index, &mut initial_script_errors);
        }
        log::debug!("evaluated {} page scripts", order.len());
        // Scripts, style sheets, and images inserted before `load` delay it
        // until they have run or loaded. Parser-inserted links and images
        // fire their `load`/`error` events here, in document order.
        let load_deadline = std::time::Instant::now() + LOAD_EVENT_SCRIPT_TIMEOUT;
        loop {
            scripts.run_ready();
            if let Some(subresources) = &subresources {
                subresources.run_ready();
                subresources.reconcile();
                subresources.run_ready();
            }
            let fetching = subresources
                .as_ref()
                .is_some_and(subresources::SubresourceLoader::in_flight);
            let now = std::time::Instant::now();
            if (!scripts.in_flight() && !fetching) || now >= load_deadline {
                break;
            }
            let wake = load_deadline.min(now + SCRIPT_DOWNLOAD_POLL);
            if scripts.in_flight() {
                scripts.wait_for_download(wake);
            } else {
                std::thread::sleep(wake - now);
            }
        }
        lifecycle.set_ready_state(webapis::DocumentReadyState::Complete)?;
        webapis::run_window_microtasks(&window)?;
        webapis::dispatch_window_load(&window)?;
        lifecycle.dispatch_pageshow(&window)?;
        webapis::run_window_microtasks(&window)?;
        scripts.mark_markup_scripts_started();
        Ok(BootedPage {
            session: PageSession {
                realm,
                window,
                document,
                source_url: initial_url.to_owned(),
                initial_script_errors,
                static_document,
                document_policy: policy,
                scripts,
                subresources,
                last_animation_frame: Mutex::new(None),
                storage_context: storage_bridge::PageStorageContext::new(
                    security_context,
                    Arc::clone(&self.cookies),
                    Arc::clone(&self.permission_policy),
                ),
            },
            results,
        })
    }
}

/// A loaded document whose scripts stay alive after evaluation.
///
/// `document.addEventListener` stores listeners here. Input that happens
/// after the page has loaded, such as a click on the page, is delivered with
/// [`PageSession::dispatch_click`].
pub struct PageSession {
    /// Realm that evaluated the page. Listeners close over its globals.
    #[allow(dead_code)]
    realm: Realm,
    window: js::Object,
    /// The live document scripts mutate, shared with the realm's bindings.
    document: Arc<Mutex<Document>>,
    source_url: String,
    initial_script_errors: Vec<js::JsError>,
    static_document: bool,
    document_policy: net::DocumentPolicy,
    storage_context: storage_bridge::PageStorageContext,
    /// Runs script elements that page scripts insert.
    scripts: scripts::ScriptLoader,
    /// Fetches style sheet links and images scripts change, for pages
    /// whose style sheets follow the live document.
    subresources: Option<subresources::SubresourceLoader>,
    /// When `requestAnimationFrame` callbacks last ran.
    last_animation_frame: Mutex<Option<std::time::Instant>>,
}

impl PageSession {
    /// Errors observed while running the initial scripts and their checkpoints,
    /// in execution order.
    ///
    /// Failed scripts stop at their error; later scripts still run. DOM changes,
    /// globals, and listeners registered before an error remain in the session.
    /// A script and its checkpoint failing together currently retain only the
    /// script error. Later calls to [`Self::evaluate_script`] return errors
    /// directly and do not append to this startup-only list.
    pub fn initial_script_errors(&self) -> &[js::JsError] {
        &self.initial_script_errors
    }

    /// Evaluates one page script as a task and performs its microtask
    /// checkpoint before returning.
    ///
    /// The checkpoint runs even when the script returns an error, matching
    /// the event-loop rule that a completed script task is followed by a
    /// microtask checkpoint. Static local-file documents reject evaluation
    /// before executing any code or checkpoints.
    pub fn evaluate_script(&self, source: &str) -> JsResult<Value> {
        if self.static_document {
            return Err(js::JsError::runtime(
                "script execution is denied for static local documents",
            ));
        }
        let result = self.realm.evaluate_script(source);
        let checkpoint = webapis::run_window_microtasks(&self.window);
        let hashchange_checkpoint = webapis::run_window_hashchange_events(&self.window);
        match (result, checkpoint.and(hashchange_checkpoint)) {
            (Err(error), _) => {
                let _ = report_window_error(&self.window, &error, &self.source_url);
                Err(error)
            }
            (Ok(value), Ok(_)) => Ok(value),
            (Ok(_), Err(error)) => Err(error),
        }
    }

    /// The author style sheet sources the page should render with now, in
    /// cascade order, or `None` when the page keeps the fixed
    /// [`Page::stylesheets`] it was opened with.
    ///
    /// For pages from the page loader (those with
    /// [`PageResources::stylesheet_elements`]) the list follows the live
    /// document: `<style>` elements scripts add, remove, or edit, links
    /// scripts insert (once fetched), changed `media`, `disabled`, and
    /// `href`, CSSOM rule edits, and adopted constructed sheets. Sheets
    /// limited by `media` come wrapped in an `@media` block, so render the
    /// list with the viewport's [`css::StyleContext`]. Compare lists to find
    /// out whether a task changed the page's styles.
    pub fn rendering_stylesheets(&self) -> Option<Vec<String>> {
        self.subresources.as_ref()?;
        Some(
            self.document
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .style_sheet_sources(),
        )
    }

    /// Returns the current live document serialization after script mutations.
    pub fn document_html(&self) -> String {
        self.live_document().inner_html()
    }

    /// Returns a copy of the live HTML tree, including script DOM changes.
    ///
    /// Node IDs match the ones [`Self::dispatch_click_at`] accepts, so a
    /// shell can lay out this tree and keep hit testing against it. Compare
    /// copies to find out whether a script task changed the DOM.
    pub fn live_document(&self) -> html::HTMLDocument {
        let mut document = self
            .document
            .lock()
            .unwrap()
            .html_document()
            .cloned()
            .unwrap_or_else(html::HTMLDocument::new);
        document_security::sanitize_document(
            &mut document,
            &self.document_policy.document_url,
            Some(&self.document_policy),
        );
        document
    }

    /// Updates the viewport's vertical scroll offset exposed as
    /// `window.scrollY` and `window.pageYOffset`.
    ///
    /// The value is in CSS pixels and is maintained by the browser shell.
    /// Script assignment remains ineffective because both properties are
    /// non-replaceable read-only host attributes.
    pub fn set_scroll_y(&mut self, scroll_y: f64) {
        let value = Value::Number(scroll_y.max(0.0));
        let changed = self.window.get("scrollY") != Some(value.clone());
        self.window.update_read_only("scrollY", value.clone());
        self.window.update_read_only("pageYOffset", value);
        if changed && let Err(error) = webapis::dispatch_window_scroll(&self.window) {
            log::warn!("could not dispatch window scroll event: {error}");
        }
    }

    /// Updates the viewport dimensions exposed to this live page session.
    ///
    /// Dimensions are CSS pixels. This keeps `window.innerWidth`,
    /// `window.innerHeight`, and their global aliases synchronized with the
    /// current viewport.
    pub fn set_viewport(&mut self, viewport: ViewportSize) {
        let old_width = match self.window.get("innerWidth") {
            Some(Value::Number(width)) => width,
            _ => 0.0,
        };
        let old_height = match self.window.get("innerHeight") {
            Some(Value::Number(height)) => height,
            _ => 0.0,
        };
        let dimensions_changed =
            old_width != viewport.width as f64 || old_height != viewport.height as f64;
        let width = Value::Number(viewport.width as f64);
        let height = Value::Number(viewport.height as f64);
        self.window.set("innerWidth", width.clone());
        self.window.set("innerHeight", height.clone());
        let _ = self.realm.register_global_value("innerWidth", width);
        let _ = self.realm.register_global_value("innerHeight", height);
        let ratio = match self.window.get("devicePixelRatio") {
            Some(Value::Number(ratio)) => ratio,
            _ => 1.0,
        };
        if let Some(Value::Function(update)) = self.window.get("__updateMediaQueries") {
            let _ = update.call(&[
                Value::Number(viewport.width as f64),
                Value::Number(viewport.height as f64),
                Value::Number(ratio),
            ]);
        }
        {
            let mut document = self
                .document
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let context = page_style_context(Some(viewport), ratio);
            document.set_style_context(context);
        }
        if dimensions_changed && let Err(error) = webapis::dispatch_window_resize(&self.window) {
            log::warn!("could not dispatch window resize event: {error}");
        } else if dimensions_changed
            && let Err(error) = webapis::run_window_microtasks(&self.window)
        {
            log::warn!("could not run resize microtasks: {error}");
        }
    }

    /// Updates the output device scale visible as `window.devicePixelRatio`.
    ///
    /// `device_pixel_ratio` is device pixels per CSS pixel and must be finite
    /// and greater than zero. The update is visible to subsequent scripts
    /// unless script assignment has replaced the Web IDL attribute.
    pub fn set_device_pixel_ratio(&self, device_pixel_ratio: f64) -> JsResult<()> {
        if !device_pixel_ratio.is_finite() || device_pixel_ratio <= 0.0 {
            return Err(js::JsError::runtime(
                "window.devicePixelRatio must be finite and greater than zero",
            ));
        }
        self.window
            .update_replaceable_read_only("devicePixelRatio", Value::Number(device_pixel_ratio));
        {
            let mut document = self
                .document
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut context = document.style_context();
            context.device_pixel_ratio = device_pixel_ratio as f32;
            document.set_style_context(context);
        }
        let width = match self.window.get("innerWidth") {
            Some(Value::Number(width)) => width,
            _ => 0.0,
        };
        let height = match self.window.get("innerHeight") {
            Some(Value::Number(height)) => height,
            _ => 0.0,
        };
        if let Some(Value::Function(update)) = self.window.get("__updateMediaQueries") {
            let _ = update.call(&[
                Value::Number(width),
                Value::Number(height),
                Value::Number(device_pixel_ratio),
            ]);
        }
        Ok(())
    }

    /// Fires a `click` event at this session's document.
    ///
    /// Runs listeners registered with `document.addEventListener('click', ...)`.
    /// Element hit testing is not performed.
    pub fn dispatch_click(&self) -> JsResult<Value> {
        let document = self.document.lock().unwrap().clone();
        let result = webapis::dispatch_click(&document);
        webapis::run_window_microtasks(&self.window)?;
        webapis::run_window_hashchange_events(&self.window)?;
        result
    }

    /// Fires a user `click` at the element containing `node`.
    ///
    /// `node` is usually a layout hit test of this session's page. The event
    /// bubbles from that element to the document, so both element and
    /// `document` listeners run.
    pub fn dispatch_click_at(&self, node: html::NodeID) -> JsResult<Value> {
        let result = webapis::dispatch_click_at_live(&self.document, node);
        webapis::run_window_microtasks(&self.window)?;
        webapis::run_window_hashchange_events(&self.window)?;
        result
    }

    /// Fires the CSS animation `events` a frame loop collected from
    /// [`css::AnimationRegistry::update`] at their elements, then drains
    /// microtasks.
    ///
    /// Each event bubbles from its element as an `AnimationEvent`-shaped
    /// event with `animationName`, `elapsedTime`, and `pseudoElement`. Node
    /// IDs are those of this session's document, which layouts built from
    /// [`Self::live_document`] share. A listener error is logged and does not
    /// stop later events.
    pub fn dispatch_animation_events(&self, events: &[css::AnimationEvent]) -> JsResult<()> {
        for event in events {
            if let Err(error) = webapis::dispatch_animation_event_live(
                &self.document,
                event.node,
                event.kind.event_type(),
                &event.animation_name,
                event.elapsed_time,
                &event.pseudo_element,
            ) {
                log::warn!("{} listener failed: {error}", event.kind.event_type());
            }
        }
        webapis::run_window_microtasks(&self.window).map(|_| ())
    }

    /// Fires this document's trusted `window` `unload` event before its
    /// session is discarded.
    ///
    /// The event is delivered at most once for this session, and its
    /// microtasks are drained before the method returns. A browser integration
    /// should call this during document replacement or tab teardown, then
    /// discard the session regardless of a listener error; this engine does
    /// not provide a way to salvage the JavaScript realm or roll back effects
    /// after teardown begins.
    pub fn dispatch_unload(&self) -> JsResult<()> {
        webapis::dispatch_window_unload(&self.window)
    }

    /// Fires a trusted native `keydown` event on this page's Window.
    ///
    /// The returned value is `false` when a handler called `preventDefault()`
    /// or returned `false`; otherwise it is `true`.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_keydown(
        &self,
        key: &str,
        code: &str,
        location: u32,
        ctrl_key: bool,
        shift_key: bool,
        alt_key: bool,
        meta_key: bool,
        repeat: bool,
    ) -> JsResult<bool> {
        let allowed = dispatch_window_keydown(
            &self.window,
            key,
            code,
            location,
            ctrl_key,
            shift_key,
            alt_key,
            meta_key,
            repeat,
        )?;
        webapis::run_window_microtasks(&self.window)?;
        webapis::run_window_hashchange_events(&self.window)?;
        Ok(allowed)
    }

    /// Fires a trusted native `keyup` event on this page's Window.
    ///
    /// The returned value is `false` when a handler called `preventDefault()`
    /// or returned `false`; otherwise it is `true`.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_keyup(
        &self,
        key: &str,
        code: &str,
        location: u32,
        ctrl_key: bool,
        shift_key: bool,
        alt_key: bool,
        meta_key: bool,
        repeat: bool,
    ) -> JsResult<bool> {
        let allowed = dispatch_window_keyup(
            &self.window,
            key,
            code,
            location,
            ctrl_key,
            shift_key,
            alt_key,
            meta_key,
            repeat,
        )?;
        webapis::run_window_microtasks(&self.window)?;
        webapis::run_window_hashchange_events(&self.window)?;
        Ok(allowed)
    }

    /// Runs this page's elapsed `window.setInterval()` callbacks.
    ///
    /// Call this from the page/event-loop thread. The return value is the
    /// number of interval callbacks delivered during this pump.
    pub fn run_timers(&self) -> JsResult<usize> {
        webapis::run_window_timers(&self.window)
    }

    /// Runs this page's queued microtasks to a stable queue.
    ///
    /// Call this from the page/event-loop thread after a JavaScript task or
    /// other callback completes. Microtasks queued during the checkpoint are
    /// included in the returned count.
    pub fn run_microtasks(&self) -> JsResult<usize> {
        webapis::run_window_microtasks(&self.window)
    }

    /// Runs this page's pending `window.requestAnimationFrame()` callbacks.
    ///
    /// Call this from the page/event-loop thread immediately before presenting
    /// a frame. The return value is the number of callbacks delivered.
    pub fn run_animation_frames(&self) -> JsResult<usize> {
        webapis::run_window_animation_frames(&self.window)
    }

    /// The document's current `document.readyState`. A session returned by
    /// the `open_*` methods has finished loading, so this is
    /// [`webapis::DocumentReadyState::Complete`].
    pub fn ready_state(&self) -> webapis::DocumentReadyState {
        self.scripts.lifecycle().ready_state()
    }

    /// Runs one turn of this page's event loop: inserted scripts whose
    /// download finished, due `setTimeout`/`setInterval` callbacks, queued
    /// `postMessage` deliveries, and, when a frame is due (every
    /// [`ANIMATION_FRAME_INTERVAL`]), `requestAnimationFrame` callbacks. Each
    /// task is followed by a microtask checkpoint.
    ///
    /// Call this from the page/event-loop thread whenever
    /// [`Self::next_task_deadline`] has passed. It never blocks. Returns the
    /// number of tasks run, so callers can skip relayout when it is zero.
    /// Static local documents never run tasks.
    pub fn run_pending_tasks(&self) -> JsResult<usize> {
        if self.static_document {
            return Ok(0);
        }
        let mut ran = self.scripts.run_ready();
        if let Some(subresources) = &self.subresources {
            subresources.reconcile();
            ran += subresources.run_ready();
        }
        ran += webapis::run_window_timers(&self.window)?;
        ran += webapis::run_window_messages(&self.window)?;
        let now = std::time::Instant::now();
        if self.animation_frame_due(now).is_some_and(|due| due <= now) {
            *self
                .last_animation_frame
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(now);
            ran += webapis::run_window_animation_frames(&self.window)?;
        }
        ran += webapis::run_window_hashchange_events(&self.window)?;
        webapis::run_window_microtasks(&self.window)?;
        if ran > 0 {
            self.scripts.mark_markup_scripts_started();
        }
        if let Some(subresources) = &self.subresources {
            subresources.reconcile();
        }
        Ok(ran)
    }

    /// When the page next has a task for [`Self::run_pending_tasks`], or
    /// `None` when nothing is scheduled: no timers, animation frame
    /// callbacks, or script downloads.
    ///
    /// The result may already have passed. While an inserted script is
    /// downloading, the deadline is at most a few milliseconds away so a
    /// sleeping event loop notices the download finishing.
    pub fn next_task_deadline(&self) -> Option<std::time::Instant> {
        if self.static_document {
            return None;
        }
        // Notice links and images the last task changed.
        if let Some(subresources) = &self.subresources {
            subresources.reconcile();
        }
        let now = std::time::Instant::now();
        let timer = webapis::window_next_timer_delay(&self.window).map(|delay| now + delay);
        let subresources_ready = self
            .subresources
            .as_ref()
            .is_some_and(subresources::SubresourceLoader::has_ready);
        let subresources_in_flight = self
            .subresources
            .as_ref()
            .is_some_and(subresources::SubresourceLoader::in_flight);
        let scripts = if self.scripts.has_ready() || subresources_ready {
            Some(now)
        } else if self.scripts.in_flight() || subresources_in_flight {
            Some(now + SCRIPT_DOWNLOAD_POLL)
        } else {
            None
        };
        [timer, self.animation_frame_due(now), scripts]
            .into_iter()
            .flatten()
            .min()
    }

    /// Runs the event loop on the calling thread until no task is scheduled
    /// or `budget` has elapsed, sleeping between tasks. Returns the number of
    /// tasks run.
    ///
    /// Headless hosts use this to let a page settle after navigation: timer
    /// chains, animation frames, and inserted scripts get to run. A page
    /// with a repeating interval or animation loop is never idle, so it uses
    /// the whole budget.
    pub fn run_until_idle(&self, budget: Duration) -> JsResult<usize> {
        let end = std::time::Instant::now() + budget;
        let mut ran = 0;
        loop {
            ran += self.run_pending_tasks()?;
            let Some(deadline) = self.next_task_deadline() else {
                break;
            };
            let now = std::time::Instant::now();
            if now >= end {
                break;
            }
            let wake = deadline.min(end);
            if wake > now {
                if self.scripts.in_flight() {
                    self.scripts
                        .wait_for_download(wake.min(now + SCRIPT_DOWNLOAD_POLL));
                } else {
                    std::thread::sleep(wake - now);
                }
            }
        }
        Ok(ran)
    }

    /// When the next animation frame is due, if callbacks are waiting; `now`
    /// when no frame has run yet.
    fn animation_frame_due(&self, now: std::time::Instant) -> Option<std::time::Instant> {
        if !webapis::window_has_animation_frames(&self.window) {
            return None;
        }
        let last = *self
            .last_animation_frame
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(last.map_or(now, |last| last + ANIMATION_FRAME_INTERVAL))
    }
}

struct BootedPage {
    session: PageSession,
    results: Vec<Value>,
}

struct PageInput<'a> {
    html_source: &'a str,
    scripts: Option<&'a [String]>,
    url: Option<&'a str>,
    document_policy: Option<&'a net::DocumentPolicy>,
    /// The response's declared character encoding label, if any.
    character_encoding: Option<&'a str>,
    /// [`Page::stylesheets`], the fixed sheets of a page without
    /// `stylesheet_elements`.
    stylesheets: Option<&'a [String]>,
    /// [`PageResources::stylesheet_elements`].
    stylesheet_elements: Option<&'a [ElementStylesheet]>,
    /// [`PageResources::images`].
    images: Option<Arc<[ImageResource]>>,
}

/// The style context a page is styled for in a `viewport` (CSS pixels,
/// the CSS default when unknown) at `device_pixel_ratio`.
fn page_style_context(
    viewport: Option<ViewportSize>,
    device_pixel_ratio: f64,
) -> css::StyleContext {
    let mut context = css::StyleContext {
        device_pixel_ratio: device_pixel_ratio as f32,
        ..css::StyleContext::default()
    };
    if let Some(viewport) = viewport.filter(|viewport| viewport.width > 0 && viewport.height > 0) {
        context.viewport_width = viewport.width as f32;
        context.viewport_height = viewport.height as f32;
    }
    context
}

/// Attaches the page loader's style sheets to their elements in `document`
/// and returns the elements they belong to.
///
/// `elements` name nodes of the loader's parse of the same HTML, which
/// matches `tree`. An entry whose node is not the expected `<link>` or
/// `<style>` is matched to the next unclaimed element of that kind (and
/// `href`) instead.
fn attach_stylesheets<'a>(
    document: &mut Document,
    tree: &html::HTMLDocument,
    elements: &'a [ElementStylesheet],
) -> Vec<(html::NodeID, &'a ElementStylesheet)> {
    let matches = |node: html::NodeID, sheet: &ElementStylesheet| {
        let Some(html::NodeKind::Element(element)) = tree.get_node(node).map(html::Node::get_kind)
        else {
            return false;
        };
        match &sheet.href {
            Some(href) => {
                element.get_name() == "link"
                    && attribute(element.get_attributes(), "href") == Some(href.as_str())
            }
            None => element.get_name() == "style",
        }
    };
    let mut claimed = std::collections::HashSet::new();
    let mut attached = Vec::with_capacity(elements.len());
    for sheet in elements {
        let expected = html::NodeID::new(sheet.node);
        let node = if !claimed.contains(&expected) && matches(expected, sheet) {
            Some(expected)
        } else {
            (0..tree.get_nodes_count())
                .map(html::NodeID::new)
                .find(|node| !claimed.contains(node) && matches(*node, sheet))
        };
        let Some(node) = node else {
            log::warn!("no element for a loaded style sheet; it does not apply");
            continue;
        };
        claimed.insert(node);
        if let Some(sources) = &sheet.sources {
            document.set_owned_style_sheet(
                node,
                webapis::OwnedStyleSheet {
                    url: sheet.url.clone(),
                    sources: sources.clone(),
                },
            );
        }
        attached.push((node, sheet));
    }
    attached
}

/// Loads the welcome page and resolves its local stylesheet and script links.
pub fn welcome_page() -> Page {
    log::debug!("loading welcome page");
    let controller = request_controller(None);
    let runtime = tokio::runtime::Runtime::new().expect("Tokio runtime should initialize");
    runtime
        .block_on(load_page(&controller, "byui://welcome/page"))
        .expect("welcome page should be available through byui:")
}

/// Longest time the `load` event waits for scripts that page scripts
/// inserted during loading to download and run.
const LOAD_EVENT_SCRIPT_TIMEOUT: Duration = Duration::from_secs(10);

/// How often the event loop checks on script downloads in flight when no
/// other task is due sooner.
const SCRIPT_DOWNLOAD_POLL: Duration = Duration::from_millis(10);

/// Time between animation frames when `requestAnimationFrame` callbacks are
/// waiting: about 60 frames per second.
pub const ANIMATION_FRAME_INTERVAL: Duration = Duration::from_millis(16);

/// A `<script>` element found by the parser, in document order.
struct ParserScript {
    node: html::NodeID,
    src: Option<String>,
    /// The `nonce` attribute, which a CSP `'nonce-…'` source may authorize.
    nonce: Option<String>,
    is_async: bool,
    defer: bool,
    classic: bool,
}

/// Lists the document's `<script>` elements in the order the loader stored
/// their sources in [`Page::scripts`].
fn parser_script_elements(document: &html::HTMLDocument) -> Vec<ParserScript> {
    document
        .get_nodes()
        .iter()
        .enumerate()
        .filter_map(|(index, node)| {
            let html::NodeKind::Element(element) = node.get_kind() else {
                return None;
            };
            if !element.get_name().eq_ignore_ascii_case("script") {
                return None;
            }
            let attributes = element.get_attributes();
            Some(ParserScript {
                node: html::NodeID::new(index),
                src: attribute(attributes, "src").map(str::to_owned),
                nonce: attribute(attributes, "nonce").map(str::to_owned),
                is_async: attribute(attributes, "async").is_some(),
                defer: attribute(attributes, "defer").is_some(),
                classic: matches!(
                    scripts::script_kind(
                        attribute(attributes, "type"),
                        attribute(attributes, "language")
                    ),
                    scripts::ScriptKind::Classic
                ),
            })
        })
        .collect()
}

/// Parser-inserted script indices grouped by when they run.
struct ParserScriptOrder {
    /// Inline and plain external scripts, run while parsing.
    blocking: Vec<usize>,
    /// External `defer` scripts, run after parsing and before
    /// `DOMContentLoaded`.
    deferred: Vec<usize>,
    /// External `async` scripts, run after `DOMContentLoaded`.
    asynchronous: Vec<usize>,
}

impl ParserScriptOrder {
    fn len(&self) -> usize {
        self.blocking.len() + self.deferred.len() + self.asynchronous.len()
    }
}

/// Groups `count` script sources by HTML execution timing. `async` and
/// `defer` apply only to external scripts; non-classic types (modules and
/// data blocks) do not run. Sources without a matching element (hand-built
/// pages) run as blocking scripts.
fn parser_script_order(elements: &[ParserScript], count: usize) -> ParserScriptOrder {
    let mut order = ParserScriptOrder {
        blocking: Vec::new(),
        deferred: Vec::new(),
        asynchronous: Vec::new(),
    };
    for index in 0..count {
        match elements.get(index) {
            Some(element) if !element.classic => {}
            Some(element) if element.src.is_some() && element.is_async => {
                order.asynchronous.push(index);
            }
            Some(element) if element.src.is_some() && element.defer => order.deferred.push(index),
            _ => order.blocking.push(index),
        }
    }
    order
}

fn attribute<'a>(attributes: &'a [html::Attribute], name: &str) -> Option<&'a str> {
    attributes
        .iter()
        .find(|attribute| attribute.get_name() == name)
        .map(|attribute| attribute.get_value().as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use security::{Origin, RendererSecurityContext, StoragePermission};
    use webapis::local_storage::register_local_storage;

    struct TestConsole;

    impl ConsoleSink for TestConsole {
        fn log(&self, _message: &str) {}
    }

    struct TestAlert;

    impl AlertSink for TestAlert {
        fn alert(&self, _message: &str) {}
    }

    #[test]
    fn default_log_file_lives_in_the_data_directory() {
        // Both resolve from the same environment, so they agree whenever the
        // data directory is available.
        if let (Ok(log), Ok(data)) = (default_log_file(), application_data_directory()) {
            assert_eq!(log, data.join("logs").join("browser.log"));
        }
        let help = log_file_help(Some(Path::new("/data/logs/browser.log")));
        assert!(help.contains("/data/logs/browser.log"), "{help}");
        assert!(help.contains("browser.previous.log"), "{help}");
        assert!(log_file_help(None).contains("none"));
    }

    fn storage_context() -> RendererSecurityContext {
        RendererSecurityContext::new(
            Origin::new("https", "example.com", None),
            StoragePermission::Allowed,
        )
    }

    #[test]
    fn welcome_page_resolves_resources_from_html_links() {
        let page = welcome_page();

        assert!(page.html.contains("href=\"style.css\""));
        assert!(page.html.contains("src=\"script.js\""));
        assert!(page.stylesheets[0].contains("background-color"));
        assert!(page.scripts[0].contains("linkTile('tile-ladder')"));
    }

    #[test]
    fn embedded_page_aliases_ignore_query_and_fragment_for_lookup() {
        let controller = request_controller(None);
        let runtime = tokio::runtime::Runtime::new().expect("Tokio runtime should initialize");
        let response = runtime
            .block_on(controller.fetch(Request::get("byui://welcome/index.html?lang=en#top")))
            .expect("embedded page alias should resolve");

        assert_eq!(response.url, "byui://welcome/index.html?lang=en#top");
        let body = runtime.block_on(response.body.bytes()).unwrap();
        assert_eq!(
            response.headers.get("content-length"),
            Some(body.len().to_string())
        );
        assert!(body.starts_with(b"<!doctype"));
    }

    #[test]
    fn embedded_page_head_preserves_metadata_without_a_body() {
        let controller = request_controller(None);
        let runtime = tokio::runtime::Runtime::new().expect("Tokio runtime should initialize");
        let get_response = runtime
            .block_on(controller.fetch(Request::get("byui://welcome/page?lang=en#top")))
            .expect("embedded page GET should resolve");
        let expected_length = get_response
            .headers
            .get("content-length")
            .expect("embedded page GET should expose content length");
        let mut request = Request::get("byui://welcome/page?lang=en#top");
        request
            .set_method(net::Method::HEAD)
            .expect("GET can become HEAD");

        let response = runtime
            .block_on(controller.fetch(request))
            .expect("embedded page HEAD should resolve");

        assert_eq!(response.status, 200);
        assert_eq!(
            response.headers.get("content-length"),
            Some(expected_length)
        );
        assert!(response.body.is_null());
        assert!(runtime.block_on(response.body.bytes()).unwrap().is_empty());
    }

    #[test]
    fn page_session_scroll_y_tracks_the_live_window_offset() {
        let page = Page {
            url: "https://example.com/scroll".into(),
            html: "<main>content</main>".into(),
            stylesheets: Vec::new(),
            scripts: Vec::new(),
            resources: Default::default(),
        };
        let runtime = BrowserRuntime::in_memory();
        let controller = request_controller(None);
        let mut session = runtime
            .open_page_with_viewport(
                &page,
                Arc::new(TestConsole),
                Arc::new(TestAlert),
                controller,
                storage_context(),
                1.0,
                ViewportSize {
                    width: 800,
                    height: 600,
                },
            )
            .expect("page session should open");

        assert_eq!(
            session
                .realm
                .evaluate_script("window.scrollY === 0 && window.pageYOffset === 0"),
            Ok(Value::Boolean(true))
        );
        session
            .realm
            .evaluate_script(
                "var scrollEvents = 0; var scrollMetadata = null; \
                 window.onscroll = (event) => { scrollEvents++; scrollMetadata = [event.type, \
                 event.target, event.currentTarget, event.bubbles, event.cancelable]; }",
            )
            .unwrap();
        session.set_scroll_y(123.5);
        assert_eq!(
            session.realm.evaluate_script(
                "window.scrollY === 123.5 && window.pageYOffset === 123.5 && \
                     scrollEvents === 1 && scrollMetadata[0] === 'scroll' && \
                     scrollMetadata[1] === window && scrollMetadata[2] === window && \
                     !scrollMetadata[3] && !scrollMetadata[4]",
            ),
            Ok(Value::Boolean(true))
        );
        session.set_scroll_y(123.5);
        assert_eq!(
            session.realm.evaluate_script("scrollEvents === 1"),
            Ok(Value::Boolean(true))
        );
        assert_eq!(
            session.realm.evaluate_script(
                "window.scrollY = 1; window.pageYOffset = 1; window.scrollY === 123.5 && window.pageYOffset === 123.5",
            ),
            Ok(Value::Boolean(true))
        );
    }

    #[test]
    fn unknown_embedded_page_routes_fail_without_a_fallback() {
        let controller = request_controller(None);
        let runtime = tokio::runtime::Runtime::new().expect("Tokio runtime should initialize");
        let error = runtime
            .block_on(controller.fetch(Request::get("byui://missing/page")))
            .expect_err("unknown embedded routes must fail");

        assert!(matches!(
            error,
            net::RequestError::Provider {
                provider: "byui page",
                kind: net::ProviderErrorKind::ResourceMissing
            }
        ));
    }

    #[test]
    fn runtime_connects_persistent_storage_to_the_local_storage_binding() {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("byui-browser-runtime-{suffix}"));

        let first_runtime = BrowserRuntime::open(&root).expect("storage should open");
        let mut first_realm = Realm::new();
        register_local_storage(
            &mut first_realm,
            Arc::clone(&first_runtime.storage),
            storage_context(),
        )
        .expect("localStorage should register");
        assert_eq!(
            first_realm.call_global(
                "localStorage.setItem",
                &[Value::String("name".into()), Value::String("Nestor".into()),],
            ),
            Ok(Value::Undefined)
        );
        drop(first_runtime);

        let second_runtime = BrowserRuntime::open(&root).expect("storage should reopen");
        let mut second_realm = Realm::new();
        register_local_storage(
            &mut second_realm,
            Arc::clone(&second_runtime.storage),
            storage_context(),
        )
        .expect("localStorage should register after restart");
        assert_eq!(
            second_realm.call_global("localStorage.getItem", &[Value::String("name".into())],),
            Ok(Value::String("Nestor".into()))
        );

        std::fs::remove_dir_all(root).expect("test storage directory should be removable");
    }
}
