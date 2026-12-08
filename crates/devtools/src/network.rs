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

/// Details subtab available for a selected request in the Network panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestDetailsTab {
    /// Request summary and request/response headers.
    Headers,
    /// A concise preview of the captured response body.
    Preview,
    /// The captured response payload and transfer size.
    Response,
    /// Cookie request and response header fields.
    Cookies,
    /// Queue, response-header, transfer, and total timing.
    Timing,
}

impl RequestDetailsTab {
    /// Tabs in the order shown beside a selected request.
    pub const ALL: [Self; 5] = [
        Self::Headers,
        Self::Preview,
        Self::Response,
        Self::Cookies,
        Self::Timing,
    ];

    /// Short tab title for the Network details pane.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Headers => "Headers",
            Self::Preview => "Preview",
            Self::Response => "Response",
            Self::Cookies => "Cookies",
            Self::Timing => "Timing",
        }
    }
}

/// Summary fields for the General section of a request's Headers view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestSummary<'a> {
    /// HTTP method.
    pub method: &'a str,
    /// Redacted request URL.
    pub url: &'a str,
    /// Response status, when one was received.
    pub status: Option<u16>,
    /// Response reason phrase, when available.
    pub status_text: Option<&'a str>,
    /// Total request duration in milliseconds.
    pub duration_ms: u64,
    /// Response size in bytes, when known.
    pub response_size: Option<usize>,
    /// Error text for a failed request.
    pub failure: Option<&'a str>,
}

/// Timing values for the Timing details tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestTiming {
    /// Time spent waiting for the scheduler, when measured.
    pub queue_ms: Option<u64>,
    /// Time from transport start until response headers, when measured.
    pub headers_ms: Option<u64>,
    /// Remaining transfer and processing time after queue and header wait.
    pub transfer_ms: Option<u64>,
    /// Total request duration.
    pub total_ms: u64,
}

/// A Cookie or Set-Cookie header displayed in the Cookies details tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CookieHeader<'a> {
    /// Header name, preserving its recorded spelling.
    pub name: &'a str,
    /// Header value. Credential-bearing values are redacted at capture time.
    pub value: &'a str,
}

/// Structured content for one Network request details subtab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestDetailsSection<'a> {
    /// General request information and captured headers.
    Headers {
        /// General request summary.
        summary: RequestSummary<'a>,
        /// Captured request headers.
        request_headers: &'a [(String, String)],
        /// Captured response headers.
        response_headers: &'a [(String, String)],
    },
    /// Short response-body preview, if one was captured.
    Preview {
        /// Captured response text preview.
        body: Option<&'a str>,
    },
    /// Response body details.
    Response {
        /// Captured response text.
        body: Option<&'a str>,
        /// Full response size in bytes, when known.
        size: Option<usize>,
    },
    /// Cookie header fields, with credential values redacted at capture time.
    Cookies {
        /// Request Cookie headers.
        request: Vec<CookieHeader<'a>>,
        /// Response Set-Cookie headers.
        response: Vec<CookieHeader<'a>>,
    },
    /// Request timing breakdown.
    Timing(RequestTiming),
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

    /// Builds the structured details content for `tab`.
    pub fn details_for(&self, tab: RequestDetailsTab) -> RequestDetailsSection<'_> {
        match tab {
            RequestDetailsTab::Headers => RequestDetailsSection::Headers {
                summary: RequestSummary {
                    method: &self.method,
                    url: &self.url,
                    status: self.status,
                    status_text: self.status_text.as_deref(),
                    duration_ms: self.duration_ms,
                    response_size: self.response_size,
                    failure: self.failure.as_deref(),
                },
                request_headers: &self.request_headers,
                response_headers: &self.response_headers,
            },
            RequestDetailsTab::Preview => RequestDetailsSection::Preview {
                body: self.response_payload.as_deref(),
            },
            RequestDetailsTab::Response => RequestDetailsSection::Response {
                body: self.response_payload.as_deref(),
                size: self.response_size,
            },
            RequestDetailsTab::Cookies => RequestDetailsSection::Cookies {
                request: self
                    .request_headers
                    .iter()
                    .filter(|(name, _)| name.eq_ignore_ascii_case("cookie"))
                    .map(|(name, value)| CookieHeader { name, value })
                    .collect(),
                response: self
                    .response_headers
                    .iter()
                    .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
                    .map(|(name, value)| CookieHeader { name, value })
                    .collect(),
            },
            RequestDetailsTab::Timing => {
                let transfer_ms = self
                    .queue_ms
                    .zip(self.headers_ms)
                    .map(|(queue, headers)| self.duration_ms.saturating_sub(queue + headers));
                RequestDetailsSection::Timing(RequestTiming {
                    queue_ms: self.queue_ms,
                    headers_ms: self.headers_ms,
                    transfer_ms,
                    total_ms: self.duration_ms,
                })
            }
        }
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
