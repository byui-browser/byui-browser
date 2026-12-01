//! Typed state for the DevTools Network panel.

/// The broad resource category shown by the Network panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceType {
    Document,
    Stylesheet,
    Script,
    Image,
    Other,
}

/// One completed resource request suitable for rendering in a network table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestEntry {
    /// Redacted request URL.
    pub url: String,
    /// HTTP status, or `None` when the request failed before headers arrived.
    pub status: Option<u16>,
    /// Resource class assigned by the browser loader.
    pub resource_type: ResourceType,
    /// Total time from controller acceptance through response return, in milliseconds.
    pub duration_ms: u64,
    /// Time waiting for a shared transport slot, in milliseconds.
    pub queue_ms: Option<u64>,
    /// Time from transport start until response headers, in milliseconds.
    pub headers_ms: Option<u64>,
    /// HTTP method, when the request source exposed it.
    pub method: String,
    /// Request headers visible to the inspector.
    pub request_headers: Vec<(String, String)>,
    /// Request body preview, when available.
    pub request_payload: Option<String>,
    /// Response reason phrase, when available.
    pub status_text: Option<String>,
    /// Response headers visible to the inspector.
    pub response_headers: Vec<(String, String)>,
    /// Response body preview, when available.
    pub response_payload: Option<String>,
    /// Full response body size in bytes, when available.
    pub response_size: Option<usize>,
    /// Error text when a Fetch API request failed.
    pub failure: Option<String>,
}

impl RequestEntry {
    pub fn new(
        url: impl Into<String>,
        status: Option<u16>,
        resource_type: ResourceType,
        duration_ms: u64,
    ) -> Self {
        Self {
            url: url.into(),
            status,
            resource_type,
            duration_ms,
            queue_ms: None,
            headers_ms: None,
            method: "GET".to_owned(),
            request_headers: Vec::new(),
            request_payload: None,
            status_text: None,
            response_headers: Vec::new(),
            response_payload: None,
            response_size: None,
            failure: None,
        }
    }

    /// Adds measured scheduler-queue and transport-header timings.
    pub fn with_network_timing(mut self, queue_ms: Option<u64>, headers_ms: Option<u64>) -> Self {
        self.queue_ms = queue_ms;
        self.headers_ms = headers_ms;
        self
    }

    /// Adds the request and response details captured for a Fetch API call.
    pub fn with_details(mut self, details: RequestDetails) -> Self {
        self.method = details.method;
        self.request_headers = details.request_headers;
        self.request_payload = details.request_payload;
        self.status_text = details.status_text;
        self.response_headers = details.response_headers;
        self.response_payload = details.response_payload;
        self.response_size = details.response_size;
        self.failure = details.failure;
        self
    }
}

/// Details available for a request initiated by JavaScript `fetch()`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestDetails {
    /// HTTP method.
    pub method: String,
    /// Request headers, with credential values redacted.
    pub request_headers: Vec<(String, String)>,
    /// Truncated request body preview.
    pub request_payload: Option<String>,
    /// Response reason phrase.
    pub status_text: Option<String>,
    /// Response headers, with credential values redacted.
    pub response_headers: Vec<(String, String)>,
    /// Truncated response body preview.
    pub response_payload: Option<String>,
    /// Full response body size in bytes.
    pub response_size: Option<usize>,
    /// Error text when the request failed.
    pub failure: Option<String>,
}

/// Session-local request history for the Network panel.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct NetworkLog {
    entries: Vec<RequestEntry>,
}

impl NetworkLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, entry: RequestEntry) {
        self.entries.push(entry);
    }

    pub fn entries(&self) -> &[RequestEntry] {
        &self.entries
    }

    pub fn entries_of_type(&self, resource_type: ResourceType) -> Vec<&RequestEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.resource_type == resource_type)
            .collect()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::{NetworkLog, RequestEntry, ResourceType};

    #[test]
    fn records_requests_in_completion_order_and_filters_by_type() {
        let mut log = NetworkLog::new();
        log.record(RequestEntry::new(
            "https://example.test/app.js",
            Some(200),
            ResourceType::Script,
            12,
        ));
        log.record(RequestEntry::new(
            "https://example.test/style.css",
            Some(200),
            ResourceType::Stylesheet,
            7,
        ));
        log.record(RequestEntry::new(
            "https://example.test/app.js",
            None,
            ResourceType::Script,
            40,
        ));

        assert_eq!(log.entries().len(), 3);
        assert_eq!(log.entries_of_type(ResourceType::Script).len(), 2);
        assert_eq!(log.entries_of_type(ResourceType::Script)[0].duration_ms, 12);
    }

    #[test]
    fn clear_removes_all_requests() {
        let mut log = NetworkLog::new();
        log.record(RequestEntry::new(
            "byui://welcome",
            Some(200),
            ResourceType::Document,
            1,
        ));
        log.clear();
        assert!(log.entries().is_empty());
    }
}
