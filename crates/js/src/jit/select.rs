//! Choosing the optimized backend for a production engine.
//!
//! Nothing runs optimized code unless the embedder asks. A [`BackendRequest`]
//! states the ask; [`select_backend`] answers with the backend (if any) and a
//! [`BackendReport`] that says what was chosen and, when the answer is "no
//! native execution", exactly why. Selection never fails the engine: every
//! unavailable case yields no backend, so functions keep running in the VM.
//!
//! ```text
//! BackendRequest --select_backend--> (Option<backend>, BackendReport)
//!   Disabled                          none, reason: not requested
//!   Auto                              best supported target, else none + reason
//!   Target(t)                         that target, else none + reason
//! ```
//!
//! The environment variable [`BACKEND_ENV`] (`BYUI_JS_BACKEND`) is the
//! documented switch for processes that do not configure this in code; see
//! [`BackendRequest::from_env`].

use super::engine::{JitEngine, OptimizedBackend, TierPolicy};
use super::native::{BackendError, NativeBackend, TargetArch};
use std::fmt;
use std::sync::Arc;

/// The environment variable [`BackendRequest::from_env`] reads.
///
/// Values (case-insensitive): `off` (or unset/empty), `auto`, `portable`,
/// `x86_64`, `aarch64`.
pub const BACKEND_ENV: &str = "BYUI_JS_BACKEND";

/// What the embedder wants from the optimized tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BackendRequest {
    /// Run everything in the baseline VM. The default.
    #[default]
    Disabled,
    /// Use the best target this build supports on this host, or the VM if
    /// there is none.
    Auto,
    /// Use exactly this target, or the VM if it is unavailable. This is how a
    /// deployment states a requirement: asking for [`TargetArch::X86_64`]
    /// reports [`BackendError::UnsupportedTarget`] until a machine-code
    /// adapter exists, instead of silently using something else.
    Target(TargetArch),
}

impl BackendRequest {
    /// Parses one of the [`BACKEND_ENV`] values. `None` if unrecognized.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "off" | "none" | "disabled" | "vm" => Some(Self::Disabled),
            "auto" | "on" => Some(Self::Auto),
            "portable" => Some(Self::Target(TargetArch::Portable)),
            "x86_64" | "x86-64" | "amd64" => Some(Self::Target(TargetArch::X86_64)),
            "aarch64" | "arm64" => Some(Self::Target(TargetArch::Aarch64)),
            _ => None,
        }
    }

    /// Reads [`BACKEND_ENV`]. Unset means [`BackendRequest::Disabled`]; an
    /// unrecognized value is logged as a warning and also means
    /// [`BackendRequest::Disabled`], so a typo can never turn optimization
    /// on.
    pub fn from_env() -> Self {
        match std::env::var(BACKEND_ENV) {
            Err(_) => Self::Disabled,
            Ok(value) => Self::parse(&value).unwrap_or_else(|| {
                log::warn!("ignoring unrecognized {BACKEND_ENV}={value:?}");
                Self::Disabled
            }),
        }
    }
}

/// Why a [`BackendReport`] has no backend.
#[derive(Debug, Clone, PartialEq)]
pub enum Unavailable {
    /// The embedder did not ask for one ([`BackendRequest::Disabled`]).
    NotRequested,
    /// The backend could not be created.
    Backend(BackendError),
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRequested => f.write_str("optimized execution was not requested"),
            Self::Backend(error) => error.fmt(f),
        }
    }
}

/// The outcome of [`select_backend`]: what ran and why.
#[derive(Debug, Clone, PartialEq)]
pub struct BackendReport {
    /// What was asked for.
    pub requested: BackendRequest,
    /// The target in use, or `None` when functions run in the VM.
    pub selected: Option<TargetArch>,
    /// Why there is no backend; `None` exactly when `selected` is `Some`.
    pub unavailable: Option<Unavailable>,
}

impl BackendReport {
    /// Whether hot functions can execute compiled code.
    pub fn is_active(&self) -> bool {
        self.selected.is_some()
    }

    /// One line for logs and bug reports.
    pub fn diagnosis(&self) -> String {
        match (&self.selected, &self.unavailable) {
            (Some(target), _) => format!("optimized execution active (target {target:?})"),
            (None, Some(why)) => format!(
                "optimized execution unavailable (requested {:?}): {why}; running the baseline VM",
                self.requested
            ),
            (None, None) => "optimized execution unavailable".to_owned(),
        }
    }
}

fn candidates(request: BackendRequest) -> Vec<TargetArch> {
    match request {
        BackendRequest::Disabled => Vec::new(),
        BackendRequest::Target(target) => vec![target],
        // Machine-code targets come first so a future adapter is preferred
        // automatically; today only the portable image is supported.
        BackendRequest::Auto => vec![TargetArch::host(), TargetArch::Portable],
    }
}

/// Resolves `request` to a backend, or to the reason there is none.
///
/// For [`BackendRequest::Auto`] the first supported candidate wins; if none
/// is supported the report carries the error for the host's own target
/// (usually [`BackendError::UnsupportedTarget`]), the most useful one to see.
pub fn select_backend(request: BackendRequest) -> (Option<NativeBackend>, BackendReport) {
    let mut first_error = None;
    for target in candidates(request) {
        match NativeBackend::new(target) {
            Ok(backend) => {
                log::info!("optimized execution: target {target:?}");
                return (
                    Some(backend),
                    BackendReport {
                        requested: request,
                        selected: Some(target),
                        unavailable: None,
                    },
                );
            }
            Err(error) => {
                log::debug!("target {target:?} unavailable: {error}");
                first_error.get_or_insert(error);
            }
        }
    }
    let unavailable = match first_error {
        Some(error) => Unavailable::Backend(error),
        None => Unavailable::NotRequested,
    };
    let report = BackendReport {
        requested: request,
        selected: None,
        unavailable: Some(unavailable),
    };
    log::info!("{}", report.diagnosis());
    (None, report)
}

impl JitEngine {
    /// Builds an engine whose optimized backend is chosen by `request`, and
    /// the report of what was chosen. With no backend available the engine
    /// is [`JitEngine::new`]: it profiles and compiles IR but runs the VM.
    pub fn with_requested_backend(
        policy: TierPolicy,
        request: BackendRequest,
    ) -> (Self, BackendReport) {
        let (backend, report) = select_backend(request);
        let engine = match backend {
            Some(backend) => {
                Self::with_backend(policy, Arc::new(backend) as Arc<dyn OptimizedBackend>)
            }
            None => Self::new(policy),
        };
        (engine, report)
    }
}
