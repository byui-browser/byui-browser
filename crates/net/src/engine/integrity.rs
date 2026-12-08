//! Bounded Subresource Integrity parsing and response verification.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use futures_util::StreamExt;
use sha2::{Digest, Sha256, Sha384, Sha512};

use crate::{
    RequestError,
    api::{body::Body, request::Request, response::InternalResponse},
    engine::RequestController,
};

/// One supported digest parsed from request integrity metadata.
#[derive(Clone, Debug)]
pub(crate) struct IntegrityDigest {
    algorithm: IntegrityAlgorithm,
    value: Vec<u8>,
}

/// Supported hash algorithms, ordered by digest strength.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum IntegrityAlgorithm {
    Sha256,
    Sha384,
    Sha512,
}

impl IntegrityAlgorithm {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "sha256" => Some(Self::Sha256),
            "sha384" => Some(Self::Sha384),
            "sha512" => Some(Self::Sha512),
            _ => None,
        }
    }

    fn digest(self, bytes: &[u8]) -> Vec<u8> {
        match self {
            Self::Sha256 => Sha256::digest(bytes).to_vec(),
            Self::Sha384 => Sha384::digest(bytes).to_vec(),
            Self::Sha512 => Sha512::digest(bytes).to_vec(),
        }
    }

    fn length(self) -> usize {
        match self {
            Self::Sha256 => 32,
            Self::Sha384 => 48,
            Self::Sha512 => 64,
        }
    }
}

/// Parses the supported integrity metadata subset before network work begins.
pub(crate) fn parse_integrity(value: &str) -> Result<Vec<IntegrityDigest>, RequestError> {
    let mut digests = Vec::new();
    for token in value.split_ascii_whitespace() {
        if token.contains('?') {
            return Err(RequestError::IntegrityMetadata);
        }
        let (algorithm, encoded) = token
            .split_once('-')
            .ok_or(RequestError::IntegrityMetadata)?;
        let algorithm =
            IntegrityAlgorithm::parse(algorithm).ok_or(RequestError::IntegrityMetadata)?;
        let decoded = STANDARD
            .decode(encoded)
            .map_err(|_| RequestError::IntegrityMetadata)?;
        if decoded.len() != algorithm.length() {
            return Err(RequestError::IntegrityMetadata);
        }
        digests.push(IntegrityDigest {
            algorithm,
            value: decoded,
        });
    }
    if digests.is_empty() {
        return Err(RequestError::IntegrityMetadata);
    }
    Ok(digests)
}

impl RequestController {
    /// Buffers and verifies an integrity-protected response before exposure.
    ///
    /// This deliberately trades streaming for fail-closed delivery: callers
    /// cannot observe a successful body that later fails its digest.
    pub(crate) async fn verify_response_integrity(
        &self,
        request: &Request,
        response: &mut InternalResponse,
    ) -> Result<(), RequestError> {
        let Some(metadata) = request.integrity() else {
            return Ok(());
        };
        let digests = parse_integrity(metadata)?;
        let limit = self.inner.max_integrity_body_size;
        if response
            .body
            .length()
            .is_some_and(|length| length > limit as u64)
        {
            return Err(RequestError::IntegrityBodyTooLarge { limit });
        }

        let mut body = std::mem::replace(&mut response.body, Body::null());
        let mut bytes = Vec::new();
        while let Some(chunk) = body.next().await {
            let chunk = chunk?;
            if bytes.len().saturating_add(chunk.len()) > limit {
                return Err(RequestError::IntegrityBodyTooLarge { limit });
            }
            bytes.extend_from_slice(&chunk);
        }

        let Some(strongest) = digests.iter().map(|digest| digest.algorithm).max() else {
            return Err(RequestError::IntegrityMetadata);
        };
        if !digests
            .iter()
            .filter(|digest| digest.algorithm == strongest)
            .any(|digest| strongest.digest(&bytes) == digest.value)
        {
            return Err(RequestError::IntegrityMismatch);
        }

        let mut verified =
            Body::once_bytes_with_signal(Bytes::from(bytes), request.signal().clone());
        verified.set_response_metadata(&response.headers, None);
        response.body = verified;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use futures_util::stream;
    use reqwest::{StatusCode, header::HeaderMap};

    use super::*;

    #[test]
    fn parses_supported_metadata_and_rejects_invalid_values() {
        assert_eq!(
            parse_integrity("sha256-LPJNul+wow4m6Dsqxbning3tHc8V3qzMe4GiBfG2ZK4=")
                .unwrap()
                .len(),
            1
        );
        for value in ["", "sha1-deadbeef", "sha256-not-base64!", "sha256-AA=="] {
            assert!(matches!(
                parse_integrity(value),
                Err(RequestError::IntegrityMetadata)
            ));
        }
    }

    #[test]
    fn aborted_or_failed_body_cannot_pass_integrity_verification() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let controller = RequestController::builder(crate::Config::default())
            .build()
            .unwrap();
        let mut request = crate::Request::get("https://example.test/resource");
        request.set_integrity(Some(
            "sha256-LPJNul+wow4m6Dsqxbning3tHc8V3qzMe4GiBfG2ZK4=".into(),
        ));

        let abort = crate::AbortController::new();
        request.set_signal(abort.signal());
        let mut aborted = InternalResponse::from_http_parts(
            StatusCode::OK,
            HeaderMap::new(),
            "https://example.test/resource".into(),
            request.context(),
            Body::from_stream_with_signal(stream::pending(), abort.signal()),
            false,
            false,
        );
        abort.abort();
        assert!(matches!(
            runtime.block_on(controller.verify_response_integrity(&request, &mut aborted)),
            Err(RequestError::Aborted)
        ));

        let mut failed = InternalResponse::from_http_parts(
            StatusCode::OK,
            HeaderMap::new(),
            "https://example.test/resource".into(),
            request.context(),
            Body::from_stream(stream::iter([Err(RequestError::Transport(
                "failed".into(),
            ))])),
            false,
            false,
        );
        assert!(matches!(
            runtime.block_on(controller.verify_response_integrity(&request, &mut failed)),
            Err(RequestError::Transport(_))
        ));
    }
}
