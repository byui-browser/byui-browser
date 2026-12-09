//! With the `native-backend` feature off, selection reports why and every
//! function runs in the VM. Compiled only for `--no-default-features`.
#![cfg(not(feature = "native-backend"))]

use js::jit::{BackendError, BackendRequest, TargetArch, Unavailable, select_backend};

#[test]
fn every_request_reports_the_feature_is_disabled() {
    for request in [
        BackendRequest::Auto,
        BackendRequest::Target(TargetArch::Portable),
    ] {
        let (backend, report) = select_backend(request);
        assert!(backend.is_none());
        assert_eq!(
            report.unavailable,
            Some(Unavailable::Backend(BackendError::FeatureDisabled))
        );
        assert!(report.diagnosis().contains("native-backend"));
    }
}
