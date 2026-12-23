//! An async FHIR REST client (feature `client`).
//!
//! [`ReleaseClient`] wraps a [`reqwest`] client and speaks the FHIR RESTful API:
//! `read`, `vread`, `create`, `update`, `delete`, `search`, and `capabilities`.
//! Non-success responses are surfaced as [`ReleaseClientError`], parsing the server's
//! `OperationOutcome` when present.
//!
//! ```no_run
//! use fhir::r5::R5;
//! use fhir_core::client::{ReleaseClient, ReleaseClientError};
//!
//! # async fn demo() -> Result<(), ReleaseClientError<R5>> {
//! let client = ReleaseClient::<R5>::new("https://hapi.fhir.org/baseR5");
//! let patient = client.read("Patient", "example").await?;
//! println!("{patient:?}");
//! # Ok(()) }
//! ```
//!
//! # Choosing a release
//!
//! The wire protocol is the same for every FHIR release; only the resource
//! types differ. [`ReleaseClient<R>`] is therefore generic over a
//! [`Release`]. The `fhir` facade exposes
//! `fhir::client::Client` for R5 and `fhir::r4::client::Client` for R4
//! when its `client` feature and the corresponding release are enabled.
//!
//! ```no_run
//! use fhir_core::client::{ReleaseClient, ReleaseClientError};
//! use fhir_core::release::Release;
//!
//! async fn patients_named<R: Release>(
//!     client: &ReleaseClient<R>,
//!     name: &str,
//! ) -> Result<R::Bundle, ReleaseClientError<R>> {
//!     client.search("Patient", &[("name", name)]).await
//! }
//! ```

use ::serde::Serialize;

use crate::release::Release;

/// The wait before a retry: a random point in the upper half of `delay`, so
/// clients that failed together do not all come back together (spec R13.8).
///
/// The randomness is that of a freshly keyed std `RandomState`: ample for
/// spreading retries, not for anything secret, and no extra dependency.
fn jittered(delay: std::time::Duration) -> std::time::Duration {
    use std::hash::BuildHasher;

    let half = delay / 2;
    let span = u64::try_from((delay - half).as_nanos()).unwrap_or(u64::MAX);
    let random = std::hash::RandomState::new().hash_one(0_u8);
    // A span of `u64::MAX` has no successor, and then any `random` is in range.
    let offset = span.checked_add(1).map_or(random, |n| random % n);
    half + std::time::Duration::from_nanos(offset)
}

/// Whether a failure is worth retrying: transport trouble, or a server that
/// said it could not answer *this time*. A 4xx is the client's fault and will
/// fail identically on a second attempt.
fn is_retryable<R: Release>(e: &ReleaseClientError<R>) -> bool {
    match e {
        ReleaseClientError::Http(e) => e.is_timeout() || e.is_connect() || e.is_request(),
        ReleaseClientError::Outcome { status, .. } | ReleaseClientError::Status { status, .. } => {
            *status >= 500 || *status == 429
        }
        ReleaseClientError::Url(_) | ReleaseClientError::BodyTooLarge { .. } => false,
    }
}

/// An error from a FHIR REST interaction with release `R`.
///
/// Most code wants the release-specific alias — [`ClientError`] for R5, or
/// [`r4::client::ClientError`](crate::r4::client) for R4.
pub enum ReleaseClientError<R: Release> {
    /// A transport or (de)serialization error from `reqwest`.
    Http(reqwest::Error),
    /// The server returned an error status with an `OperationOutcome` body.
    Outcome {
        /// HTTP status code.
        status: u16,
        /// The parsed outcome.
        outcome: Box<R::OperationOutcome>,
    },
    /// The server returned an error status without a parseable `OperationOutcome`.
    Status {
        /// HTTP status code.
        status: u16,
        /// The response body, truncated. **May contain PHI** — a server that
        /// failed to produce an `OperationOutcome` may have echoed the
        /// resource instead, so do not log this at large (spec R13.10).
        body: String,
    },
    /// The request could not be formed: the resource type or id could not be
    /// made into a URL, or the resource to be written contradicts the type
    /// it was to be written as. Nothing was sent.
    Url(String),
    /// The response exceeded the configured body cap (spec R13.5).
    BodyTooLarge {
        /// The cap that was exceeded, in bytes.
        limit: usize,
    },
}

/// Render a `reqwest::Error` with any query string or fragment stripped from
/// its URL so FHIR search parameters (PHI) never reach logs or panics (spec R13.10).
fn sanitized_http_error(e: &reqwest::Error) -> String {
    let raw = e.to_string();
    match e.url() {
        Some(url) if url.query().is_some() || url.fragment().is_some() => {
            let mut clean = url.clone();
            clean.set_query(None);
            clean.set_fragment(None);
            raw.replace(url.as_str(), clean.as_str())
        }
        _ => raw,
    }
}

// Written by hand rather than derived: `#[derive(Debug)]` would demand
// `R: Debug` of the release marker, which says nothing about whether the error
// can be printed.
// `body`, `outcome`, and HTTP query strings are redacted from `Debug`
// deliberately: they can hold PHI, and `Debug` output reaches logs and panic
// messages (spec R13.10).
#[allow(clippy::missing_fields_in_debug)]
impl<R: Release> std::fmt::Debug for ReleaseClientError<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReleaseClientError::Http(e) => f
                .debug_tuple("Http")
                .field(&sanitized_http_error(e))
                .finish(),
            ReleaseClientError::Outcome { status, .. } => f
                .debug_struct("Outcome")
                .field("status", status)
                .finish_non_exhaustive(),
            // The body is deliberately not printed: `Debug` output ends up in
            // logs and panic messages, and this field may hold a resource
            // (spec R13.10).
            ReleaseClientError::Status { status, body } => f
                .debug_struct("Status")
                .field("status", status)
                .field("body_len", &body.len())
                .finish_non_exhaustive(),
            ReleaseClientError::Url(msg) => f.debug_tuple("Url").field(msg).finish(),
            ReleaseClientError::BodyTooLarge { limit } => f
                .debug_struct("BodyTooLarge")
                .field("limit", limit)
                .finish(),
        }
    }
}

impl<R: Release> std::fmt::Display for ReleaseClientError<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReleaseClientError::Http(e) => write!(f, "HTTP error: {}", sanitized_http_error(e)),
            ReleaseClientError::Outcome { status, .. } => {
                write!(f, "FHIR error status {status} (OperationOutcome)")
            }
            ReleaseClientError::Status { status, .. } => write!(f, "error status {status}"),
            ReleaseClientError::Url(msg) => write!(f, "cannot build request URL: {msg}"),
            ReleaseClientError::BodyTooLarge { limit } => {
                write!(f, "response body exceeds {limit} bytes")
            }
        }
    }
}

impl<R: Release> std::error::Error for ReleaseClientError<R> {}

impl<R: Release> From<reqwest::Error> for ReleaseClientError<R> {
    fn from(e: reqwest::Error) -> Self {
        ReleaseClientError::Http(e)
    }
}

/// What a server answered to a write it carried out.
///
/// A server may answer without the resource, even though the client asks for it
/// (`Prefer: return=representation`). The write has still succeeded, and
/// sending it again could create a second resource (spec R13.7c).
#[non_exhaustive]
pub struct WriteResponse<R: Release> {
    /// HTTP status code: 201 if the resource was created.
    pub status: u16,
    /// The `Location` header: the URL of the resource, often with its version.
    /// The server wrote it, and it need not be on the base URL's origin.
    pub location: Option<String>,
    /// The `ETag` header, for a later `update_if_match`.
    pub etag: Option<String>,
    /// The server's copy, or `None` if the body was empty.
    pub resource: Option<R::Resource>,
}

// Neither the resource nor its URL is printed (spec R13.10).
impl<R: Release> std::fmt::Debug for WriteResponse<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WriteResponse")
            .field("status", &self.status)
            .field("has_location", &self.location.is_some())
            .field("etag", &self.etag)
            .field("has_resource", &self.resource.is_some())
            .finish()
    }
}

impl<R: Release> WriteResponse<R> {
    /// The server's copy, for the methods that return only that.
    fn into_resource(self) -> Result<R::Resource, ReleaseClientError<R>> {
        let Self {
            status, location, ..
        } = self;
        self.resource.ok_or_else(|| ReleaseClientError::Status {
            status,
            body: format!(
                "the write succeeded, but the response has no body; do not repeat it. Location: {}",
                location.as_deref().unwrap_or("not given")
            ),
        })
    }
}

/// An async FHIR REST client for a single service base URL, speaking release `R`.
///
/// Most code wants the release-specific alias — [`Client`] for R5, or
/// [`r4::client::Client`](crate::r4::client) for R4.
/// Defaults chosen so that a client built with [`ReleaseClient::new`] is safe
/// to point at a network you do not control (spec R13.5).
const DEFAULT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const DEFAULT_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// Upper bound on exponential retry backoff (spec R13.8).
const MAX_BACKOFF: std::time::Duration = std::time::Duration::from_secs(30);
/// 64 MiB: larger than any single resource has business being, smaller than
/// an amount of memory a hostile or broken peer should be able to make us
/// allocate.
const DEFAULT_MAX_BODY: usize = 64 * 1024 * 1024;

/// How many times an idempotent request is retried, and how long it waits.
///
/// Only `GET`, `PUT`, and `DELETE` are retried: FHIR `POST` creates a new
/// resource each time, so retrying one after a timeout is how a patient ends
/// up in the chart twice (spec R13.8).
#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    /// Additional attempts after the first. Zero disables retrying.
    pub attempts: u32,
    /// Delay before the first retry; doubled each time. The actual wait is a
    /// random point between half of it and all of it.
    pub backoff: std::time::Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            attempts: 0,
            backoff: std::time::Duration::from_millis(200),
        }
    }
}

/// Supplies a bearer token per request, so credentials are not baked into a
/// hand-built `reqwest::Client` and can be refreshed (spec R13.9).
type TokenSource = std::sync::Arc<dyn Fn() -> Option<String> + Send + Sync>;

#[derive(Clone)]
pub struct ReleaseClient<R: Release> {
    base_url: String,
    http: reqwest::Client,
    auth: Option<TokenSource>,
    retry: RetryPolicy,
    max_body: usize,
    release: std::marker::PhantomData<R>,
}

// As with the error type, deriving would impose a needless `R: Debug`.
impl<R: Release> std::fmt::Debug for ReleaseClient<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReleaseClient")
            .field("base_url", &self.base_url)
            .field("http", &self.http)
            .field("release", &R::LABEL)
            // Whether a token supplier is configured, never what it returns:
            // this is a debug dump, and a bearer token is a credential.
            .field("auth", &self.auth.as_ref().map(|_| "<token supplier>"))
            .field("retry", &self.retry)
            .field("max_body", &self.max_body)
            .finish()
    }
}

/// reqwest is built with `rustls-no-provider`, so a provider must be installed
/// before the first client is built or reqwest panics. aws-lc-rs, because its
/// first group is the hybrid post-quantum `X25519MLKEM768`.
fn install_tls_provider() {
    // An error means the application installed one first: theirs wins.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

impl<R: Release> ReleaseClient<R> {
    /// A client for the given service base URL (e.g. `https://.../baseR5`),
    /// with request and connect timeouts already set.
    ///
    /// `reqwest::Client::new()` has *no* timeout, so a client built on it
    /// waits forever on a server that accepts the connection and then stops
    /// talking — which is what a stalled FHIR server looks like from the
    /// outside (spec R13.5).
    ///
    /// # Panics
    ///
    /// If the TLS backend cannot be initialised. There is no fallback: a
    /// default `reqwest::Client` has no timeouts, follows redirects and sends
    /// `Referer`.
    #[must_use]
    pub fn new(base_url: impl Into<String>) -> Self {
        install_tls_provider();
        let http = reqwest::Client::builder()
            .timeout(DEFAULT_TIMEOUT)
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            // Never follow HTTP redirects automatically or emit Referer headers:
            // cross-origin redirects bypass `same_origin` (R13.9a), 307/308 would
            // replay PHI request bodies to a foreign origin, and Referer leaks
            // search query parameters containing PHI (R13.10).
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .build()
            .expect("the HTTP client's TLS backend could not be initialised");
        Self::with_http(base_url, http)
    }

    /// A client using a caller-provided `reqwest::Client` (for custom TLS,
    /// timeouts, proxies, …).
    ///
    /// The caller owns the timeout policy here: nothing is added to a client
    /// you built yourself.
    #[must_use]
    pub fn with_http(base_url: impl Into<String>, http: reqwest::Client) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        Self {
            base_url,
            http,
            auth: None,
            retry: RetryPolicy::default(),
            max_body: DEFAULT_MAX_BODY,
            release: std::marker::PhantomData,
        }
    }

    /// Attach a bearer-token supplier, called once per request so a token can
    /// be refreshed without rebuilding the client.
    #[must_use]
    pub fn with_bearer_token<F>(mut self, source: F) -> Self
    where
        F: Fn() -> Option<String> + Send + Sync + 'static,
    {
        self.auth = Some(std::sync::Arc::new(source));
        self
    }

    /// Retry idempotent requests (`GET`, `PUT`, `DELETE`) on transport
    /// failure or 5xx, with exponential backoff.
    #[must_use]
    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// Cap the response body this client will buffer.
    #[must_use]
    pub fn with_max_body(mut self, bytes: usize) -> Self {
        self.max_body = bytes;
        self
    }

    /// Build a request URL, percent-encoding each path segment.
    ///
    /// Interpolating an id straight into a URL lets `../Patient/other` — or
    /// anything containing `?` or `#` — address a different interaction than
    /// the caller asked for (spec R13.6).
    fn url(&self, segments: &[&str]) -> Result<reqwest::Url, ReleaseClientError<R>> {
        let mut url = reqwest::Url::parse(&self.base_url)
            .map_err(|e| ReleaseClientError::Url(format!("{}: {e}", self.base_url)))?;
        url.set_query(None);
        url.set_fragment(None);
        {
            let mut path = url.path_segments_mut().map_err(|()| {
                ReleaseClientError::Url("base URL cannot have path segments".into())
            })?;
            for s in segments {
                // `url::PathSegmentsMut::push` silently drops `"."` and `".."`,
                // which would turn e.g. `delete("Patient", "..")` into a
                // type-level `DELETE [base]/Patient` (spec R13.6).
                if s.is_empty() || *s == "." || *s == ".." {
                    return Err(ReleaseClientError::Url(
                        "path segment must not be empty, '.', or '..'".into(),
                    ));
                }
                path.push(s);
            }
        }
        Ok(url)
    }

    /// Send a request: attach auth and `Accept`, retry when the policy allows
    /// it, and turn a non-success status into a [`ReleaseClientError`]
    /// (parsing an `OperationOutcome` from the body when possible).
    async fn send(
        &self,
        req: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, ReleaseClientError<R>> {
        if self.retry.attempts == 0 {
            return self.send_once(req).await;
        }
        let idempotent = req
            .try_clone()
            .and_then(|r| r.build().ok())
            .is_some_and(|r| {
                matches!(
                    *r.method(),
                    reqwest::Method::GET | reqwest::Method::PUT | reqwest::Method::DELETE
                )
            });
        if !idempotent {
            return self.send_once(req).await;
        }
        let mut delay = self.retry.backoff.min(MAX_BACKOFF);
        let tries = self.retry.attempts;
        let mut attempt = 0;
        loop {
            let this = if attempt < tries {
                match req.try_clone() {
                    Some(cloned) => cloned,
                    // A streaming body cannot be replayed; send once.
                    None => return self.send_once(req).await,
                }
            } else {
                return self.send_once(req).await;
            };
            match self.send_once(this).await {
                Ok(resp) => return Ok(resp),
                Err(e) if is_retryable(&e) => {
                    tokio::time::sleep(jittered(delay)).await;
                    // R13.8: double, up to the cap.
                    delay = delay
                        .checked_mul(2)
                        .filter(|d| *d <= MAX_BACKOFF)
                        .unwrap_or(MAX_BACKOFF);
                    attempt += 1;
                }
                Err(e) => return Err(e),
            }
        }
    }

    async fn send_once(
        &self,
        req: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, ReleaseClientError<R>> {
        let mut req = req.header(reqwest::header::ACCEPT, R::json_media_type());
        if let Some(source) = &self.auth
            && let Some(token) = source()
        {
            req = req.bearer_auth(token);
        }
        let resp = req.send().await?;
        if resp.status().is_success() {
            return Ok(resp);
        }
        let status = resp.status().as_u16();
        let bytes = self.body_capped_bytes(resp).await?;
        match ::serde_json::from_slice::<R::OperationOutcome>(&bytes) {
            Ok(outcome) => Err(ReleaseClientError::Outcome {
                status,
                outcome: Box::new(outcome),
            }),
            Err(_) => {
                let text = String::from_utf8_lossy(&bytes);
                Err(ReleaseClientError::Status {
                    status,
                    // Truncated: an error body from a non-conformant server may
                    // be the resource itself (spec R13.10).
                    body: text.chars().take(2048).collect(),
                })
            }
        }
    }

    /// Buffer a response body as raw bytes, refusing to grow past the configured cap.
    ///
    /// `resp.text()` would happily allocate whatever a peer sends.
    async fn body_capped_bytes(
        &self,
        mut resp: reqwest::Response,
    ) -> Result<Vec<u8>, ReleaseClientError<R>> {
        if resp
            .content_length()
            // A cap with no `u64` (never on a supported target) is exceeded by nothing.
            .is_some_and(|n| u64::try_from(self.max_body).is_ok_and(|max| n > max))
        {
            return Err(ReleaseClientError::BodyTooLarge {
                limit: self.max_body,
            });
        }
        let mut buf: Vec<u8> = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            // A total that overflows `usize` is past the cap.
            if buf
                .len()
                .checked_add(chunk.len())
                .is_none_or(|total| total > self.max_body)
            {
                return Err(ReleaseClientError::BodyTooLarge {
                    limit: self.max_body,
                });
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(buf)
    }

    /// Deserialize a success response, honoring the body cap.
    async fn json<T: ::serde::de::DeserializeOwned>(
        &self,
        resp: reqwest::Response,
    ) -> Result<T, ReleaseClientError<R>> {
        let status = resp.status().as_u16();
        let bytes = self.body_capped_bytes(resp).await?;
        parse_json(status, &bytes)
    }

    /// `GET [base]/[type]/[id]` — read the current version of a resource.
    pub async fn read(
        &self,
        resource_type: &str,
        id: &str,
    ) -> Result<R::Resource, ReleaseClientError<R>> {
        Ok(self.read_with_etag(resource_type, id).await?.0)
    }

    /// `read`, also returning the response `ETag`.
    ///
    /// The ETag is what a later `update_if_match` needs, so a read-then-write
    /// cycle can be safe against a concurrent writer (spec R13.7). Without
    /// it, every update is last-write-wins.
    pub async fn read_with_etag(
        &self,
        resource_type: &str,
        id: &str,
    ) -> Result<(R::Resource, Option<String>), ReleaseClientError<R>> {
        let url = self.url(&[resource_type, id])?;
        let resp = self.send(self.http.get(url)).await?;
        let etag = header_text(&resp, &reqwest::header::ETAG);
        Ok((self.json(resp).await?, etag))
    }

    /// `GET [base]/[type]/[id]/_history/[vid]` — read a specific version.
    pub async fn vread(
        &self,
        resource_type: &str,
        id: &str,
        version_id: &str,
    ) -> Result<R::Resource, ReleaseClientError<R>> {
        let url = self.url(&[resource_type, id, "_history", version_id])?;
        let resp = self.send(self.http.get(url)).await?;
        self.json(resp).await
    }

    fn json_write_request<T: Serialize>(
        &self,
        req: reqwest::RequestBuilder,
        resource_type: &str,
        resource: &T,
    ) -> Result<reqwest::RequestBuilder, ReleaseClientError<R>> {
        let body = typed_body(resource_type, resource)?;
        let bytes = ::serde_json::to_vec(&body).map_err(|_| {
            ReleaseClientError::Url(format!(
                "cannot write a {resource_type}: the resource does not serialize"
            ))
        })?;
        Ok(req
            .header(reqwest::header::CONTENT_TYPE, R::json_media_type())
            .header("Prefer", "return=representation")
            .body(bytes))
    }

    /// Send a write and read the answer, which may have no body.
    async fn write(
        &self,
        req: reqwest::RequestBuilder,
    ) -> Result<WriteResponse<R>, ReleaseClientError<R>> {
        let resp = self.send(req).await?;
        let status = resp.status().as_u16();
        let location = header_text(&resp, &reqwest::header::LOCATION);
        let etag = header_text(&resp, &reqwest::header::ETAG);
        let bytes = self.body_capped_bytes(resp).await?;
        let resource = if bytes.trim_ascii().is_empty() {
            None
        } else {
            Some(parse_json(status, &bytes)?)
        };
        Ok(WriteResponse {
            status,
            location,
            etag,
            resource,
        })
    }

    /// `POST [base]/[type]` — create a resource; returns the server's copy.
    ///
    /// If the server creates it but sends no copy, this is an
    /// [`Status`](ReleaseClientError::Status) error with a 2xx `status`:
    /// nothing failed, and calling this again would create a duplicate. Use
    /// [`create_with_response`](Self::create_with_response) to get the
    /// `Location` instead.
    pub async fn create<T: Serialize>(
        &self,
        resource_type: &str,
        resource: &T,
    ) -> Result<R::Resource, ReleaseClientError<R>> {
        self.create_with_response(resource_type, resource)
            .await?
            .into_resource()
    }

    /// `create`, also returning the status, `Location` and `ETag`, and
    /// succeeding when the server sends no copy (spec R13.7c).
    pub async fn create_with_response<T: Serialize>(
        &self,
        resource_type: &str,
        resource: &T,
    ) -> Result<WriteResponse<R>, ReleaseClientError<R>> {
        let url = self.url(&[resource_type])?;
        let req = self.json_write_request(self.http.post(url), resource_type, resource)?;
        self.write(req).await
    }

    /// `POST [base]/[type]` with `If-None-Exist` — create only if the search
    /// criteria match nothing.
    ///
    /// The server answers 201 with the new resource, or 200 with the existing
    /// one. This is how a client avoids creating a duplicate patient when a
    /// previous attempt's response was lost (spec R13.7).
    ///
    /// An answer without a copy is an error, as for [`create`](Self::create).
    pub async fn create_conditional<T: Serialize>(
        &self,
        resource_type: &str,
        resource: &T,
        if_none_exist: &str,
    ) -> Result<R::Resource, ReleaseClientError<R>> {
        self.create_conditional_with_response(resource_type, resource, if_none_exist)
            .await?
            .into_resource()
    }

    /// `create_conditional`, returning what
    /// [`create_with_response`](Self::create_with_response) does.
    pub async fn create_conditional_with_response<T: Serialize>(
        &self,
        resource_type: &str,
        resource: &T,
        if_none_exist: &str,
    ) -> Result<WriteResponse<R>, ReleaseClientError<R>> {
        let url = self.url(&[resource_type])?;
        let req = self.json_write_request(
            self.http.post(url).header("If-None-Exist", if_none_exist),
            resource_type,
            resource,
        )?;
        self.write(req).await
    }

    /// `PUT [base]/[type]/[id]` — update (or create) a resource at a known id.
    ///
    /// An answer without a copy is an error, as for [`create`](Self::create).
    pub async fn update<T: Serialize>(
        &self,
        resource_type: &str,
        id: &str,
        resource: &T,
    ) -> Result<R::Resource, ReleaseClientError<R>> {
        self.update_with_response(resource_type, id, resource)
            .await?
            .into_resource()
    }

    /// `update`, returning what
    /// [`create_with_response`](Self::create_with_response) does.
    pub async fn update_with_response<T: Serialize>(
        &self,
        resource_type: &str,
        id: &str,
        resource: &T,
    ) -> Result<WriteResponse<R>, ReleaseClientError<R>> {
        self.put(resource_type, id, resource, None).await
    }

    /// `update`, but only if the server's current version still matches
    /// `etag` — otherwise the server answers 412 and nothing is overwritten.
    ///
    /// An answer without a copy is an error, as for [`create`](Self::create).
    pub async fn update_if_match<T: Serialize>(
        &self,
        resource_type: &str,
        id: &str,
        resource: &T,
        etag: &str,
    ) -> Result<R::Resource, ReleaseClientError<R>> {
        self.update_if_match_with_response(resource_type, id, resource, etag)
            .await?
            .into_resource()
    }

    /// `update_if_match`, returning what
    /// [`create_with_response`](Self::create_with_response) does.
    pub async fn update_if_match_with_response<T: Serialize>(
        &self,
        resource_type: &str,
        id: &str,
        resource: &T,
        etag: &str,
    ) -> Result<WriteResponse<R>, ReleaseClientError<R>> {
        self.put(resource_type, id, resource, Some(etag)).await
    }

    async fn put<T: Serialize>(
        &self,
        resource_type: &str,
        id: &str,
        resource: &T,
        etag: Option<&str>,
    ) -> Result<WriteResponse<R>, ReleaseClientError<R>> {
        let url = self.url(&[resource_type, id])?;
        let mut req = self.json_write_request(self.http.put(url), resource_type, resource)?;
        if let Some(etag) = etag {
            req = req.header(reqwest::header::IF_MATCH, etag);
        }
        self.write(req).await
    }

    /// `DELETE [base]/[type]/[id]`.
    pub async fn delete(&self, resource_type: &str, id: &str) -> Result<(), ReleaseClientError<R>> {
        let url = self.url(&[resource_type, id])?;
        self.send(self.http.delete(url)).await?;
        Ok(())
    }

    /// `delete`, but only if the server's current version still matches.
    pub async fn delete_if_match(
        &self,
        resource_type: &str,
        id: &str,
        etag: &str,
    ) -> Result<(), ReleaseClientError<R>> {
        let url = self.url(&[resource_type, id])?;
        self.send(
            self.http
                .delete(url)
                .header(reqwest::header::IF_MATCH, etag),
        )
        .await?;
        Ok(())
    }

    /// `GET [base]/[type]?[params]` — search, returning the first page.
    pub async fn search(
        &self,
        resource_type: &str,
        params: &[(&str, &str)],
    ) -> Result<R::Bundle, ReleaseClientError<R>> {
        let url = self.url(&[resource_type])?;
        let resp = self.send(self.http.get(url).query(params)).await?;
        self.json(resp).await
    }

    /// Follow a searchset's `next` link, if it has one.
    ///
    /// Returns `None` at the last page, so a caller can loop without parsing
    /// links itself.
    pub async fn next_page(
        &self,
        bundle: &R::Bundle,
    ) -> Result<Option<R::Bundle>, ReleaseClientError<R>> {
        let Some(next) = R::next_link(bundle) else {
            return Ok(None);
        };
        let next = self.same_origin(&next)?;
        let resp = self.send(self.http.get(next)).await?;
        Ok(Some(self.json(resp).await?))
    }

    /// Resolve a server-supplied `next` link against the base URL, and refuse
    /// it unless it has the base URL's scheme, host and port.
    ///
    /// Every request carries the bearer token (R13.9), and the link is
    /// whatever the responding server — or anything that tampered with the
    /// Bundle — wrote. Following it to another origin would hand that origin
    /// the credential. Refused, not followed without the token: a page from
    /// an origin the caller never named is not one it asked for. The error
    /// names only the origin, never the link's query, which can carry search
    /// parameters (R13.10).
    fn same_origin(&self, next: &str) -> Result<reqwest::Url, ReleaseClientError<R>> {
        let mut base = reqwest::Url::parse(&self.base_url)
            .map_err(|e| ReleaseClientError::Url(format!("{}: {e}", self.base_url)))?;
        // A service base is a directory for path-relative links. URL joining
        // would otherwise replace its last segment. A query or fragment alone
        // refers to the base path itself.
        if !base.path().ends_with('/') && !next.is_empty() && !next.starts_with(['?', '#']) {
            base.set_path(&format!("{}/", base.path()));
        }
        let url = base
            .join(next)
            .map_err(|e| ReleaseClientError::Url(format!("next link is not a URL: {e}")))?;
        let origin = |u: &reqwest::Url| {
            (
                u.scheme().to_string(),
                u.host_str().map(str::to_ascii_lowercase),
                u.port_or_known_default(),
            )
        };
        if origin(&url) != origin(&base) {
            return Err(ReleaseClientError::Url(format!(
                "next link points at {} rather than the base URL's origin {}; \
                 not following it with credentials",
                url.origin().ascii_serialization(),
                base.origin().ascii_serialization()
            )));
        }
        Ok(url)
    }

    /// Search and follow `next` links, collecting up to `max_pages` bundles.
    /// A limit of zero returns an empty list without sending a request.
    ///
    /// Bounded on purpose: a server whose paging never terminates should cost
    /// a caller a known number of requests, not an unbounded loop.
    pub async fn search_all(
        &self,
        resource_type: &str,
        params: &[(&str, &str)],
        max_pages: usize,
    ) -> Result<Vec<R::Bundle>, ReleaseClientError<R>> {
        let mut pages = Vec::new();
        while pages.len() < max_pages {
            let page = if let Some(previous) = pages.last() {
                let Some(next) = self.next_page(previous).await? else {
                    break;
                };
                next
            } else {
                self.search(resource_type, params).await?
            };
            pages.push(page);
        }
        Ok(pages)
    }

    /// `GET [base]/metadata` — the server's `CapabilityStatement`.
    pub async fn capabilities(&self) -> Result<R::CapabilityStatement, ReleaseClientError<R>> {
        let url = self.url(&["metadata"])?;
        let resp = self.send(self.http.get(url)).await?;
        self.json(resp).await
    }
}

fn parse_json<T: ::serde::de::DeserializeOwned, R: Release>(
    status: u16,
    bytes: &[u8],
) -> Result<T, ReleaseClientError<R>> {
    ::serde_json::from_slice(bytes).map_err(|e| ReleaseClientError::Status {
        status,
        body: format!("malformed FHIR JSON: {e}"),
    })
}

/// A response header, if it is present and is text.
fn header_text(resp: &reqwest::Response, name: &reqwest::header::HeaderName) -> Option<String> {
    let value = resp.headers().get(name)?;
    value.to_str().ok().map(str::to_string)
}

/// The JSON to send for a write of `resource` as a `resource_type`.
///
/// The model's resource structs do not carry `resourceType` (the `Resource`
/// enum does), so it is added here when absent (spec R13.7a). A different one,
/// or a body that is not an object, is refused before anything is sent. The
/// message names the types only, never the content (R13.10).
fn typed_body<T: Serialize, R: Release>(
    resource_type: &str,
    resource: &T,
) -> Result<::serde_json::Value, ReleaseClientError<R>> {
    let refuse =
        |why: &str| ReleaseClientError::Url(format!("cannot write a {resource_type}: {why}"));
    let mut body =
        ::serde_json::to_value(resource).map_err(|_| refuse("the resource does not serialize"))?;
    let Some(object) = body.as_object_mut() else {
        return Err(refuse("the body is not a JSON object"));
    };
    match object.get("resourceType") {
        None => {
            object.insert("resourceType".into(), resource_type.into());
        }
        Some(found) if found.as_str() == Some(resource_type) => {}
        Some(_) => return Err(refuse("the body has a different resourceType")),
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyRelease;
    impl Release for DummyRelease {
        const LABEL: &'static str = "R5";
        const VERSION: &'static str = "5.0.0";
        type Resource = serde_json::Value;
        type Bundle = serde_json::Value;
        type OperationOutcome = serde_json::Value;
        type CapabilityStatement = serde_json::Value;

        fn elements() -> &'static [crate::meta::ElementMeta] {
            &[]
        }

        fn next_link(_bundle: &Self::Bundle) -> Option<String> {
            None
        }
    }

    /// R13.8: clients that failed together must not retry together.
    #[test]
    fn retry_waits_are_jittered_within_the_upper_half_of_the_delay() {
        let delay = std::time::Duration::from_secs(8);
        let waits: std::collections::BTreeSet<_> = (0..200).map(|_| jittered(delay)).collect();
        assert!(waits.len() > 100, "only {} distinct waits", waits.len());
        let (low, high) = (waits.first().unwrap(), waits.last().unwrap());
        assert!(*low >= delay / 2 && *high <= delay, "{low:?}..{high:?}");
        // Spread over the range, not clustered at one end of it.
        assert!(
            *low < delay * 6 / 10 && *high > delay * 9 / 10,
            "{low:?}..{high:?}"
        );
        assert_eq!(
            jittered(std::time::Duration::ZERO),
            std::time::Duration::ZERO
        );
    }

    #[test]
    fn the_installed_tls_provider_prefers_the_post_quantum_hybrid() {
        install_tls_provider();
        let provider = rustls::crypto::CryptoProvider::get_default().expect("installed");
        assert_eq!(
            provider.kx_groups[0].name(),
            rustls::NamedGroup::X25519MLKEM768
        );
    }

    #[test]
    fn url_rejects_empty_and_dot_segments() {
        let client = ReleaseClient::<DummyRelease>::new("https://fhir.example/base?ignored=1#frag");
        for bad in ["", ".", ".."] {
            assert!(
                matches!(
                    client.url(&["Patient", bad]),
                    Err(ReleaseClientError::Url(_))
                ),
                "segment {bad:?} must be rejected"
            );
            assert!(
                matches!(client.url(&[bad, "123"]), Err(ReleaseClientError::Url(_))),
                "resource_type {bad:?} must be rejected"
            );
        }
        let ok = client.url(&["Patient", "123"]).expect("valid segments");
        assert_eq!(ok.as_str(), "https://fhir.example/base/Patient/123");
        assert!(DummyRelease::elements().is_empty());
        assert!(DummyRelease::next_link(&serde_json::json!({})).is_none());
        assert_eq!(DummyRelease::json_media_type(), "application/fhir+json");

        struct DummyDstu2;
        impl Release for DummyDstu2 {
            const LABEL: &'static str = "R2";
            const VERSION: &'static str = "1.0.2";
            type Resource = serde_json::Value;
            type Bundle = serde_json::Value;
            type OperationOutcome = serde_json::Value;
            type CapabilityStatement = serde_json::Value;

            fn elements() -> &'static [crate::meta::ElementMeta] {
                &[]
            }

            fn next_link(_bundle: &Self::Bundle) -> Option<String> {
                None
            }
        }
        assert_eq!(DummyDstu2::json_media_type(), "application/json+fhir");

        // Base without trailing slash joins path-relative link cleanly; bad base URL errors.
        let no_slash = ReleaseClient::<DummyRelease>::new("https://fhir.example/base");
        let joined = no_slash
            .same_origin("Patient?_page=2")
            .expect("same origin");
        assert_eq!(joined.as_str(), "https://fhir.example/base/Patient?_page=2");
        let bad_base = ReleaseClient::<DummyRelease>::new(":::not-a-url");
        assert!(matches!(
            bad_base.same_origin("Patient"),
            Err(ReleaseClientError::Url(_))
        ));

        // Cover `ReleaseClientError::Http` (`From`, `Debug`, `Display`, `is_retryable`,
        // and `sanitized_http_error` both with and without query/fragment) without any socket.
        let req_err_q = reqwest::Client::new()
            .get("https://fhir.example/Patient?name=SecretPHI#frag")
            .header("x-bad", "\n")
            .build()
            .unwrap_err();
        let http_err: ReleaseClientError<DummyRelease> = req_err_q.into();
        let dbg_http = format!("{http_err:?}");
        let disp_http = format!("{http_err}");
        assert!(!dbg_http.contains("SecretPHI"), "{dbg_http}");
        assert!(!disp_http.contains("SecretPHI"), "{disp_http}");
        let _ = is_retryable(&http_err);

        let req_err_plain = reqwest::Client::new()
            .get("https://fhir.example/Patient")
            .header("x-bad", "\n")
            .build()
            .unwrap_err();
        assert!(!sanitized_http_error(&req_err_plain).is_empty());

        // `search_all` with `max_pages == 0` returns empty without any network call.
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("rt");
        let empty = rt
            .block_on(client.search_all("Patient", &[], 0))
            .expect("zero pages");
        assert!(empty.is_empty());
    }

    #[test]
    fn outcome_debug_redacts_diagnostics() {
        let err: ReleaseClientError<DummyRelease> = ReleaseClientError::Outcome {
            status: 422,
            outcome: Box::new(serde_json::json!({
                "resourceType": "OperationOutcome",
                "issue": [{"diagnostics": "Patient/SensitiveName failed"}]
            })),
        };
        let rendered = format!("{err:?}");
        assert!(!rendered.contains("SensitiveName"), "leaked: {rendered}");
        assert!(rendered.contains("422"), "{rendered}");
        assert!(err.to_string().contains("422"));

        // Cover non-network builders, Debug, Display, is_retryable, and same_origin.
        let client = ReleaseClient::<DummyRelease>::new("https://fhir.example/r5/")
            .with_bearer_token(|| Some("secret-tok".to_string()))
            .with_retry(RetryPolicy {
                attempts: 2,
                backoff: std::time::Duration::from_millis(10),
            })
            .with_max_body(1024);
        let dbg = format!("{client:?}");
        assert!(dbg.contains("<token supplier>"));
        assert!(!dbg.contains("secret-tok"));
        assert_eq!(RetryPolicy::default().attempts, 0);

        let status_503: ReleaseClientError<DummyRelease> = ReleaseClientError::Status {
            status: 503,
            body: "SecretPHI".into(),
        };
        assert!(is_retryable(&status_503));
        assert!(!format!("{status_503:?}").contains("SecretPHI"));
        assert!(status_503.to_string().contains("503"));

        let outcome_502: ReleaseClientError<DummyRelease> = ReleaseClientError::Outcome {
            status: 502,
            outcome: Box::new(serde_json::json!({})),
        };
        assert!(is_retryable(&outcome_502));
        let url_err: ReleaseClientError<DummyRelease> = ReleaseClientError::Url("bad".into());
        assert!(!is_retryable(&url_err));
        assert!(format!("{url_err:?}").contains("bad"));
        assert!(url_err.to_string().contains("bad"));
        let too_big: ReleaseClientError<DummyRelease> =
            ReleaseClientError::BodyTooLarge { limit: 64 };
        assert!(format!("{too_big:?}").contains("64"));
        assert!(too_big.to_string().contains("64"));

        // same_origin: relative & same-origin accepted, cross-origin rejected without echoing query.
        assert_eq!(
            client.same_origin("/r5/Patient?page=2").unwrap().as_str(),
            "https://fhir.example/r5/Patient?page=2"
        );
        let cross = client
            .same_origin("https://evil.example/r5/Patient?family=Secret")
            .unwrap_err();
        assert!(!cross.to_string().contains("Secret"));
        assert!(client.same_origin("http://[::1").is_err());

        // Base URL that cannot have path segments.
        let mail = ReleaseClient::<DummyRelease>::new("mailto:test@example.org");
        assert!(mail.url(&["Patient"]).is_err());
    }
}
