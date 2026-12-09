//! Redaction helpers for network metadata exposed to diagnostics observers.

use super::Headers;

pub(crate) fn headers(headers: &Headers) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| redact(name.as_str(), value))
        .collect()
}

pub(crate) fn raw_headers(headers: &http::HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| redact(name.as_str(), value.to_owned()))
        })
        .collect()
}

fn redact(name: &str, value: String) -> (String, String) {
    let sensitive = matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization" | "proxy-authorization" | "cookie" | "set-cookie" | "x-api-key"
    );
    (
        name.to_owned(),
        if sensitive {
            "<redacted>".to_owned()
        } else {
            value
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_headers_redact_credentials_and_keep_safe_fields() {
        let headers = Headers::try_from_strings([
            ("authorization", "Bearer secret"),
            ("content-type", "application/json"),
        ])
        .unwrap();
        let captured = super::headers(&headers);
        assert!(captured.contains(&("authorization".into(), "<redacted>".into())));
        assert!(captured.contains(&("content-type".into(), "application/json".into())));

        let raw = http::HeaderMap::from_iter([
            (
                http::header::SET_COOKIE,
                http::HeaderValue::from_static("sid=secret"),
            ),
            (
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static("text/html"),
            ),
        ]);
        let captured = raw_headers(&raw);
        assert!(captured.contains(&("set-cookie".into(), "<redacted>".into())));
        assert!(captured.contains(&("content-type".into(), "text/html".into())));
    }
}
