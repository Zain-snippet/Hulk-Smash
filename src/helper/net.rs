//! WinHTTP HTTPS JSON transport for Hulk-Smash's own service.
//!
//! Requests use WinHTTP's normal OS certificate validation and bounded
//! timeouts, send `Content-Type: application/json` for POST, and identify the
//! client with [`shared::user_agent`]. Errors are mapped to the bounded result
//! vocabulary used by the tray/overlay status.

use std::ffi::c_void;
use std::fmt;
use std::mem::size_of;
use std::ptr;
use std::sync::Arc;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use windows::Win32::Foundation::GetLastError;
use windows::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTP_PORT, INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
    WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_DISABLE_FEATURE,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts,
};
use windows::core::PCWSTR;

use crate::shared;

const RESOLVE_TIMEOUT_MS: i32 = 5_000;
const CONNECT_TIMEOUT_MS: i32 = 7_000;
const SEND_TIMEOUT_MS: i32 = 10_000;
const RECEIVE_TIMEOUT_MS: i32 = 15_000;
const READ_CHUNK_SIZE: usize = 8 * 1024;
const WINHTTP_DISABLE_REDIRECTS: u32 = 2;

/// HTTP method for a JSON request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
}

impl HttpMethod {
    fn as_wide(self) -> Vec<u16> {
        let method = match self {
            HttpMethod::Get => shared::HTTP_METHOD_GET,
            HttpMethod::Post => shared::HTTP_METHOD_POST,
        };
        method.encode_utf16().chain(std::iter::once(0)).collect()
    }
}

/// Parsed non-error JSON response plus HTTP status code.
#[derive(Debug, Clone, PartialEq)]
pub struct JsonResponse {
    pub status: u16,
    pub body: Value,
}

impl JsonResponse {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn into_typed<T: DeserializeOwned>(self) -> Result<T, NetError> {
        serde_json::from_value(self.body)
            .map_err(|error| NetError::InvalidResponse(error.to_string()))
    }
}

/// Bounded transport/API error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    InvalidUrl(String),
    Transport(String),
    HttpStatus {
        status: u16,
        message: Option<String>,
    },
    InvalidResponse(String),
    ResponseTooLarge {
        limit: usize,
        received: usize,
    },
}

impl NetError {
    /// Maps an error to the observed Hulk-Smash status vocabulary.
    pub fn user_message(&self) -> &'static str {
        match self {
            NetError::InvalidResponse(_) => shared::AUTH_RESULT_INVALID_RESPONSE,
            NetError::InvalidUrl(_)
            | NetError::Transport(_)
            | NetError::HttpStatus { .. }
            | NetError::ResponseTooLarge { .. } => shared::AUTH_RESULT_NETWORK_ERROR,
        }
    }
}

impl fmt::Display for NetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NetError::InvalidUrl(detail) => write!(formatter, "invalid URL: {detail}"),
            NetError::Transport(detail) => write!(formatter, "network error: {detail}"),
            NetError::HttpStatus { status, message } => match message {
                Some(message) => write!(formatter, "HTTP status {status}: {message}"),
                None => write!(formatter, "HTTP status {status}"),
            },
            NetError::InvalidResponse(detail) => write!(formatter, "invalid response: {detail}"),
            NetError::ResponseTooLarge { limit, received } => {
                write!(
                    formatter,
                    "response too large: received {received} bytes, limit {limit}"
                )
            }
        }
    }
}

impl std::error::Error for NetError {}

/// Transport boundary used by account, update, and telemetry services. The
/// production implementation is [`WinHttpTransport`]; tests substitute an
/// in-memory mock Hulk-Smash service or point WinHTTP at a loopback server.
pub trait JsonTransport: Send + Sync {
    fn send_json(
        &self,
        method: HttpMethod,
        url: &str,
        body: Option<&Value>,
    ) -> Result<JsonResponse, NetError>;
}

/// Production WinHTTP transport. It is stateless so instances can be shared
/// across helper worker threads.
#[derive(Debug, Default, Clone, Copy)]
pub struct WinHttpTransport;

impl WinHttpTransport {
    pub fn new() -> Self {
        Self
    }
}

impl JsonTransport for WinHttpTransport {
    fn send_json(
        &self,
        method: HttpMethod,
        url: &str,
        body: Option<&Value>,
    ) -> Result<JsonResponse, NetError> {
        let parsed = ParsedUrl::parse(url)?;
        let serialized_body = match (method, body) {
            (HttpMethod::Post, Some(value)) => Some(
                serde_json::to_vec(value)
                    .map_err(|error| NetError::InvalidResponse(error.to_string()))?,
            ),
            (HttpMethod::Get, Some(_)) => {
                return Err(NetError::InvalidUrl(
                    "GET requests must not include a JSON body".to_owned(),
                ));
            }
            (_, None) => None,
        };

        let agent = wide_null(&shared::user_agent());
        let session = unsafe {
            WinHttpOpen(
                PCWSTR(agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
        if session.is_null() {
            return Err(last_transport_error("WinHttpOpen"));
        }
        let _session = HandleGuard(session);
        unsafe {
            WinHttpSetTimeouts(
                session,
                RESOLVE_TIMEOUT_MS,
                CONNECT_TIMEOUT_MS,
                SEND_TIMEOUT_MS,
                RECEIVE_TIMEOUT_MS,
            )
            .map_err(|error| NetError::Transport(format!("WinHttpSetTimeouts: {error}")))?;
        }

        let host = wide_null(&parsed.host);
        let connection = unsafe { WinHttpConnect(session, PCWSTR(host.as_ptr()), parsed.port, 0) };
        if connection.is_null() {
            return Err(last_transport_error("WinHttpConnect"));
        }
        let _connection = HandleGuard(connection);

        let verb = method.as_wide();
        let path = wide_null(&parsed.path);
        let flags = if parsed.secure {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let request = unsafe {
            WinHttpOpenRequest(
                connection,
                PCWSTR(verb.as_ptr()),
                PCWSTR(path.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                ptr::null(),
                flags,
            )
        };
        if request.is_null() {
            return Err(last_transport_error("WinHttpOpenRequest"));
        }
        let _request = HandleGuard(request);

        // Normal JSON requests are not expected to silently chase redirects;
        // disable them on the request before sending credentials or tokens.
        let disable_redirects: u32 = WINHTTP_DISABLE_REDIRECTS;
        unsafe {
            WinHttpSetOption(
                Some(request),
                WINHTTP_OPTION_DISABLE_FEATURE,
                Some(std::slice::from_raw_parts(
                    (&disable_redirects as *const u32).cast::<u8>(),
                    size_of::<u32>(),
                )),
            )
            .map_err(|error| {
                NetError::Transport(format!("WinHttpSetOption(DISABLE_REDIRECTS): {error}"))
            })?;
        }

        let mut headers = String::from("Accept: application/json\r\n");
        if serialized_body.is_some() {
            headers.push_str("Content-Type: application/json\r\n");
        }
        // WinHTTP requires a null-terminated header string whose declared
        // length excludes the terminator; including it fails with
        // ERROR_INVALID_PARAMETER.
        let headers_wide = wide_null(&headers);
        let headers_slice = &headers_wide[..headers_wide.len() - 1];
        let body_slice = serialized_body.as_deref().unwrap_or(&[]);
        unsafe {
            WinHttpSendRequest(
                request,
                Some(headers_slice),
                if body_slice.is_empty() {
                    None
                } else {
                    Some(body_slice.as_ptr().cast::<c_void>())
                },
                u32::try_from(body_slice.len()).unwrap_or(u32::MAX),
                u32::try_from(body_slice.len()).unwrap_or(u32::MAX),
                0,
            )
            .map_err(|error| NetError::Transport(format!("WinHttpSendRequest: {error}")))?;
            WinHttpReceiveResponse(request, ptr::null_mut())
                .map_err(|error| NetError::Transport(format!("WinHttpReceiveResponse: {error}")))?;
        }

        let status = query_status(request)?;
        let response_bytes = read_response(request)?;
        if (200..300).contains(&status) {
            Ok(JsonResponse {
                status,
                body: parse_response_body(&response_bytes)?,
            })
        } else {
            let message = serde_json::from_slice::<Value>(&response_bytes)
                .ok()
                .and_then(|body| error_message_from_body(&body))
                .or_else(|| {
                    let text = String::from_utf8_lossy(&response_bytes);
                    let trimmed = text.trim();
                    (!trimmed.is_empty()).then(|| trimmed.chars().take(200).collect())
                });
            Err(NetError::HttpStatus { status, message })
        }
    }
}

struct HandleGuard(*mut c_void);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn last_transport_error(operation: &str) -> NetError {
    let code = unsafe { GetLastError() };
    NetError::Transport(format!("{operation} failed with Windows error {}", code.0))
}

fn query_status(request: *mut c_void) -> Result<u16, NetError> {
    let mut status: u32 = 0;
    let mut length = size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut length,
            ptr::null_mut(),
        )
    }
    .map_err(|error| NetError::Transport(format!("WinHttpQueryHeaders: {error}")))?;
    Ok(status.min(u16::MAX as u32) as u16)
}

fn read_response(request: *mut c_void) -> Result<Vec<u8>, NetError> {
    let mut output = Vec::new();
    loop {
        let mut available = 0u32;
        unsafe { WinHttpQueryDataAvailable(request, &mut available) }
            .map_err(|error| NetError::Transport(format!("WinHttpQueryDataAvailable: {error}")))?;
        if available == 0 {
            break;
        }
        let mut chunk = vec![0u8; (available as usize).min(READ_CHUNK_SIZE)];
        let requested = u32::try_from(chunk.len()).unwrap_or(u32::MAX);
        let mut read = 0u32;
        unsafe { WinHttpReadData(request, chunk.as_mut_ptr().cast(), requested, &mut read) }
            .map_err(|error| NetError::Transport(format!("WinHttpReadData: {error}")))?;
        if read == 0 {
            break;
        }
        let count = (read as usize).min(chunk.len());
        if output.len().saturating_add(count) > shared::MAX_JSON_RESPONSE_BYTES {
            return Err(NetError::InvalidResponse(
                "response exceeds the bounded size limit".to_owned(),
            ));
        }
        output.extend_from_slice(&chunk[..count]);
    }
    Ok(output)
}

fn parse_response_body(bytes: &[u8]) -> Result<Value, NetError> {
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(bytes).map_err(|error| NetError::InvalidResponse(error.to_string()))
}

fn error_message_from_body(body: &Value) -> Option<String> {
    for key in ["message", "error", "status"] {
        if let Some(message) = body.get(key).and_then(Value::as_str) {
            if !message.is_empty() {
                return Some(message.to_owned());
            }
        }
    }
    None
}

struct ParsedUrl {
    secure: bool,
    host: String,
    port: u16,
    path: String,
}

impl ParsedUrl {
    fn parse(raw: &str) -> Result<Self, NetError> {
        if raw
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
        {
            return Err(NetError::InvalidUrl(
                "URL contains whitespace or control characters".to_owned(),
            ));
        }
        let (secure, rest) = if let Some(rest) = raw.strip_prefix("https://") {
            (true, rest)
        } else if let Some(rest) = raw.strip_prefix("http://") {
            (false, rest)
        } else {
            return Err(NetError::InvalidUrl(
                "only http:// and https:// URLs are supported".to_owned(),
            ));
        };
        if rest.is_empty() || rest.contains('#') {
            return Err(NetError::InvalidUrl(
                "URL is missing an authority or contains a fragment".to_owned(),
            ));
        }
        let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        if authority.is_empty() || authority.contains('@') {
            return Err(NetError::InvalidUrl("URL authority is invalid".to_owned()));
        }
        let (host, port) = parse_authority(authority, secure)?;
        let path = if authority_end == rest.len() {
            "/".to_owned()
        } else if rest[authority_end..].starts_with('?') {
            format!("/{}", &rest[authority_end..])
        } else {
            rest[authority_end..].to_owned()
        };
        if !path.starts_with('/') {
            return Err(NetError::InvalidUrl(
                "URL path must start with a slash".to_owned(),
            ));
        }
        Ok(Self {
            secure,
            host,
            port,
            path,
        })
    }
}

fn parse_authority(authority: &str, secure: bool) -> Result<(String, u16), NetError> {
    let default_port = if secure {
        INTERNET_DEFAULT_HTTPS_PORT
    } else {
        INTERNET_DEFAULT_HTTP_PORT
    };
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return Err(NetError::InvalidUrl("unterminated IPv6 host".to_owned()));
        };
        let host = &rest[..end];
        let suffix = &rest[end + 1..];
        let port = if suffix.is_empty() {
            default_port
        } else if let Some(port_text) = suffix.strip_prefix(':') {
            parse_port(port_text)?
        } else {
            return Err(NetError::InvalidUrl("invalid IPv6 authority".to_owned()));
        };
        (host.to_owned(), port)
    } else if let Some(colon) = authority.rfind(':') {
        if authority[..colon].contains(':') {
            return Err(NetError::InvalidUrl(
                "IPv6 hosts must be enclosed in brackets".to_owned(),
            ));
        }
        (
            authority[..colon].to_owned(),
            parse_port(&authority[colon + 1..])?,
        )
    } else {
        (authority.to_owned(), default_port)
    };
    if host.is_empty() || host.chars().any(char::is_whitespace) {
        return Err(NetError::InvalidUrl("URL host is invalid".to_owned()));
    }
    Ok((host, port))
}

fn parse_port(text: &str) -> Result<u16, NetError> {
    let port = text
        .parse::<u16>()
        .map_err(|_| NetError::InvalidUrl("invalid URL port".to_owned()))?;
    if port == 0 {
        return Err(NetError::InvalidUrl("URL port must be non-zero".to_owned()));
    }
    Ok(port)
}

/// Joins a configured service base URL with an API path.
pub fn join_url(base_url: &str, path: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if path.starts_with('/') {
        format!("{base}{path}")
    } else {
        format!("{base}/{path}")
    }
}

/// Percent-encodes a query component as UTF-8.
pub fn url_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Client bound to one Hulk-Smash service base URL and transport.
#[derive(Clone)]
pub struct ApiClient {
    base_url: String,
    transport: Arc<dyn JsonTransport>,
}

impl ApiClient {
    pub fn new(base_url: impl Into<String>, transport: Arc<dyn JsonTransport>) -> Self {
        Self {
            base_url: base_url.into(),
            transport,
        }
    }

    /// Production client using WinHTTP and the configured Hulk-Smash service.
    pub fn production() -> Self {
        Self::new(shared::SERVICE_BASE_URL, Arc::new(WinHttpTransport::new()))
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn get_json(&self, path_and_query: &str) -> Result<JsonResponse, NetError> {
        let url = join_url(&self.base_url, path_and_query);
        let response = self.transport.send_json(HttpMethod::Get, &url, None)?;
        ensure_success(response)
    }

    pub fn post_json(&self, path: &str, body: &Value) -> Result<JsonResponse, NetError> {
        let url = join_url(&self.base_url, path);
        let response = self
            .transport
            .send_json(HttpMethod::Post, &url, Some(body))?;
        ensure_success(response)
    }

    pub fn get<T: DeserializeOwned>(&self, path_and_query: &str) -> Result<T, NetError> {
        let response = self.get_json(path_and_query)?;
        serde_json::from_value(response.body)
            .map_err(|error| NetError::InvalidResponse(error.to_string()))
    }

    pub fn post<Request: Serialize, Response: DeserializeOwned>(
        &self,
        path: &str,
        body: &Request,
    ) -> Result<Response, NetError> {
        let value = serde_json::to_value(body)
            .map_err(|error| NetError::InvalidResponse(error.to_string()))?;
        let response = self.post_json(path, &value)?;
        serde_json::from_value(response.body)
            .map_err(|error| NetError::InvalidResponse(error.to_string()))
    }

    /// Downloads raw bytes from an absolute URL over WinHTTP with a bounded size.
    /// The URL must be HTTPS. Returns the response body as `Vec<u8>`.
    pub fn download_bytes(&self, url: &str, max_size: usize) -> Result<Vec<u8>, NetError> {
        let parsed = ParsedUrl::parse(url)?;
        if !parsed.secure {
            return Err(NetError::InvalidUrl(
                "download URLs must use HTTPS".to_owned(),
            ));
        }

        let agent = wide_null(&shared::user_agent());
        let session = unsafe {
            WinHttpOpen(
                PCWSTR(agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
        if session.is_null() {
            return Err(last_transport_error("WinHttpOpen"));
        }
        let _session = HandleGuard(session);
        unsafe {
            WinHttpSetTimeouts(
                session,
                RESOLVE_TIMEOUT_MS,
                CONNECT_TIMEOUT_MS,
                SEND_TIMEOUT_MS,
                RECEIVE_TIMEOUT_MS,
            )
            .map_err(|error| NetError::Transport(format!("WinHttpSetTimeouts: {error}")))?;
        }

        let host = wide_null(&parsed.host);
        let connection = unsafe { WinHttpConnect(session, PCWSTR(host.as_ptr()), parsed.port, 0) };
        if connection.is_null() {
            return Err(last_transport_error("WinHttpConnect"));
        }
        let _connection = HandleGuard(connection);

        let verb = HttpMethod::Get.as_wide();
        let path = wide_null(&parsed.path);
        let flags = WINHTTP_FLAG_SECURE;
        let request = unsafe {
            WinHttpOpenRequest(
                connection,
                PCWSTR(verb.as_ptr()),
                PCWSTR(path.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                ptr::null(),
                flags,
            )
        };
        if request.is_null() {
            return Err(last_transport_error("WinHttpOpenRequest"));
        }
        let _request = HandleGuard(request);

        let disable_redirects: u32 = WINHTTP_DISABLE_REDIRECTS;
        unsafe {
            WinHttpSetOption(
                Some(request),
                WINHTTP_OPTION_DISABLE_FEATURE,
                Some(std::slice::from_raw_parts(
                    (&disable_redirects as *const u32).cast::<u8>(),
                    size_of::<u32>(),
                )),
            )
            .map_err(|error| {
                NetError::Transport(format!("WinHttpSetOption(DISABLE_REDIRECTS): {error}"))
            })?;
        }

        // Same rule as send_json: null-terminated, declared length excludes
        // the terminator.
        let headers_wide = wide_null("Accept: */*\r\n");
        let headers_slice = &headers_wide[..headers_wide.len() - 1];
        unsafe {
            WinHttpSendRequest(request, Some(headers_slice), None, 0, 0, 0)
                .map_err(|error| NetError::Transport(format!("WinHttpSendRequest: {error}")))?;
            WinHttpReceiveResponse(request, ptr::null_mut())
                .map_err(|error| NetError::Transport(format!("WinHttpReceiveResponse: {error}")))?;
        }

        let status = query_status(request)?;
        if !(200..300).contains(&status) {
            let mut err_body = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                let mut available = 0u32;
                unsafe { WinHttpQueryDataAvailable(request, &mut available) }.map_err(|error| {
                    NetError::Transport(format!("WinHttpQueryDataAvailable: {error}"))
                })?;
                if available == 0 {
                    break;
                }
                let requested = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
                let mut read = 0u32;
                unsafe {
                    WinHttpReadData(request, buffer.as_mut_ptr().cast(), requested, &mut read)
                }
                .map_err(|error| NetError::Transport(format!("WinHttpReadData: {error}")))?;
                if read == 0 {
                    break;
                }
                err_body.extend_from_slice(&buffer[..read as usize]);
            }
            let message = String::from_utf8_lossy(&err_body)
                .trim()
                .chars()
                .take(200)
                .collect::<String>();
            return Err(NetError::HttpStatus {
                status,
                message: Some(message),
            });
        }

        let mut output = Vec::new();
        loop {
            let mut available = 0u32;
            unsafe { WinHttpQueryDataAvailable(request, &mut available) }.map_err(|error| {
                NetError::Transport(format!("WinHttpQueryDataAvailable: {error}"))
            })?;
            if available == 0 {
                break;
            }
            let chunk_size = (available as usize)
                .min(READ_CHUNK_SIZE)
                .min(max_size.saturating_sub(output.len()));
            if chunk_size == 0 {
                break;
            }
            let mut chunk = vec![0u8; chunk_size];
            let requested = u32::try_from(chunk.len()).unwrap_or(u32::MAX);
            let mut read = 0u32;
            unsafe { WinHttpReadData(request, chunk.as_mut_ptr().cast(), requested, &mut read) }
                .map_err(|error| NetError::Transport(format!("WinHttpReadData: {error}")))?;
            if read == 0 {
                break;
            }
            let count = (read as usize).min(chunk.len());
            if output.len().saturating_add(count) > max_size {
                return Err(NetError::ResponseTooLarge {
                    limit: max_size,
                    received: output.len() + count,
                });
            }
            output.extend_from_slice(&chunk[..count]);
        }
        Ok(output)
    }
}

fn ensure_success(response: JsonResponse) -> Result<JsonResponse, NetError> {
    if response.is_success() {
        Ok(response)
    } else {
        let message = error_message_from_body(&response.body);
        Err(NetError::HttpStatus {
            status: response.status,
            message,
        })
    }
}

fn wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_join_and_query_encoding_are_bounded() {
        assert_eq!(
            join_url("https://api.hulk-smash.invalid/", "/api/app/challenge"),
            "https://api.hulk-smash.invalid/api/app/challenge"
        );
        assert_eq!(
            join_url("http://127.0.0.1:8080", "api/telemetry"),
            "http://127.0.0.1:8080/api/telemetry"
        );
        assert_eq!(url_encode("0.1.0+win x"), "0.1.0%2Bwin%20x");
    }

    #[test]
    fn parsed_url_extracts_scheme_host_port_and_path() {
        let http = ParsedUrl::parse("http://127.0.0.1:8123/api/update/manifest?x=1").unwrap();
        assert!(!http.secure);
        assert_eq!(http.host, "127.0.0.1");
        assert_eq!(http.port, 8123);
        assert_eq!(http.path, "/api/update/manifest?x=1");

        let https = ParsedUrl::parse("https://api.hulk-smash.invalid").unwrap();
        assert!(https.secure);
        assert_eq!(https.host, "api.hulk-smash.invalid");
        assert_eq!(https.port, 443);
        assert_eq!(https.path, "/");

        let ipv6 = ParsedUrl::parse("http://[::1]:9000/health").unwrap();
        assert_eq!(ipv6.host, "::1");
        assert_eq!(ipv6.port, 9000);
    }

    #[test]
    fn invalid_urls_are_rejected() {
        for url in [
            "ftp://example.invalid/",
            "https://",
            "https://user:pw@example.invalid/",
            "https://example.invalid/#fragment",
            "https://example.invalid:0/",
            "https://example.invalid/\r\n",
        ] {
            assert!(
                ParsedUrl::parse(url).is_err(),
                "expected rejection: {url:?}"
            );
        }
    }

    #[test]
    fn error_messages_map_to_observed_status_vocabulary() {
        assert_eq!(
            NetError::Transport("offline".to_owned()).user_message(),
            shared::AUTH_RESULT_NETWORK_ERROR
        );
        assert_eq!(
            NetError::InvalidResponse("bad json".to_owned()).user_message(),
            shared::AUTH_RESULT_INVALID_RESPONSE
        );
    }

    struct LoopbackServer {
        port: u16,
        received: std::sync::mpsc::Receiver<String>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl LoopbackServer {
        fn start(response_status: &'static str, response_body: &'static str) -> Self {
            use std::io::{Read, Write};
            use std::net::TcpListener;

            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            let port = listener.local_addr().unwrap().port();
            let (sender, received) = std::sync::mpsc::channel();
            let handle = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept request");
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                let header_end = loop {
                    let read = stream.read(&mut buffer).expect("read request");
                    if read == 0 {
                        break None;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    if let Some(index) = request.windows(4).position(|window| window == b"\r\n\r\n")
                    {
                        break Some(index + 4);
                    }
                };
                let header_end = header_end.expect("request headers");
                let headers_text = String::from_utf8_lossy(&request[..header_end]).into_owned();
                let content_length = headers_text
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while request.len() < header_end + content_length {
                    let read = stream.read(&mut buffer).expect("read body");
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                }
                let _ = sender.send(String::from_utf8_lossy(&request).into_owned());
                let response = format!(
                    "HTTP/1.1 {response_status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                    response_body.len()
                );
                stream
                    .write_all(response.as_bytes())
                    .expect("write response");
                stream.flush().unwrap();
            });
            Self {
                port,
                received,
                handle: Some(handle),
            }
        }

        fn join(mut self) -> String {
            if let Some(handle) = self.handle.take() {
                handle.join().expect("server join");
            }
            self.received.try_recv().expect("captured request")
        }
    }

    impl Drop for LoopbackServer {
        fn drop(&mut self) {
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    #[test]
    fn winhttp_get_and_post_use_expected_headers_and_json() {
        let server = LoopbackServer::start("200 OK", r#"{"ok":true}"#);
        let url = format!(
            "http://127.0.0.1:{}/api/update/manifest?platform=windows&version=0.1.0",
            server.port
        );
        let transport = WinHttpTransport::new();
        let response = transport
            .send_json(HttpMethod::Get, &url, None)
            .expect("GET over WinHTTP");
        assert_eq!(response.status, 200);
        assert_eq!(response.body["ok"], true);
        let request = server.join();
        let request_lower = request.to_ascii_lowercase();
        assert!(
            request.starts_with("GET /api/update/manifest?platform=windows&version=0.1.0 HTTP/1.1")
        );
        assert!(request_lower.contains(&format!(
            "user-agent: {}",
            shared::user_agent().to_ascii_lowercase()
        )));
        assert!(request_lower.contains("accept: application/json"));
        assert!(!request_lower.contains("content-type:"));

        let server = LoopbackServer::start("201 Created", r#"{"accepted":1}"#);
        let url = format!("http://127.0.0.1:{}/api/telemetry", server.port);
        let body = serde_json::json!({"events": [{"name": "app_launch", "timestamp_ms": 1}]});
        let response = transport
            .send_json(HttpMethod::Post, &url, Some(&body))
            .expect("POST over WinHTTP");
        assert_eq!(response.status, 201);
        assert_eq!(response.body["accepted"], 1);
        let request = server.join();
        let request_lower = request.to_ascii_lowercase();
        assert!(request.starts_with("POST /api/telemetry HTTP/1.1"));
        assert!(request_lower.contains("content-type: application/json"));
        assert!(request_lower.contains(&format!(
            "user-agent: {}",
            shared::user_agent().to_ascii_lowercase()
        )));
        let (_, sent_body) = request.split_once("\r\n\r\n").expect("request body");
        let sent_json: Value = serde_json::from_str(sent_body).expect("JSON body");
        assert_eq!(sent_json, body);
    }

    #[test]
    fn winhttp_maps_http_and_protocol_errors() {
        let transport = WinHttpTransport::new();
        let server = LoopbackServer::start("403 Forbidden", r#"{"error":"payment_required"}"#);
        let url = format!("http://127.0.0.1:{}/api/app/validate-session", server.port);
        let error = transport
            .send_json(HttpMethod::Post, &url, Some(&serde_json::json!({})))
            .unwrap_err();
        assert_eq!(
            error,
            NetError::HttpStatus {
                status: 403,
                message: Some("payment_required".to_owned())
            }
        );
        assert_eq!(error.user_message(), shared::AUTH_RESULT_NETWORK_ERROR);
        let _ = server.join();

        let server = LoopbackServer::start("200 OK", "not-json");
        let url = format!("http://127.0.0.1:{}/api/update/manifest", server.port);
        let error = transport
            .send_json(HttpMethod::Get, &url, None)
            .unwrap_err();
        assert!(matches!(error, NetError::InvalidResponse(_)));
        assert_eq!(error.user_message(), shared::AUTH_RESULT_INVALID_RESPONSE);
        let _ = server.join();

        assert!(matches!(
            transport.send_json(HttpMethod::Get, "https://", None),
            Err(NetError::InvalidUrl(_))
        ));
    }

    #[test]
    fn api_client_joins_base_url_and_requires_success() {
        struct EchoTransport;
        impl JsonTransport for EchoTransport {
            fn send_json(
                &self,
                _method: HttpMethod,
                url: &str,
                body: Option<&Value>,
            ) -> Result<JsonResponse, NetError> {
                if url.ends_with("/fail") {
                    return Ok(JsonResponse {
                        status: 500,
                        body: serde_json::json!({"message": "Network error"}),
                    });
                }
                Ok(JsonResponse {
                    status: 200,
                    body: serde_json::json!({"url": url, "body": body.cloned()}),
                })
            }
        }
        let client = ApiClient::new("https://api.hulk-smash.invalid/", Arc::new(EchoTransport));
        let response = client
            .post_json(
                "/api/app/challenge",
                &serde_json::json!({"purpose": "sign_in"}),
            )
            .unwrap();
        assert_eq!(
            response.body["url"],
            "https://api.hulk-smash.invalid/api/app/challenge"
        );
        let error = client.get_json("/fail").unwrap_err();
        assert_eq!(
            error,
            NetError::HttpStatus {
                status: 500,
                message: Some("Network error".to_owned())
            }
        );
    }
}
