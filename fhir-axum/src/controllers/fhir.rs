//! FHIR RESTful endpoints, mounted per version at `/{r3|r4|r5}`.
//!
//! Deliberately thin. Every guarantee this service makes — history, the audit
//! chain, search semantics, erasure — belongs to the storage crate; this layer
//! translates HTTP to store calls and back, and its own job is to get the status
//! codes right. Where a distinction exists in the store it must survive the
//! translation: "deleted" and "never existed" are 410 and 404, and collapsing
//! them would tell a caller that a record it once held never was.

use axa::prelude::*;
use axum::body::Bytes;
use axum::extract::{Path, Query};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response as AxumResponse};
use axum::Extension;
use fhir_sqlite_store::{Audit, Got, HistEntry};

use crate::store;

/// FHIR's own JSON media type. Returning `application/json` would be wrong
/// enough that conformance tooling rejects it.
pub(crate) const FHIR_JSON: &str = "application/fhir+json";

/// An OperationOutcome, which is how FHIR reports a problem.
///
/// The text is deliberately about the request, never about storage: it names
/// what the caller asked for, so it can be returned verbatim without leaking
/// schema names or stored values.
pub(crate) fn outcome(status: StatusCode, severity: &str, code: &str, text: &str) -> AxumResponse {
    outcome_at(status, severity, code, text, None)
}

/// A `500`: the fault is this service's, and the cause goes to the log.
pub(crate) fn server_error(severity: &str, text: &str) -> AxumResponse {
    outcome(
        StatusCode::INTERNAL_SERVER_ERROR,
        severity,
        "exception",
        text,
    )
}

/// [`outcome`] with an optional FHIRPath `expression` (`V9.3`, `SV2.6`).
pub(crate) fn outcome_at(
    status: StatusCode,
    severity: &str,
    code: &str,
    text: &str,
    expression: Option<&str>,
) -> AxumResponse {
    let mut issue = serde_json::json!({
        "severity": severity,
        "code": code,
        "diagnostics": text,
    });
    if let Some(expr) = expression {
        if !expr.is_empty() {
            issue["expression"] = serde_json::json!([expr]);
        }
    }
    let body = serde_json::json!({
        "resourceType": "OperationOutcome",
        "issue": [issue]
    });
    (
        status,
        [(header::CONTENT_TYPE, HeaderValue::from_static(FHIR_JSON))],
        body.to_string(),
    )
        .into_response()
}

pub(crate) fn fhir_json(
    status: StatusCode,
    body: &serde_json::Value,
    version_id: Option<i64>,
) -> AxumResponse {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(FHIR_JSON));
    if let Some(v) = version_id {
        // A weak ETag, because FHIR versions are not byte-identity: two
        // representations of the same version may differ in whitespace.
        if let Ok(tag) = format!("W/\"{v}\"").parse() {
            headers.insert(header::ETAG, tag);
        }
    }
    (status, headers, body.to_string()).into_response()
}

static BASE_URL: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Set the default base for standalone [`routes`] before building them.
/// The application router uses its own listener or configured public URL.
pub fn set_base_url(base: String) {
    let _ = BASE_URL.set(base);
}

/// The public address every address handed to a client is built from
/// (`SV2.21a`).
#[derive(Clone)]
pub(crate) struct ServiceBase(pub(crate) std::sync::Arc<str>);

/// The `Location` of the version a write created (SV2.21a).
fn insert_location(
    res: &mut AxumResponse,
    release_url: &str,
    rtype: &str,
    id: &str,
    version_id: i64,
) {
    match format!("{release_url}/{rtype}/{id}/_history/{version_id}").parse() {
        Ok(location) => {
            res.headers_mut().insert(header::LOCATION, location);
        }
        Err(e) => tracing::error!(error = %e, "the Location header could not be written"),
    }
}

/// Put the stored version and its time into `meta.versionId` and
/// `meta.lastUpdated`, keeping the rest of the stored `meta`.
///
/// Both are the server's to say. A `lastUpdated` the client sent is stored
/// with the resource, but it is never returned as if it were the server's.
///
/// Replacing `meta` wholesale dropped `meta.security`, `meta.tag` and
/// `meta.profile` from every read — and a security label is exactly what a
/// downstream access decision reads. A `meta` that is not an object is not
/// valid FHIR and is replaced.
pub(crate) fn stamp_version(body: &mut serde_json::Value, version_id: i64, last_updated: &str) {
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    let meta = obj.entry("meta").or_insert_with(|| serde_json::json!({}));
    if !meta.is_object() {
        *meta = serde_json::json!({});
    }
    if let Some(m) = meta.as_object_mut() {
        m.insert(
            "versionId".to_string(),
            serde_json::json!(version_id.to_string()),
        );
        match instant(last_updated) {
            Some(at) => {
                m.insert("lastUpdated".to_string(), serde_json::json!(at));
            }
            None => {
                tracing::error!(version_id, "unreadable version timestamp");
                m.remove("lastUpdated");
            }
        }
    }
}

/// Resolve a mounted version, or explain that it is not served.
///
/// The error side is a whole `AxumResponse`, which clippy notes is large. That
/// is deliberate: the alternative is an error enum that every caller must
/// re-translate into the same response, which trades one wide return value for
/// duplicated status-code logic — and getting status codes right is this
/// layer's only real job.
#[allow(clippy::result_large_err)]
pub(crate) fn version_of(v: &str) -> Result<&'static store::AnyStore, AxumResponse> {
    let Some(versions) = store::versions() else {
        return Err(store_unavailable("fatal", "the store is not initialised"));
    };
    versions.get(v).ok_or_else(|| {
        outcome(
            StatusCode::NOT_FOUND,
            "error",
            "not-supported",
            &format!(
                "that FHIR version is not served here; mounted: {}",
                versions.mounted().join(", ")
            ),
        )
    })
}

/// `GET /{version}/{type}/{id}`
#[debug_handler]
async fn read(
    Path((version, rtype, id)): Path<(String, String, String)>,
    Extension(audit): Extension<Audit>,
) -> AxumResponse {
    let store = match version_of(&version) {
        Ok(s) => s,
        Err(r) => return r,
    };

    match store.get_versioned(&rtype, &id).await {
        Ok(Some(got)) => {
            let (mut body, v) = (got.resource, got.version_id);
            // The stored version travels in `meta.versionId` and the ETag; a
            // client cannot do optimistic concurrency without it.
            stamp_version(&mut body, v, &got.last_updated);
            let v = Some(v);
            if let Err(r) = disclose(
                store,
                &audit,
                "read",
                Some(&rtype),
                Some(&id),
                v,
                "ok",
                Some(1),
            )
            .await
            {
                return r;
            }
            fhir_json(StatusCode::OK, &body, v)
        }
        Ok(None) => match store.status(&rtype, &id).await {
            // Deleted and never-existed are different answers, and a caller
            // that once held this record needs to be able to tell them apart.
            Ok(fhir_sqlite_store::ResourceStatus::Deleted(v)) => {
                if let Err(r) = disclose(
                    store,
                    &audit,
                    "read",
                    Some(&rtype),
                    Some(&id),
                    Some(v),
                    "deleted",
                    Some(0),
                )
                .await
                {
                    return r;
                }
                outcome(
                    StatusCode::GONE,
                    "error",
                    "deleted",
                    &format!("the {rtype} was deleted at version {v}"),
                )
            }
            Ok(_) => {
                if let Err(r) = disclose(
                    store,
                    &audit,
                    "read",
                    Some(&rtype),
                    Some(&id),
                    None,
                    "not-found",
                    Some(0),
                )
                .await
                {
                    return r;
                }
                outcome(
                    StatusCode::NOT_FOUND,
                    "error",
                    "not-found",
                    &format!("no {rtype} has that id"),
                )
            }
            // Do not collapse a store failure into 404 (SV2.4).
            Err(e) => store_error(e),
        },
        Err(e) => store_error(e),
    }
}

/// `GET /{version}/{type}/{id}/_history/{vid}`
#[debug_handler]
async fn vread(
    Path((version, rtype, id, raw_vid)): Path<(String, String, String, String)>,
    Extension(audit): Extension<Audit>,
) -> AxumResponse {
    let store = match version_of(&version) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let Ok(vid) = raw_vid.parse::<i64>() else {
        return outcome(
            StatusCode::BAD_REQUEST,
            "error",
            "structure",
            "history version id must be an integer",
        );
    };
    // One read, inspected and disclosed before answering: reading twice could
    // disclose one version and serve another, and a store error must reach
    // `store_error` rather than be misreported as a `not-found` disclosure.
    match store.vread(&rtype, &id, vid).await {
        Ok(Some(entry)) => match entry.resource {
            Some(mut body) => {
                stamp_version(&mut body, entry.version_id, &entry.last_updated);
                if let Err(r) = disclose(
                    store,
                    &audit,
                    "vread",
                    Some(&rtype),
                    Some(&id),
                    Some(vid),
                    "ok",
                    Some(1),
                )
                .await
                {
                    return r;
                }
                fhir_json(StatusCode::OK, &body, Some(entry.version_id))
            }
            // A deletion is a real version with no content: 410, not 404, and
            // zero resources were disclosed.
            None => {
                if let Err(r) = disclose(
                    store,
                    &audit,
                    "vread",
                    Some(&rtype),
                    Some(&id),
                    Some(vid),
                    "deleted",
                    Some(0),
                )
                .await
                {
                    return r;
                }
                outcome(
                    StatusCode::GONE,
                    "error",
                    "deleted",
                    &format!("that version of the {rtype} is a deletion"),
                )
            }
        },
        Ok(None) => {
            if let Err(r) = disclose(
                store,
                &audit,
                "vread",
                Some(&rtype),
                Some(&id),
                Some(vid),
                "not-found",
                Some(0),
            )
            .await
            {
                return r;
            }
            outcome(
                StatusCode::NOT_FOUND,
                "error",
                "not-found",
                &format!("the {rtype} has no such version"),
            )
        }
        Err(e) => store_error(e),
    }
}

/// `GET /{version}/metadata` — the CapabilityStatement.
#[debug_handler]
async fn metadata(Path(version): Path<String>) -> AxumResponse {
    let store = match version_of(&version) {
        Ok(s) => s,
        Err(r) => return r,
    };
    // For a `kind: instance` statement, the date it was last changed: this
    // process's first answer, since only a restart changes what it declares.
    static PUBLISHED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let date = PUBLISHED.get_or_init(|| jiff::Timestamp::now().to_string());
    let body = capability_statement(store.map(), crate::terminology::get().is_some(), date);
    fhir_json(StatusCode::OK, &body, None)
}

/// Map a compiled search-parameter type onto the FHIR `SearchParamType` code.
fn search_ty_code(ty: fhir_sqlite_map::model::SearchTy) -> &'static str {
    use fhir_sqlite_map::model::SearchTy;
    match ty {
        SearchTy::Number => "number",
        SearchTy::Date => "date",
        SearchTy::String => "string",
        SearchTy::Token => "token",
        SearchTy::Reference => "reference",
        SearchTy::Composite => "composite",
        SearchTy::Quantity => "quantity",
        SearchTy::Uri => "uri",
        SearchTy::Special => "special",
    }
}

/// The statement for one release's map, valid in that release's own model.
fn capability_statement(
    map: &fhir_sqlite_map::model::RelMap,
    terminology: bool,
    date: &str,
) -> serde_json::Value {
    let mut types: Vec<serde_json::Value> = map
        .resources
        .iter()
        .map(|(t, rm)| {
            // SV2.16: exactly the reference parameters the map compiled.
            // searchRevInclude stays undeclared — reference columns are
            // untyped here, so the honest list is every reference parameter
            // of every type, thousands of entries serving nobody.
            let search_include: Vec<String> = rm
                .search
                .iter()
                .filter(|d| {
                    d.targets.iter().any(|tg| {
                        matches!(
                            tg.kind,
                            fhir_sqlite_map::model::TargetKind::Reference { .. }
                        )
                    })
                })
                .map(|d| format!("{t}:{}", d.code))
                .collect();
            // SV2.9 / SV2.13: every resource serves `_id` and `_lastUpdated`
            // (P6.3) plus the compiled (`!targets.is_empty()`) parameters from
            // `RelMap`. Deferred entries with no targets are refused at runtime
            // (`StoreError::Unsupported`), so omit them here.
            let mut search_params: Vec<(&str, &'static str)> =
                vec![("_id", "token"), ("_lastUpdated", "date")];
            search_params.extend(
                rm.search
                    .iter()
                    .filter(|d| !d.targets.is_empty())
                    .map(|d| (d.code.as_str(), search_ty_code(d.ty))),
            );
            search_params.sort_unstable_by(|a, b| a.0.cmp(b.0));
            search_params.dedup_by(|a, b| a.0 == b.0);
            let search_param_json: Vec<serde_json::Value> = search_params
                .into_iter()
                .map(|(name, ty)| serde_json::json!({ "name": name, "type": ty }))
                .collect();
            // Every interaction this router actually serves. `A7.12` is
            // usually read as "do not declare what you cannot do", and the
            // reverse was true here: the routes have carried `POST`, `PUT` and
            // `DELETE` since they were written, while this list advertised
            // three read-only interactions. A client doing conformance-driven
            // discovery would have concluded the server was read-only.
            let mut entry = serde_json::json!({
                "type": t,
                "interaction": [
                    { "code": "read" },
                    { "code": "vread" },
                    { "code": "search-type" },
                    { "code": "create" },
                    { "code": "update" },
                    { "code": "delete" },
                    { "code": "history-instance" },
                    { "code": "history-type" },
                ],
                // If-None-Exist is served (SV2.14); a conformance-driven
                // client discovers it here rather than by trying it.
                "conditionalCreate": true,
                // If-None-Match on GET/HEAD answers 304 Not Modified (SV2.22);
                // If-Modified-Since is not served.
                "conditionalRead": "not-match",
                // DELETE /{version}/{rtype}?params is served (SV2.19).
                "conditionalDelete": "single",
            });
            // FHIR® JSON has no empty arrays: an element with no values is absent.
            if !search_include.is_empty() {
                entry["searchInclude"] = search_include.into();
            }
            if !search_param_json.is_empty() {
                entry["searchParam"] = search_param_json.into();
            }
            entry
        })
        .collect();
    types.sort_by(|a, b| a["type"].as_str().cmp(&b["type"].as_str()));
    // SNOMED CT terminology operations, exactly when a release is loaded
    // (SV2.20, SV2.9).
    super::terminology::declare_operations(&mut types, terminology);

    let mut body = serde_json::json!({
        "resourceType": "CapabilityStatement",
        "status": "active",
        "date": date,
        "kind": "instance",
        "fhirVersion": map.fhir_version,
        "format": ["application/fhir+json"],
        // `fhir-axum`, not `fhir-store`: the split (F-45) gave the old name to
        // the engine-agnostic persistence core, and this is the HTTP surface.
        "software": { "name": "fhir-axum", "version": env!("CARGO_PKG_VERSION") },
        "rest": [{
            "mode": "server",
            // Whole-system history is served (SV2.17).
            "interaction": [{ "code": "history-system" }],
            "resource": types,
            // System-level Bulk Data export is served (SV2.15); a
            // conformance-driven client discovers it here (SV2.9).
            "operation": [{
                "name": "export",
                "definition": "http://hl7.org/fhir/uv/bulkdata/OperationDefinition/export",
            }],
        }],
    });
    if map.fhir_version.starts_with("3.") {
        as_stu3(&mut body);
    }
    body
}

/// Reshape a statement for STU3, which differs in three places: it requires
/// `acceptUnknown`, has operations on `rest` only, and defines each by a
/// Reference rather than a canonical URL.
fn as_stu3(body: &mut serde_json::Value) {
    // Unknown elements are refused by validation (V9.1); unknown extensions
    // are stored.
    body["acceptUnknown"] = "extensions".into();
    let mut operations = Vec::new();
    if let Some(types) = body["rest"][0]["resource"].as_array_mut() {
        for resource in types
            .iter_mut()
            .filter_map(serde_json::Value::as_object_mut)
        {
            if let Some(serde_json::Value::Array(found)) = resource.shift_remove("operation") {
                operations.extend(found);
            }
        }
    }
    if let Some(system) = body["rest"][0]["operation"].as_array_mut() {
        system.append(&mut operations);
        for operation in system {
            let url = operation["definition"].take();
            operation["definition"] = serde_json::json!({ "reference": url });
        }
    }
}

/// Map a shred-time validation failure message to a standard FHIR `IssueType`
/// code (`required`, `invariant`, `value`, or `structure`), valid across R3,
/// R4, and R5.
fn invalid_issue_code(msg: &str) -> &'static str {
    if msg == fhir_sqlite_map::shred::MISSING_REQUIRED || msg == "extension without a url" {
        return "required";
    }
    if msg.starts_with("choice element also present as") {
        return "invariant";
    }
    if matches!(
        msg,
        "expected a boolean"
            | "expected an integer"
            | "integer out of 32-bit range"
            | "integer64 must be a JSON string"
            | "invalid integer64"
            | "expected a decimal number"
            | "invalid date"
            | "invalid dateTime"
            | "expected a string"
            | "reference must be a string"
            | "resource id must be a string"
            | "element id must be a string"
    ) {
        return "value";
    }
    "structure"
}

/// Translate a store failure into a response, scoping `V9.3` expressions to
/// `rtype` when known.
fn store_error(e: store::StoreFailure) -> AxumResponse {
    store_error_for(None, e)
}

/// How long a client is told to wait after the store could not be reached
/// (`Retry-After`, seconds, SV2.4).
const STORE_RETRY_AFTER_SECS: &str = "2";

/// All clinical store refusals share the same retry delay, including a
/// disclosure that could not be recorded (SV2.4, SV3.12).
fn store_unavailable(severity: &str, diagnostics: &str) -> AxumResponse {
    let mut res = outcome(
        StatusCode::SERVICE_UNAVAILABLE,
        severity,
        "transient",
        diagnostics,
    );
    res.headers_mut().insert(
        header::RETRY_AFTER,
        HeaderValue::from_static(STORE_RETRY_AFTER_SECS),
    );
    res
}

/// A write refused because of what is stored. The `412` says that something is
/// there, and for a version conflict which version, so it is recorded first
/// like any other disclosure (SV3.12). Other failures pass straight through.
async fn refused_write(
    store: &store::AnyStore,
    audit: &Audit,
    interaction: &str,
    rtype: &str,
    id: &str,
    e: store::StoreFailure,
) -> AxumResponse {
    if let store::StoreFailure::Conflict { found, .. } = &e {
        let found = Some(*found);
        if let Err(r) = disclose(
            store,
            audit,
            interaction,
            Some(rtype),
            Some(id),
            found,
            "version-conflict",
            Some(0),
        )
        .await
        {
            return r;
        }
    }
    store_error_for(Some(rtype), e)
}

/// The `412` for criteria that match several resources, recorded first as
/// [`refused_write`] is.
async fn multiple_matches(
    store: &store::AnyStore,
    audit: &Audit,
    interaction: &str,
    rtype: &str,
    text: &str,
) -> AxumResponse {
    if let Err(r) = disclose(
        store,
        audit,
        interaction,
        Some(rtype),
        None,
        None,
        "multiple-matches",
        Some(0),
    )
    .await
    {
        return r;
    }
    outcome(
        StatusCode::PRECONDITION_FAILED,
        "error",
        "multiple-matches",
        text,
    )
}

/// Translate a store failure into a response.
///
/// `Unsupported` is the only variant safe to return verbatim: it describes the
/// request in the caller's own terms. Everything else may name schema objects or
/// stored values, so it is logged and answered with a generic 500 — the detail
/// belongs in an operator's log, not a response body.
fn store_error_for(rtype: Option<&str>, e: store::StoreFailure) -> AxumResponse {
    use store::StoreFailure as E;
    match e {
        E::Unsupported(msg) => outcome(StatusCode::BAD_REQUEST, "error", "not-supported", &msg),
        E::Conflict { found, .. } => outcome(
            StatusCode::PRECONDITION_FAILED,
            "error",
            "conflict",
            &format!("version conflict: the current version is {found}"),
        ),
        // V9.3: the failing path in FHIRPath `expression` and caller-facing diagnostics; nothing stored.
        E::Invalid { path, msg } => {
            let expr: Option<String> = match rtype {
                Some(rt) => {
                    if path.is_empty() {
                        Some(rt.to_string())
                    } else if path == rt || path.starts_with(&format!("{rt}.")) {
                        Some(path.clone())
                    } else {
                        Some(format!("{rt}.{path}"))
                    }
                }
                None if !path.is_empty() => Some(path.clone()),
                None => None,
            };
            let diagnostics = if path.is_empty() {
                msg.clone()
            } else {
                format!("{}: {msg}", expr.as_deref().unwrap_or(&path))
            };
            outcome_at(
                StatusCode::UNPROCESSABLE_ENTITY,
                "error",
                invalid_issue_code(&msg),
                &diagnostics,
                expr.as_deref(),
            )
        }
        // SV2.4: unreachable backing store is retryable (503), not a 500 fault.
        E::Unavailable(msg) => {
            tracing::error!(error = %msg, "store unavailable");
            store_unavailable("fatal", "the store is temporarily unavailable")
        }
        other => {
            tracing::error!(error = %other, "store failure");
            server_error("fatal", "internal error")
        }
    }
}

/// The version named by `If-Match`, if any.
///
/// FHIR uses weak ETags (`W/"3"`), so the prefix and quotes are stripped. A
/// header that is present but unparseable is *not* silently ignored: a client
/// asking for optimistic concurrency and not getting it would be worse than an
/// error, because it would believe a write was checked when it was not.
#[allow(clippy::result_large_err)]
fn if_match(headers: &HeaderMap) -> Result<Option<i64>, AxumResponse> {
    let mut values = headers.get_all(header::IF_MATCH).iter();
    let Some(raw) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(outcome(
            StatusCode::BAD_REQUEST,
            "error",
            "structure",
            "If-Match must not appear more than once",
        ));
    }
    let text = raw.to_str().map(str::trim).unwrap_or("");
    let version = text
        .strip_prefix("W/\"")
        .and_then(|s| s.strip_suffix('"'))
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|d| d.parse::<i64>().ok());
    version.map(Some).ok_or_else(|| {
        outcome(
            StatusCode::BAD_REQUEST,
            "error",
            "structure",
            "If-Match is not a version",
        )
    })
}

/// A JSON value in which no object gives a key twice (`SV2.3b`).
/// `serde_json` keeps the last of the two and says nothing, so a body is read
/// once more to look.
struct UniqueKeys;

impl<'de> serde::Deserialize<'de> for UniqueKeys {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(UniqueKeys)
    }
}

// Every kind of JSON value has a visitor: one without would be refused as if it
// were a repeated key. `arbitrary_precision` hands some numbers over as an
// object of one key.
impl<'de> serde::de::Visitor<'de> for UniqueKeys {
    type Value = UniqueKeys;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JSON")
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(UniqueKeys)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(UniqueKeys)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(UniqueKeys)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(UniqueKeys)
    }

    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(UniqueKeys)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(UniqueKeys)
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<UniqueKeys>()?.is_some() {}
        Ok(UniqueKeys)
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut seen = std::collections::HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !seen.insert(key) {
                return Err(serde::de::Error::custom("duplicate key"));
            }
            map.next_value::<UniqueKeys>()?;
        }
        Ok(UniqueKeys)
    }
}

/// Parse a request body as a FHIR resource of the expected type.
#[allow(clippy::result_large_err)]
fn parse_body(bytes: &Bytes, rtype: &str) -> Result<serde_json::Value, AxumResponse> {
    let v: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| {
        outcome(
            StatusCode::BAD_REQUEST,
            "error",
            "structure",
            &format!(
                "body is not valid JSON (line {}, column {})",
                e.line(),
                e.column()
            ),
        )
    })?;
    // It parsed, so the only thing left to refuse is a repeated key. The key is
    // not named: it is the client's text (`SV2.7`).
    if let Err(e) = serde_json::from_slice::<UniqueKeys>(bytes) {
        return Err(outcome(
            StatusCode::BAD_REQUEST,
            "error",
            "structure",
            &format!(
                "body gives a key twice in one object (line {}, column {})",
                e.line(),
                e.column()
            ),
        ));
    }
    match v.get("resourceType").and_then(serde_json::Value::as_str) {
        Some(t) if t == rtype => Ok(v),
        Some(_) => Err(outcome_at(
            StatusCode::BAD_REQUEST,
            "error",
            "invariant",
            "the body's resourceType does not match the type in the URL",
            Some(&format!("{rtype}.resourceType")),
        )),
        None => Err(outcome_at(
            StatusCode::BAD_REQUEST,
            "error",
            "required",
            "resource has no resourceType",
            Some(rtype),
        )),
    }
}

/// Wrap ids in a searchset Bundle.
fn bundle(kind: &str, entries: Vec<serde_json::Value>, total: Option<i64>) -> serde_json::Value {
    let mut b = serde_json::json!({
        "resourceType": "Bundle",
        "type": kind,
        "entry": entries,
    });
    if let (Some(t), Some(o)) = (total, b.as_object_mut()) {
        o.insert("total".to_string(), serde_json::json!(t));
    }
    b
}

/// Record a disclosure (PR12.5).
///
/// A store that logs only mutations cannot answer "who looked at this patient",
/// which is the question an audit usually opens with — so this is a read-path
/// obligation, and reads are where it is easiest to forget.
///
/// A logging failure **fails the request** (`PR12.5`: every read appends an
/// access record): the caller gets a 503 OperationOutcome and no content,
/// because a disclosure nobody recorded is the thing an access review cannot
/// recover from. A deployment that would rather serve than refuse sets
/// `FHIR_AXUM_DISCLOSURE_FAIL_OPEN=true`, read once at boot and warned about;
/// the failure is then logged and the request proceeds.
// Eight parameters, which clippy dislikes. They are the columns of one access
// log row; grouping them into a struct would mean building that struct at every
// call site to satisfy a lint, and the call sites are where forgetting a field
// would be easiest to miss.
// `result_large_err`: the error is the response, as for `version_of`.
#[allow(clippy::too_many_arguments, clippy::result_large_err)]
pub(crate) async fn disclose(
    store: &store::AnyStore,
    audit: &Audit,
    interaction: &str,
    rtype: Option<&str>,
    id: Option<&str>,
    version_id: Option<i64>,
    outcome: &str,
    result_count: Option<i64>,
) -> Result<(), AxumResponse> {
    let rec = fhir_sqlite_store::AccessRecord {
        audit: audit.clone(),
        interaction: interaction.to_string(),
        rtype: rtype.map(str::to_string),
        id: id.map(str::to_string),
        version_id,
        outcome: outcome.to_string(),
        result_count,
    };
    match store.log_access(&rec).await {
        Ok(()) => Ok(()),
        Err(e) => unrecorded(&e, interaction),
    }
}

/// Record the disclosure of a list: the row for the request and one for each
/// resource it returns (`SV3.12`), in one call to the store. It fails as
/// [`disclose`] does.
#[allow(clippy::result_large_err)]
pub(crate) async fn disclose_all(
    store: &store::AnyStore,
    records: &[fhir_sqlite_store::AccessRecord],
) -> Result<(), AxumResponse> {
    let Some(first) = records.first() else {
        return Ok(());
    };
    match store.log_access_batch(records).await {
        Ok(()) => Ok(()),
        Err(e) => unrecorded(&e, &first.interaction),
    }
}

/// What a request whose disclosure was not recorded gets (`PR12.5`).
#[allow(clippy::result_large_err)]
fn unrecorded(e: &dyn std::fmt::Display, interaction: &str) -> Result<(), AxumResponse> {
    tracing::error!(error = %e, interaction, "failed to record a disclosure");
    if disclosure_fails_open() {
        return Ok(());
    }
    Err(store_unavailable(
        "error",
        "the disclosure could not be recorded, so nothing is returned (PR12.5)",
    ))
}

/// A disclosure row of a request that was answered: for the request itself,
/// or for one resource returned by it.
pub(crate) fn disclosed(
    audit: &Audit,
    interaction: &str,
    rtype: Option<&str>,
    id: Option<&str>,
    version_id: Option<i64>,
    result_count: usize,
) -> fhir_sqlite_store::AccessRecord {
    fhir_sqlite_store::AccessRecord {
        audit: audit.clone(),
        interaction: interaction.to_string(),
        rtype: rtype.map(str::to_string),
        id: id.map(str::to_string),
        version_id,
        outcome: "ok".to_string(),
        result_count: i64::try_from(result_count).ok(),
    }
}

static DISCLOSURE_FAIL_OPEN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Set once at boot from `FHIR_AXUM_DISCLOSURE_FAIL_OPEN`. Unset (and so in
/// every test) is fail-closed.
pub fn set_disclosure_fail_open(fail_open: bool) {
    DISCLOSURE_FAIL_OPEN.store(fail_open, std::sync::atomic::Ordering::Relaxed);
}

fn disclosure_fails_open() -> bool {
    DISCLOSURE_FAIL_OPEN.load(std::sync::atomic::Ordering::Relaxed)
}

/// `POST /{version}/{type}` — create.
///
/// FHIR lets the server assign the id. The storage layer requires one, so a
/// body without an id gets a UUID here — and *never* reuses a client-supplied
/// id on POST, which is what `PUT` is for.
#[debug_handler]
async fn create(
    Path((version, rtype)): Path<(String, String)>,
    Extension(ServiceBase(base)): Extension<ServiceBase>,
    Extension(audit): Extension<Audit>,
    headers: HeaderMap,
    body: Bytes,
) -> AxumResponse {
    let store = match version_of(&version) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if let Err(r) = refuse_if_match(&headers, "create") {
        return r;
    }
    let mut resource = match parse_body(&body, &rtype) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let id = uuid::Uuid::new_v4().to_string();
    if let Some(obj) = resource.as_object_mut() {
        obj.insert("id".to_string(), serde_json::json!(id));
    }

    // `If-None-Exist` makes this a conditional create (SV2.14). The store's
    // `conditional_create_audited` holds its write gate across the
    // search-then-create, so the sequence is indivisible with respect to
    // other writers.
    let release_url = format!("{base}/{version}");
    let mut conditions = headers.get_all("if-none-exist").iter();
    if let Some(raw) = conditions.next() {
        // Checking one of two and ignoring the other could create a duplicate
        // or wrongly suppress a create (SV2.14).
        if conditions.next().is_some() {
            return outcome(
                StatusCode::BAD_REQUEST,
                "error",
                "structure",
                "If-None-Exist must not appear more than once",
            );
        }
        return conditional_create(store, &release_url, &rtype, raw, &resource, &audit).await;
    }

    match store.put_audited(&resource, None, &audit).await {
        Ok(out) => created_response(&release_url, &rtype, &out, &resource),
        Err(e) => store_error_for(Some(&rtype), e),
    }
}

async fn conditional_create(
    store: &store::AnyStore,
    release_url: &str,
    rtype: &str,
    raw: &HeaderValue,
    resource: &serde_json::Value,
    audit: &Audit,
) -> AxumResponse {
    // Present-but-unreadable must be an error, not an unconditional create:
    // dropping the precondition silently is the duplicate-writing failure
    // the header exists to prevent (SV2.14, SV2.5's reason).
    let Some(criteria): Option<Vec<(String, String)>> = raw
        .to_str()
        .ok()
        .filter(|s| !s.trim().is_empty())
        .and_then(|s| serde_urlencoded::from_str::<Vec<(String, String)>>(s).ok())
        .filter(|c| !c.is_empty())
    else {
        return outcome(
            StatusCode::BAD_REQUEST,
            "error",
            "invalid",
            "the If-None-Exist header is not readable as search criteria",
        );
    };
    match store
        .conditional_create_audited(rtype, &criteria, resource, audit)
        .await
    {
        Ok(fhir_sqlite_store::CondCreate::Created(out)) => {
            created_response(release_url, rtype, &out, resource)
        }
        // Exactly one match: FHIR says return it unchanged. The read goes
        // through the same disclosure logging as `GET` — a returned resource
        // is a disclosure whichever verb carried it.
        Ok(fhir_sqlite_store::CondCreate::Existing(existing_id)) => {
            match store.get_versioned(rtype, &existing_id).await {
                Ok(Some(got)) => {
                    let (mut body, v) = (got.resource, got.version_id);
                    stamp_version(&mut body, v, &got.last_updated);
                    let v = Some(v);
                    if let Err(r) = disclose(
                        store,
                        audit,
                        "conditional-create",
                        Some(rtype),
                        Some(&existing_id),
                        v,
                        "existing",
                        Some(1),
                    )
                    .await
                    {
                        return r;
                    }
                    fhir_json(StatusCode::OK, &body, v)
                }
                Ok(None) => server_error("error", "the matched resource could not be read back"),
                Err(e) => store_error_for(Some(rtype), e),
            }
        }
        Ok(fhir_sqlite_store::CondCreate::Multiple) => {
            multiple_matches(
                store,
                audit,
                "conditional-create",
                rtype,
                "If-None-Exist matched more than one resource; the criteria are not selective \
                 enough",
            )
            .await
        }
        Err(e) => store_error_for(Some(rtype), e),
    }
}

/// The `201 Created` response both the plain and conditional create share.
fn created_response(
    release_url: &str,
    rtype: &str,
    out: &fhir_sqlite_store::PutOutcome,
    resource: &serde_json::Value,
) -> AxumResponse {
    let mut stamped = resource.clone();
    stamp_version(&mut stamped, out.version_id, &out.last_updated);
    let mut res = fhir_json(StatusCode::CREATED, &stamped, Some(out.version_id));
    insert_location(&mut res, release_url, rtype, &out.id, out.version_id);
    res
}

/// `PUT /{version}/{type}/{id}` — update, or create at a client-chosen id.
#[debug_handler]
async fn update(
    Path((version, rtype, id)): Path<(String, String, String)>,
    Extension(ServiceBase(base)): Extension<ServiceBase>,
    Extension(audit): Extension<Audit>,
    headers: HeaderMap,
    body: Bytes,
) -> AxumResponse {
    let store = match version_of(&version) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let mut resource = match parse_body(&body, &rtype) {
        Ok(v) => v,
        Err(r) => return r,
    };
    // A body whose id disagrees with the URL (or is not a string) is a mistake
    // worth refusing rather than silently overwriting.
    match resource.get("id") {
        Some(serde_json::Value::String(b)) if b != &id => {
            return outcome_at(
                StatusCode::BAD_REQUEST,
                "error",
                "invariant",
                "the body id does not match the id in the URL",
                Some(&format!("{rtype}.id")),
            );
        }
        Some(serde_json::Value::String(_)) => {}
        Some(_) => {
            return outcome_at(
                StatusCode::BAD_REQUEST,
                "error",
                "invariant",
                "body id must be a string matching the URL",
                Some(&format!("{rtype}.id")),
            );
        }
        None => {
            return outcome_at(
                StatusCode::BAD_REQUEST,
                "error",
                "required",
                "PUT body must include an id matching the id in the URL (SV2.3a)",
                Some(&format!("{rtype}.id")),
            );
        }
    }
    let mut expected = match if_match(&headers) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match create_only(&headers) {
        Ok(false) => {}
        // To the store, version 0 means that there is no current resource.
        Ok(true) if expected.is_none_or(|v| v == 0) => expected = Some(0),
        // A version must match, and nothing may be there (`SV2.22`).
        Ok(true) => {
            return outcome(
                StatusCode::PRECONDITION_FAILED,
                "error",
                "conflict",
                "If-Match names a version and If-None-Match: * forbids any",
            )
        }
        Err(r) => return r,
    }
    match store.put_audited(&resource, expected, &audit).await {
        Ok(out) => {
            stamp_version(&mut resource, out.version_id, &out.last_updated);
            let status = if out.created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            let mut res = fhir_json(status, &resource, Some(out.version_id));
            if out.created {
                insert_location(
                    &mut res,
                    &format!("{base}/{version}"),
                    &rtype,
                    &out.id,
                    out.version_id,
                );
            }
            res
        }
        Err(e) => refused_write(store, &audit, "update", &rtype, &id, e).await,
    }
}

/// Whether a `PUT` says `If-None-Match: *`: write only where there is no
/// current resource (`SV2.22`). No other value is served, and one that is not
/// checked is refused rather than ignored.
#[allow(clippy::result_large_err)]
fn create_only(headers: &HeaderMap) -> Result<bool, AxumResponse> {
    let mut values = headers.get_all(header::IF_NONE_MATCH).iter();
    let Some(raw) = values.next() else {
        return Ok(false);
    };
    if values.next().is_none() && raw.to_str().is_ok_and(|v| v.trim() == "*") {
        return Ok(true);
    }
    Err(outcome(
        StatusCode::BAD_REQUEST,
        "error",
        "not-supported",
        "PUT serves no If-None-Match but * (SV2.22)",
    ))
}

/// Refuse `If-Match` on a write that cannot check it (`SV2.5b`).
#[allow(clippy::result_large_err)]
fn refuse_if_match(headers: &HeaderMap, what: &str) -> Result<(), AxumResponse> {
    if headers.contains_key(header::IF_MATCH) {
        return Err(outcome(
            StatusCode::BAD_REQUEST,
            "error",
            "not-supported",
            &format!("If-Match is not supported on {what}; refusing rather than ignoring it"),
        ));
    }
    Ok(())
}

/// `DELETE /{version}/{type}/{id}`
///
/// Without `If-Match`, deleting something already gone is not an error: FHIR
/// treats delete as idempotent, and a client retrying after a dropped response
/// must not get a failure for having succeeded. With it, the store checks the
/// version in the deleting transaction and a mismatch is `412` (`SV2.5a`).
#[debug_handler]
async fn delete_(
    Path((version, rtype, id)): Path<(String, String, String)>,
    Extension(audit): Extension<Audit>,
    headers: HeaderMap,
) -> AxumResponse {
    let store = match version_of(&version) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let expected = match if_match(&headers) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match store
        .delete_expected_audited(&rtype, &id, expected, &audit)
        .await
    {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => refused_write(store, &audit, "delete", &rtype, &id, e).await,
    }
}

/// `DELETE /{version}/{type}?params` — conditional delete (`SV2.19`).
///
/// The query string is search criteria, read the same way a type-level
/// search's is (`SV2.12`, `SV2.13`). No-match and single-match both answer
/// `204`: deletion is idempotent, the same rule instance-level `delete_`
/// rests on, and a criteria set matching nothing has already reached the
/// end state a matching-and-deleting request would produce.
#[debug_handler]
async fn conditional_delete(
    Path((version, rtype)): Path<(String, String)>,
    Query(criteria): Query<Vec<(String, String)>>,
    Extension(audit): Extension<Audit>,
    headers: HeaderMap,
) -> AxumResponse {
    let store = match version_of(&version) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if let Err(r) = refuse_if_match(&headers, "conditional delete") {
        return r;
    }
    let mut criteria = criteria;
    criteria.retain(|(k, _)| k != "_format");
    // Empty criteria match every resource of the type. Refusing this rather
    // than treating it as a search-and-maybe-delete-one is the same
    // principle SV2.13 states for a dropped filter, aimed at a sharper
    // failure: silently allowing it turns one missing query parameter into
    // a request that deletes the whole type the moment it happens to
    // contain exactly one resource (SV2.19).
    if criteria.is_empty() {
        return outcome(
            StatusCode::BAD_REQUEST,
            "error",
            "required",
            "conditional delete requires at least one search parameter (SV2.19); \
             DELETE on an id deletes one resource, DELETE with no criteria matches every \
             resource of the type",
        );
    }
    match store
        .conditional_delete_audited(&rtype, &criteria, &audit)
        .await
    {
        Ok(fhir_sqlite_store::CondDelete::NoMatch | fhir_sqlite_store::CondDelete::Deleted) => {
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(fhir_sqlite_store::CondDelete::Multiple) => {
            multiple_matches(
                store,
                &audit,
                "conditional-delete",
                &rtype,
                "the delete criteria matched more than one resource; the criteria are not \
                 selective enough",
            )
            .await
        }
        Err(e) => store_error(e),
    }
}

/// `SV2.16`: more included resources than this refuses the request.
const INCLUDE_CAP: u16 = 1000;
/// One extra result lets a single read detect the usual overflow.
const INCLUDE_PAGE: u16 = INCLUDE_CAP + 1;

/// Spec P6.3: `_count` defaults to 50 (when absent) and is at most 1000.
// RCA-IN-3: absent only (P6.3: the default page size)
const DEFAULT_COUNT: i64 = 50;
const MAX_COUNT: i64 = 1000;

/// A page size from a supplied `_count` query value.
///
/// A value that is not an integer from 1 to `MAX_COUNT` is an error naming
/// the parameter (RCA-IN-2): never replaced by the default, lowered to the
/// cap or raised to 1. `DEFAULT_COUNT` applies only when `_count` is absent.
fn page_count(raw: &str) -> Result<i64, String> {
    match raw.parse::<i64>() {
        Ok(n) if (1..=MAX_COUNT).contains(&n) => Ok(n),
        _ => Err(format!(
            "_count must be an integer from 1 to {MAX_COUNT} (P6.3)"
        )),
    }
}

/// An offset from a supplied `_offset` query value: an integer of 0 or more.
fn page_offset(raw: &str) -> Result<i64, String> {
    match raw.parse::<i64>() {
        Ok(n) if n >= 0 => Ok(n),
        _ => Err("_offset must be an integer of 0 or more (P6.3)".to_string()),
    }
}

/// Whether a supplied `_total` value asks for a total: `none`, `estimate` or
/// `accurate`; anything else is an error.
fn parse_total(raw: &str) -> Result<bool, String> {
    match raw {
        "none" => Ok(false),
        "estimate" | "accurate" => Ok(true),
        _ => Err("_total must be none, estimate or accurate (P6.3)".to_string()),
    }
}

fn invalid_param(message: &str) -> AxumResponse {
    outcome(StatusCode::BAD_REQUEST, "error", "invalid", message)
}

#[cfg(test)]
mod page_count_tests {
    use super::*;

    #[test]
    fn in_range_values_pass_through() {
        assert_eq!(page_count("1"), Ok(1));
        assert_eq!(page_count("200"), Ok(200));
        assert_eq!(page_count("1000"), Ok(1000));
    }

    #[test]
    fn out_of_range_or_malformed_is_an_error_naming_the_parameter() {
        for raw in [
            "0",
            "-5",
            "1001",
            "9223372036854775807",
            "abc",
            "",
            "1.5",
            "99999999999999999999",
        ] {
            let err = page_count(raw).expect_err(raw);
            assert!(err.starts_with("_count must be"), "{raw:?}: {err}");
            assert!(!err.contains(&format!("{raw:?}")), "echoed (SV2.7): {err}");
        }
    }

    #[test]
    fn offset_accepts_zero_and_up_and_rejects_the_rest() {
        assert_eq!(page_offset("0"), Ok(0));
        assert_eq!(page_offset("25"), Ok(25));
        for raw in ["-1", "x", "", "1.5", "99999999999999999999"] {
            let err = page_offset(raw).expect_err(raw);
            assert!(err.starts_with("_offset must be"), "{raw:?}: {err}");
        }
    }

    #[test]
    fn total_accepts_the_three_codes_and_rejects_the_rest() {
        assert_eq!(parse_total("none"), Ok(false));
        assert_eq!(parse_total("estimate"), Ok(true));
        assert_eq!(parse_total("accurate"), Ok(true));
        for raw in ["", "yes", "NONE", "true"] {
            let err = parse_total(raw).expect_err(raw);
            assert!(err.starts_with("_total must be"), "{raw:?}: {err}");
        }
    }

    #[test]
    fn capability_statement_is_valid_in_every_release() {
        use serde_json::Value;
        // The statement is large; name where the two part, not all of both.
        fn first_difference(a: &Value, b: &Value, at: &str) -> Option<String> {
            match (a, b) {
                (Value::Object(x), Value::Object(y)) => {
                    x.keys()
                        .chain(y.keys())
                        .find_map(|k| match (x.get(k), y.get(k)) {
                            (Some(a), Some(b)) => first_difference(a, b, &format!("{at}/{k}")),
                            (a, b) => Some(format!("{at}/{k}: sent {a:?}, model kept {b:?}")),
                        })
                }
                (Value::Array(x), Value::Array(y)) if x.len() == y.len() => x
                    .iter()
                    .zip(y)
                    .enumerate()
                    .find_map(|(i, (a, b))| first_difference(a, b, &format!("{at}/{i}"))),
                _ => (a != b).then(|| format!("{at}: sent {a}, model kept {b}")),
            }
        }

        // Deserialize into the release's own model and write it back: a
        // missing element fails the first step, an element the release does
        // not have is dropped and fails the comparison (audit F-126).
        macro_rules! check {
            ($release:ident, $asset:literal) => {{
                let bytes = std::fs::read(
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../fhir-sqlite/crates/fhir-sqlite-map/assets")
                        .join($asset),
                )
                .expect("asset");
                let map = fhir_sqlite_map::model::RelMap::from_gz_bytes(&bytes).expect("map");
                for terminology in [false, true] {
                    let mut sent = capability_statement(&map, terminology, "2026-12-04T00:00:00Z");
                    let parsed: fhir::$release::resources::CapabilityStatement =
                        serde_json::from_value(sent.clone()).expect($asset);
                    let issues = fhir::validate::Validate::validate(&parsed);
                    assert!(
                        issues.is_empty(),
                        "{} terminology={terminology}: validation issues: {issues:?}",
                        $asset
                    );
                    let mut back = serde_json::to_value(parsed).expect("serialize");
                    for side in [&mut sent, &mut back] {
                        side.as_object_mut().expect("object").remove("resourceType");
                    }
                    let differs = first_difference(&sent, &back, "");
                    assert_eq!(differs, None, "{} terminology={terminology}", $asset);
                }
            }};
        }
        check!(r3, "fhir-sqlite-relmap-r3.json.gz");
        check!(r4, "fhir-sqlite-relmap-r4.json.gz");
        check!(r5, "fhir-sqlite-relmap-r5.json.gz");
    }

    type TermOpSet = std::collections::BTreeSet<(String, String)>;

    fn parse_guide_terminology_ops(markdown: &str) -> (TermOpSet, TermOpSet) {
        let mut served = TermOpSet::new();
        let mut unserved = TermOpSet::new();
        let mut in_ops = false;
        for line in markdown.lines() {
            if let Some(h) = line.strip_prefix("## ") {
                in_ops = h.trim() == "Operations";
                continue;
            }
            if !in_ops || !line.starts_with('|') {
                continue;
            }
            let cols: Vec<&str> = line.split('|').map(str::trim).collect();
            if cols.len() < 3 || cols[1] == "Operation" || cols[1].starts_with("---") {
                continue;
            }
            let status = cols[2];
            if !matches!(status, "•" | "~" | "—") {
                continue;
            }
            let mut rest = cols[1];
            let mut row_ops = Vec::new();
            while let Some(open) = rest.find('`') {
                let after = &rest[open + 1..];
                let Some(close) = after.find('`') else {
                    break;
                };
                let token = &after[..close];
                if let Some((rtype, op)) = token.split_once("/$") {
                    if matches!(rtype, "CodeSystem" | "ValueSet" | "ConceptMap") {
                        row_ops.push((rtype.to_string(), op.to_string()));
                    }
                }
                rest = &after[close + 1..];
            }
            if row_ops.is_empty() {
                continue;
            }
            let target = if status == "—" {
                &mut unserved
            } else {
                &mut served
            };
            target.extend(row_ops);
        }
        assert!(
            served.is_disjoint(&unserved),
            "guide classifies the same terminology op as both served and unserved: {:?}",
            served.intersection(&unserved).collect::<Vec<_>>()
        );
        (served, unserved)
    }

    #[test]
    fn terminology_support_table_agrees_with_capability_statement_loaded_and_unloaded() {
        use std::collections::BTreeSet;
        let doc = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../doc/fhir-feature-support.md"),
        )
        .expect("doc/fhir-feature-support.md");
        let (served, unserved) = parse_guide_terminology_ops(&doc);
        assert!(unserved.contains(&("CodeSystem".into(), "validate-code".into())));
        assert!(unserved.contains(&("ValueSet".into(), "validate-code".into())));
        assert!(unserved.contains(&("ConceptMap".into(), "translate".into())));

        let load_narrowed = |asset: &str| {
            let bytes = std::fs::read(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../fhir-sqlite/crates/fhir-sqlite-map/assets")
                    .join(asset),
            )
            .expect("asset");
            let mut map = fhir_sqlite_map::model::RelMap::from_gz_bytes(&bytes).expect("relmap");
            map.resources.retain(|k, _| {
                matches!(
                    k.as_str(),
                    "CodeSystem" | "ValueSet" | "ConceptMap" | "Patient"
                )
            });
            map
        };

        let declared_term_ops = |map: &fhir_sqlite_map::model::RelMap, loaded: bool| {
            let stmt = capability_statement(map, loaded, "2026-12-09T00:00:00Z");
            let mut ops = BTreeSet::new();
            for r in stmt["rest"][0]["resource"].as_array().expect("resources") {
                let rtype = r["type"].as_str().unwrap_or_default();
                if matches!(rtype, "CodeSystem" | "ValueSet" | "ConceptMap") {
                    for op in r["operation"].as_array().into_iter().flatten() {
                        ops.insert((
                            rtype.to_string(),
                            op["name"].as_str().expect("op name").to_string(),
                        ));
                    }
                }
            }
            ops
        };

        for asset in [
            "fhir-sqlite-relmap-r4.json.gz",
            "fhir-sqlite-relmap-r5.json.gz",
        ] {
            let map = load_narrowed(asset);
            assert!(
                declared_term_ops(&map, false).is_empty(),
                "{asset}: unloaded server must declare zero terminology ops"
            );
            let declared_loaded = declared_term_ops(&map, true);
            assert_eq!(
                declared_loaded, served,
                "{asset}: loaded server ops must match guide served row"
            );
            assert!(declared_loaded.is_disjoint(&unserved));
        }

        // STU3 hoists resource operations onto rest[0].operation as References.
        let r3 = load_narrowed("fhir-sqlite-relmap-r3.json.gz");
        let r3_op_names = |loaded: bool| -> BTreeSet<String> {
            capability_statement(&r3, loaded, "2026-12-09T00:00:00Z")["rest"][0]["operation"]
                .as_array()
                .expect("r3 rest operations")
                .iter()
                .filter_map(|o| o["name"].as_str().map(str::to_string))
                .collect()
        };
        assert_eq!(r3_op_names(false), BTreeSet::from(["export".to_string()]));
        let mut want_r3: BTreeSet<String> = served.iter().map(|(_, op)| op.clone()).collect();
        want_r3.insert("export".to_string());
        assert_eq!(r3_op_names(true), want_r3);

        // Mutation check (T11.10 / FerroTERM task 2): dropping CodeSystem/$subsumes
        // or promoting $validate-code in the guide breaks bidirectional equality.
        let r5 = load_narrowed("fhir-sqlite-relmap-r5.json.gz");
        let declared_r5 = declared_term_ops(&r5, true);
        let dropped_subsumes = doc.replace("`CodeSystem/$subsumes`, ", "");
        assert_ne!(
            parse_guide_terminology_ops(&dropped_subsumes).0,
            declared_r5
        );
        let promoted_validate = doc.replace(
            "| `CodeSystem/$validate-code`, `ValueSet/$validate-code`, `ConceptMap/$translate` | — |",
            "| `CodeSystem/$validate-code`, `ValueSet/$validate-code`, `ConceptMap/$translate` | ~ |",
        );
        assert_ne!(
            parse_guide_terminology_ops(&promoted_validate).0,
            declared_r5
        );
    }

    #[test]
    fn stored_history_stamps_become_instants() {
        for (stored, wanted) in [
            // SQLite: UTC, no offset.
            ("2026-12-04 10:00:00.822181", "2026-12-04T10:00:00.822181Z"),
            ("2026-12-04 10:00:00.000000", "2026-12-04T10:00:00Z"),
            // PostgreSQL: the session's offset, hours or hours and minutes.
            ("2026-12-04 10:00:00.5+00", "2026-12-04T10:00:00.5Z"),
            ("2026-12-04 12:00:00+02", "2026-12-04T10:00:00Z"),
            ("2026-12-04 15:30:00+05:30", "2026-12-04T10:00:00Z"),
        ] {
            assert_eq!(instant(stored).as_deref(), Some(wanted), "{stored}");
        }
        assert_eq!(instant("yesterday"), None);
    }

    /// A stamp nobody can read stays in the audit trail as it is stored, and is
    /// not given out as the resource's time.
    #[test]
    fn an_unreadable_history_stamp_is_kept_as_stored() {
        let entry = |op: char, resource: Option<serde_json::Value>| {
            history_entry(
                "r5",
                "Patient",
                "p",
                HistEntry {
                    version_id: 3,
                    op,
                    last_updated: "garbled".into(),
                    resource,
                },
            )
        };
        let update = entry('U', Some(serde_json::json!({"resourceType": "Patient"})));
        assert_eq!(update["response"]["lastModified"], "garbled");
        assert_eq!(update["resource"]["meta"]["versionId"], "3");
        assert!(update["resource"]["meta"].get("lastUpdated").is_none());
        let deletion = entry('D', None);
        assert_eq!(deletion["response"]["lastModified"], "garbled");
        assert_eq!(deletion["request"]["method"], "DELETE");
        assert!(deletion.get("resource").is_none());
    }

    #[test]
    fn stamp_version_store_error_and_uninitialised_version_of() {
        let mut scalar = serde_json::json!(42);
        stamp_version(&mut scalar, 1, "2026-12-04 10:00:00");
        assert_eq!(scalar, serde_json::json!(42));

        let mut bad_meta = serde_json::json!({"resourceType": "Patient", "meta": "oops"});
        stamp_version(&mut bad_meta, 7, "2026-12-04 10:00:00.5+02");
        assert_eq!(bad_meta["meta"]["versionId"], "7");
        assert_eq!(bad_meta["meta"]["lastUpdated"], "2026-12-04T08:00:00.5Z");

        // The client's own time is not passed off as the server's.
        let mut theirs = serde_json::json!({"meta": {"lastUpdated": "1999-01-01T00:00:00Z"}});
        stamp_version(&mut theirs, 1, "unreadable");
        assert!(theirs["meta"].get("lastUpdated").is_none());

        assert_eq!(
            store_error(store::StoreFailure::Unsupported("u".into())).status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            store_error(store::StoreFailure::Conflict {
                expected: 1,
                found: 2
            })
            .status(),
            StatusCode::PRECONDITION_FAILED
        );
        assert_eq!(
            store_error(store::StoreFailure::Invalid {
                path: "p".into(),
                msg: "m".into()
            })
            .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        for (path, msg) in [
            ("", fhir_sqlite_map::shred::MISSING_REQUIRED),
            ("Patient", "resource must be a JSON object"),
            ("Patient.birthDate", "invalid date"),
            ("name", "expected an array"),
        ] {
            assert_eq!(
                store_error_for(
                    Some("Patient"),
                    store::StoreFailure::Invalid {
                        path: path.into(),
                        msg: msg.into(),
                    }
                )
                .status(),
                StatusCode::UNPROCESSABLE_ENTITY
            );
        }
        assert_eq!(
            invalid_issue_code("choice element also present as \"valueString\""),
            "invariant"
        );
        let unavailable = store_error(store::StoreFailure::Unavailable("down".into()));
        assert_eq!(unavailable.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(unavailable.headers()[header::RETRY_AFTER], "2");
        assert_eq!(
            store_error(store::StoreFailure::Other("boom".into())).status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );

        // `version_of` before `store::init` returns 503.
        let uninitialised = version_of("r5").err().expect("503");
        assert_eq!(uninitialised.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(uninitialised.headers()[header::RETRY_AFTER], "2");
    }
}

/// Parse and validate one `_include`/`_revinclude` value (`SV2.16`):
/// `<type>:<param>` with an optional third segment. Everything invalid is
/// refused **by name** — a silently dropped include returns less than the
/// client asked for while looking complete.
fn include_spec(
    store: &store::AnyStore,
    spec: &str,
    rev: bool,
    searched: &str,
) -> Result<(String, String, Option<String>), Box<AxumResponse>> {
    let what = if rev { "_revinclude" } else { "_include" };
    let refuse = |msg: String| {
        Err(Box::new(outcome(
            StatusCode::BAD_REQUEST,
            "error",
            "not-supported",
            &msg,
        )))
    };
    let parts: Vec<&str> = spec.split(':').collect();
    if parts.contains(&"iterate") {
        return refuse(format!(
            "{what}: iterated includes (:iterate) are not served (SV2.16)"
        ));
    }
    let [src, param, rest @ ..] = parts.as_slice() else {
        return refuse(format!("{what}: expected <type>:<param> (SV2.16)"));
    };
    if rest.len() > 1 {
        return refuse(format!(
            "{what}: expected <type>:<param>[:<target-type>] (SV2.16)"
        ));
    }
    let target = rest.first().map(|s| (*s).to_string());
    if !rev && *src != searched {
        return refuse(format!(
            "{what}: the source type must be the searched type (SV2.16)"
        ));
    }
    if rev {
        if let Some(t) = &target {
            if t != searched {
                return refuse(format!(
                    "{what}: the target type of a _revinclude is the \
                     searched type (SV2.16)"
                ));
            }
        }
    }
    let Some(rm) = store.map().resources.get(*src) else {
        return refuse(format!("{what}: unknown resource type"));
    };
    let Some(def) = rm.search.iter().find(|d| d.code == *param) else {
        return refuse(format!("{what}: {src} has no such search parameter"));
    };
    let is_ref = def
        .targets
        .iter()
        .any(|t| matches!(t.kind, fhir_sqlite_map::model::TargetKind::Reference { .. }));
    if !is_ref {
        return refuse(format!(
            "{what}: {param:?} is not a reference parameter (SV2.16)"
        ));
    }
    if !rev {
        if let Some(t) = &target {
            if t.is_empty() {
                return refuse(format!(
                    "{what}: target resource type must not be empty (SV2.16)"
                ));
            }
            if !store.map().resources.contains_key(t) {
                return refuse(format!("{what}: unknown target resource type (SV2.16)"));
            }
            let allowed = def.targets.iter().any(|tgt| match &tgt.kind {
                fhir_sqlite_map::model::TargetKind::Reference { types, .. } => {
                    types.is_empty() || types.iter().any(|allowed| allowed == t)
                }
                _ => false,
            });
            if !allowed {
                return refuse(format!(
                    "{what}: target resource type is not valid for {param:?} (SV2.16)"
                ));
            }
        }
    }
    Ok(((*src).to_string(), (*param).to_string(), target))
}

/// How many matches one `_revinclude` search asks about.
const REVINCLUDE_BATCH: usize = 100;

struct SearchParams {
    count: i64,
    offset: i64,
    total: bool,
    criteria: Vec<(String, String)>,
    includes: Vec<String>,
    revincludes: Vec<String>,
}

#[allow(clippy::result_large_err)]
fn parse_search_params(params: Vec<(String, String)>) -> Result<SearchParams, AxumResponse> {
    // `_count`/`_offset`/`_total` are FHIR control parameters, not search
    // criteria; passing them through would look like an unknown search
    // parameter and fail the whole request.
    let mut parsed = SearchParams {
        count: DEFAULT_COUNT, // RCA-IN-3: absent only (P6.3)
        offset: 0,
        total: false,
        criteria: Vec::new(),
        includes: Vec::new(),
        revincludes: Vec::new(),
    };
    for (k, v) in params {
        match k.as_str() {
            "_count" => parsed.count = page_count(&v).map_err(|m| invalid_param(&m))?,
            "_offset" => parsed.offset = page_offset(&v).map_err(|m| invalid_param(&m))?,
            "_total" => parsed.total = parse_total(&v).map_err(|m| invalid_param(&m))?,
            "_include" => parsed.includes.push(v),
            "_revinclude" => parsed.revincludes.push(v),
            "_format" => {}
            // Iteration is transitive closure; refusing by name beats
            // pretending to bound it (SV2.16).
            "_include:iterate" | "_revinclude:iterate" => {
                return Err(outcome(
                    StatusCode::BAD_REQUEST,
                    "error",
                    "not-supported",
                    "iterated includes (:iterate) are not served (SV2.16)",
                ));
            }
            _ => parsed.criteria.push((k, v)),
        }
    }
    Ok(parsed)
}

type Included = std::collections::BTreeMap<(String, String), Got>;

/// Only resolved resources count towards SV2.16. Keep the same versions for
/// the bundle so a second read cannot change which targets counted.
async fn add_includes(
    store: &store::AnyStore,
    included: &mut Included,
    mut candidates: impl Iterator<Item = (String, String)>,
) -> Result<(), AxumResponse> {
    loop {
        // A single match may have more than a page of dangling references.
        let wanted: Vec<_> = candidates
            .by_ref()
            .filter(|key| !included.contains_key(key) && store.map().resources.contains_key(&key.0))
            .take(usize::from(INCLUDE_PAGE))
            .collect();
        if wanted.is_empty() {
            return Ok(());
        }
        let found = store.get_all(&wanted).await.map_err(store_error)?;
        for (key, got) in wanted.into_iter().zip(found) {
            if let Some(got) = got {
                included.insert(key, got);
                if included.len() > usize::from(INCLUDE_CAP) {
                    return Err(outcome(
                        StatusCode::BAD_REQUEST,
                        "error",
                        "too-costly",
                        &format!(
                            "this search would include more than {INCLUDE_CAP} resources; \
                             narrow it (SV2.16)"
                        ),
                    ));
                }
            }
        }
    }
}

async fn resolve_includes(
    store: &store::AnyStore,
    rtype: &str,
    match_ids: &[String],
    includes: &[String],
    revincludes: &[String],
) -> Result<Included, AxumResponse> {
    let mut included = Included::new();
    let match_set: std::collections::HashSet<&str> = match_ids.iter().map(String::as_str).collect();
    let is_match = |t: &str, id: &str| t == rtype && match_set.contains(id);
    // Validate specs even when `match_ids` is empty so malformed include
    // parameters are always refused by name (SV2.16).
    for spec in includes {
        let (_, param, target) = include_spec(store, spec, false, rtype).map_err(|r| *r)?;
        if match_ids.is_empty() {
            continue;
        }
        let pairs = store
            .refs_of(rtype, match_ids, &param)
            .await
            .map_err(store_error)?;
        let candidates = pairs
            .into_iter()
            .filter(|(t, id)| !is_match(t, id) && target.as_deref().is_none_or(|f| f == t));
        add_includes(store, &mut included, candidates).await?;
    }
    for spec in revincludes {
        let (src, param, _) = include_spec(store, spec, true, rtype).map_err(|r| *r)?;
        for ids in match_ids.chunks(REVINCLUDE_BATCH) {
            let any_of: Vec<String> = ids.iter().map(|id| format!("{rtype}/{id}")).collect();
            let criteria = [(param.clone(), any_of.join(","))];
            let mut offset = 0;
            loop {
                // Matches themselves can occupy slots in a full page. Advance
                // by raw hits even if none of them added a new include.
                let hits = store
                    .search(&src, &criteria, i64::from(INCLUDE_PAGE), offset)
                    .await
                    .map_err(store_error)?;
                let full = hits.len() == usize::from(INCLUDE_PAGE);
                let candidates = hits
                    .into_iter()
                    .filter(|id| !is_match(&src, id))
                    .map(|id| (src.clone(), id));
                add_includes(store, &mut included, candidates).await?;
                if !full {
                    break;
                }
                offset = offset
                    .checked_add(i64::from(INCLUDE_PAGE))
                    .ok_or_else(|| server_error("fatal", "reverse include offset out of range"))?;
            }
        }
    }
    Ok(included)
}

fn search_entry(release_url: &str, t: &str, id: &str, mode: &str, got: Got) -> serde_json::Value {
    let mut resource = got.resource;
    stamp_version(&mut resource, got.version_id, &got.last_updated);
    serde_json::json!({
        "fullUrl": format!("{release_url}/{t}/{id}"),
        "resource": resource,
        "search": { "mode": mode },
    })
}

/// A stored timestamp as an RFC 3339 instant in UTC (SV2.17).
///
/// The backends hand back their own text: SQLite stores UTC with no offset,
/// PostgreSQL renders `2026-12-04 10:00:00.5+02`. Neither is a FHIR instant,
/// nor something `_since` accepts. `None` if it is neither form.
fn instant(stored: &str) -> Option<String> {
    stored
        .parse::<jiff::Timestamp>()
        .or_else(|_| format!("{stored}Z").parse())
        .ok()
        .map(|at| at.to_string())
}

/// Format one history row as a FHIR history Bundle entry, moving
/// `entry.resource` without cloning.
fn history_entry(release_url: &str, rtype: &str, id: &str, e: HistEntry) -> serde_json::Value {
    // A stamp that cannot be read is passed on as stored, and reported, rather
    // than dropped from an audit trail or replaced.
    let last_modified = instant(&e.last_updated).unwrap_or_else(|| {
        tracing::error!(
            rtype,
            version_id = e.version_id,
            "unreadable history timestamp"
        );
        e.last_updated.clone()
    });
    // A deletion is a real entry with no resource. Emitting it is the point:
    // history that hid its deletions would not be an audit trail.
    let method = match e.op {
        'C' => "POST",
        'D' | 'X' => "DELETE",
        _ => "PUT",
    };
    let mut entry = serde_json::json!({
        "fullUrl": format!("{release_url}/{rtype}/{id}"),
        "request": { "method": method, "url": format!("{rtype}/{id}") },
        "response": {
            "status": if e.resource.is_some() { "200" } else { "204" },
            "etag": format!("W/\"{}\"", e.version_id),
            "lastModified": last_modified,
        },
    });
    if let (Some(mut r), Some(o)) = (e.resource, entry.as_object_mut()) {
        stamp_version(&mut r, e.version_id, &e.last_updated);
        o.insert("resource".to_string(), r);
    }
    entry
}

/// `GET /{version}/{type}?name=value…` — search.
#[debug_handler]
async fn search(
    Path((version, rtype)): Path<(String, String)>,
    Query(params): Query<Vec<(String, String)>>,
    Extension(ServiceBase(base)): Extension<ServiceBase>,
    Extension(audit): Extension<Audit>,
) -> AxumResponse {
    let store = match version_of(&version) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let parsed = match parse_search_params(params.clone()) {
        Ok(p) => p,
        Err(r) => return r,
    };
    // One id beyond the page says whether a `next` link is due, with or
    // without `_total` (SV2.12a). `count` is at most `MAX_COUNT`, so there is
    // always room for it.
    let Some(one_past_the_page) = parsed.count.checked_add(1) else {
        return server_error("fatal", "page size out of range");
    };
    let mut page = match store
        .search_full(
            &rtype,
            &parsed.criteria,
            one_past_the_page,
            parsed.offset,
            parsed.total,
        )
        .await
    {
        Ok(p) => p,
        Err(e) => return store_error(e),
    };
    let size = usize::try_from(parsed.count).unwrap_or(usize::MAX);
    let next_offset = (page.ids.len() > size)
        .then(|| parsed.offset.checked_add(parsed.count))
        .flatten();
    page.ids.truncate(size);
    let links = match search_links(&rtype, params, next_offset) {
        Ok(l) => l,
        Err(e) => {
            tracing::error!(error = %e, "failed to encode search links");
            return server_error("fatal", "internal serialization error");
        }
    };
    let included = match resolve_includes(
        store,
        &rtype,
        &page.ids,
        &parsed.includes,
        &parsed.revincludes,
    )
    .await
    {
        Ok(inc) => inc,
        Err(r) => return r,
    };

    let wanted: Vec<_> = page.ids.into_iter().map(|id| (rtype.clone(), id)).collect();
    let found = match store.get_all(&wanted).await {
        Ok(found) => found,
        Err(e) => return store_error(e),
    };
    let release_url = format!("{base}/{version}");
    // A match can disappear between the search and this read.
    let matches = wanted.into_iter().zip(found);
    let returned: Vec<_> = matches
        .filter_map(|(key, got)| Some((key, "match", got?)))
        .chain(included.into_iter().map(|(key, got)| (key, "include", got)))
        .collect();
    let mut records = Vec::with_capacity(returned.len() + 1);
    records.push(disclosed(
        &audit,
        "search",
        Some(&rtype),
        None,
        None,
        returned.len(),
    ));
    let mut entries = Vec::with_capacity(returned.len());
    for ((t, id), mode, got) in returned {
        records.push(disclosed(
            &audit,
            "search",
            Some(&t),
            Some(&id),
            Some(got.version_id),
            1,
        ));
        entries.push(search_entry(&release_url, &t, &id, mode, got));
    }
    if let Err(r) = disclose_all(store, &records).await {
        return r;
    }
    let mut body = bundle("searchset", entries, page.total);
    if let Some(o) = body.as_object_mut() {
        o.insert("link".to_string(), links);
    }
    fhir_json(StatusCode::OK, &body, None)
}

/// A searchset's `self` and, when `next_offset` is given, `next` links
/// (`SV2.12a`).
///
/// Each is relative to the service base (`Patient?…`): this server cannot
/// know the scheme, host or path prefix a fronting proxy publishes, and a
/// guessed absolute link is one a client must refuse to follow with its
/// credential. The parameters are those received, in order, re-encoded;
/// `next` differs only in `_offset`.
fn search_links(
    rtype: &str,
    mut params: Vec<(String, String)>,
    next_offset: Option<i64>,
) -> Result<serde_json::Value, serde_urlencoded::ser::Error> {
    let link = |relation: &str, params: &[(String, String)]| {
        serde_urlencoded::to_string(params).map(|query| {
            let url = if query.is_empty() {
                rtype.to_string()
            } else {
                format!("{rtype}?{query}")
            };
            serde_json::json!({ "relation": relation, "url": url })
        })
    };
    let mut links = vec![link("self", &params)?];
    if let Some(offset) = next_offset {
        params.retain(|(k, _)| k != "_offset");
        params.push(("_offset".to_string(), offset.to_string()));
        links.push(link("next", &params)?);
    }
    Ok(serde_json::Value::Array(links))
}

/// The parameters every history interaction serves, `_count` and `_since`, each
/// absent unless supplied (`SV2.17`). Anything else is refused by name: a
/// silently dropped filter returns more than was asked.
#[allow(clippy::result_large_err)]
fn history_params(
    params: Vec<(String, String)>,
) -> Result<(Option<i64>, Option<String>), AxumResponse> {
    let mut count = None;
    let mut since = None;
    for (k, v) in params {
        match k.as_str() {
            "_format" => {}
            "_count" => count = Some(page_count(&v).map_err(|m| invalid_param(&m))?),
            "_since" => {
                // A malformed instant silently compared as text would return
                // wrong slices while looking right (SV2.17).
                if v.parse::<jiff::Timestamp>().is_err() {
                    return Err(invalid_param("_since must be an RFC 3339 instant (SV2.17)"));
                }
                since = Some(v);
            }
            other => {
                return Err(outcome(
                    StatusCode::BAD_REQUEST,
                    "error",
                    "not-supported",
                    &format!("history does not serve parameter {other:?} (SV2.17)"),
                ));
            }
        }
    }
    Ok((count, since))
}

/// Whether a version was written at or after `since`. A stamp that cannot be
/// read is kept: a filter must not drop a version from the trail by accident.
fn written_since(e: &HistEntry, since: jiff::Timestamp) -> bool {
    instant(&e.last_updated)
        .and_then(|s| s.parse::<jiff::Timestamp>().ok())
        .is_none_or(|at| at >= since)
}

/// `GET /{version}/{type}/{id}/_history` (`SV2.17a`).
#[debug_handler]
async fn history(
    Path((version, rtype, id)): Path<(String, String, String)>,
    Query(params): Query<Vec<(String, String)>>,
    Extension(ServiceBase(base)): Extension<ServiceBase>,
    Extension(audit): Extension<Audit>,
) -> AxumResponse {
    let store = match version_of(&version) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let release_url = format!("{base}/{version}");
    let (count, since) = match history_params(params) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let since = since.and_then(|s| s.parse::<jiff::Timestamp>().ok());
    match store.history(&rtype, &id).await {
        Ok(entries) if entries.is_empty() => {
            if let Err(r) = disclose(
                store,
                &audit,
                "history",
                Some(&rtype),
                Some(&id),
                None,
                "not-found",
                Some(0),
            )
            .await
            {
                return r;
            }
            outcome(
                StatusCode::NOT_FOUND,
                "error",
                "not-found",
                &format!("no {rtype} with that id has history"),
            )
        }
        Ok(mut entries) => {
            if let Some(since) = since {
                entries.retain(|e| written_since(e, since));
            }
            // Every version that matched, however few `_count` lets through.
            let total = i64::try_from(entries.len()).ok();
            let out: Vec<serde_json::Value> = entries
                .into_iter()
                .take(count.map_or(usize::MAX, |n| usize::try_from(n).unwrap_or(usize::MAX)))
                .map(|e| history_entry(&release_url, &rtype, &id, e))
                .collect();
            if let Err(r) = disclose(
                store,
                &audit,
                "history",
                Some(&rtype),
                Some(&id),
                None,
                "ok",
                // What was disclosed, not what matched.
                i64::try_from(out.len()).ok(),
            )
            .await
            {
                return r;
            }
            fhir_json(StatusCode::OK, &bundle("history", out, total), None)
        }
        Err(e) => store_error(e),
    }
}

/// `GET /{version}/{type}/_history` (`SV2.17`).
#[debug_handler]
async fn type_history(
    Path((version, rtype)): Path<(String, String)>,
    Query(params): Query<Vec<(String, String)>>,
    Extension(ServiceBase(base)): Extension<ServiceBase>,
    Extension(audit): Extension<Audit>,
) -> AxumResponse {
    scoped_history(base, version, Some(rtype), params, audit).await
}

/// `GET /{version}/_history` (`SV2.17`).
#[debug_handler]
async fn system_history(
    Path(version): Path<String>,
    Query(params): Query<Vec<(String, String)>>,
    Extension(ServiceBase(base)): Extension<ServiceBase>,
    Extension(audit): Extension<Audit>,
) -> AxumResponse {
    scoped_history(base, version, None, params, audit).await
}

async fn scoped_history(
    base: std::sync::Arc<str>,
    version: String,
    rtype: Option<String>,
    params: Vec<(String, String)>,
    audit: Audit,
) -> AxumResponse {
    let store = match version_of(&version) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let release_url = format!("{base}/{version}");
    let (count, since) = match history_params(params) {
        // RCA-IN-3: the default applies to an absent `_count` only (P6.3).
        Ok((count, since)) => (count.unwrap_or(DEFAULT_COUNT), since),
        Err(r) => return r,
    };
    let rows = match store
        .history_page(rtype.as_deref(), count, since.as_deref())
        .await
    {
        Ok(r) => r,
        Err(e) => return store_error(e),
    };
    // Each resource once, with how many of its versions are returned.
    let mut versions = std::collections::BTreeMap::new();
    for (t, id, _) in &rows {
        *versions.entry((t.clone(), id.clone())).or_insert(0_usize) += 1;
    }
    let mut records = vec![disclosed(
        &audit,
        "history",
        rtype.as_deref(),
        None,
        None,
        rows.len(),
    )];
    records.extend(
        versions
            .into_iter()
            .map(|((t, id), n)| disclosed(&audit, "history", Some(&t), Some(&id), None, n)),
    );
    if let Err(r) = disclose_all(store, &records).await {
        return r;
    }
    let out: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|(t, id, e)| history_entry(&release_url, &t, &id, e))
        .collect();
    // `Bundle.total` is omitted when unknown: `out.len()` is only the page
    // slice capped by `_count`, not the total matching history (`SV2.17`).
    fhir_json(StatusCode::OK, &bundle("history", out, None), None)
}

/// `POST /{version}` — transaction/batch Bundles, refused by name
/// (`SV2.18`): the decision is served to clients, not left as a bare 405.
#[debug_handler]
async fn system_post(Path(version): Path<String>, body: Bytes) -> AxumResponse {
    if let Err(r) = version_of(&version) {
        return r;
    }
    // `Bytes`, not `axum::Json`: the body arrives as application/fhir+json,
    // which the Json extractor answers with 415.
    let b: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return outcome(
                StatusCode::BAD_REQUEST,
                "error",
                "invalid",
                &format!(
                    "body is not valid JSON (line {}, column {})",
                    e.line(),
                    e.column()
                ),
            );
        }
    };
    if b["resourceType"] != "Bundle" {
        return outcome(
            StatusCode::BAD_REQUEST,
            "error",
            "invalid",
            "the system endpoint takes a Bundle (SV2.18)",
        );
    }
    match b["type"].as_str() {
        Some("transaction") => outcome(
            StatusCode::NOT_IMPLEMENTED,
            "error",
            "not-supported",
            "transaction Bundles are not served yet: a FHIR transaction is \
             atomic by definition, and while emulating atomicity by \
             compensation was rejected because readers would observe a \
             half-applied bundle, HTTP Bundle entry dispatch and intra-bundle \
             reference resolution are not built on POST /{version} (SV2.18)",
        ),
        Some("batch") => outcome(
            StatusCode::NOT_IMPLEMENTED,
            "error",
            "not-supported",
            "batch Bundles are not served yet — unbuilt rather than rejected; \
             batch claims no atomicity (SV2.18)",
        ),
        _ => outcome(
            StatusCode::BAD_REQUEST,
            "error",
            "invalid",
            "unsupported Bundle type (SV2.18)",
        ),
    }
}

/// Refuse every FHIR request that lacks a verified credential (`SV3.1`),
/// before any handler — and so any store read — runs.
///
/// A layer rather than a check in each handler: the read handlers once
/// relied on `disclose` to look at the token, and `disclose` only *records*
/// a rejected attempt, so an unauthenticated `GET` was answered with the
/// resource. One gate over the whole router cannot be forgotten by the next
/// handler someone adds. The mutating handlers still call
/// `auth::audit_from` themselves, for the [`Audit`] they pass down.
///
/// The rejected attempt is still disclosure-logged (`PR12.5`) when the
/// path names a mounted version: who tried to read what, unauthenticated,
/// is exactly what an access review asks.
///
/// [`Audit`]: fhir_sqlite_store::Audit
pub(crate) async fn require_credential(
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> AxumResponse {
    match crate::auth::audit_from(request.headers()) {
        Ok(audit) => {
            request.extensions_mut().insert(audit);
            next.run(request).await
        }
        Err(refusal) => {
            let mut segments = request.uri().path().trim_start_matches('/').split('/');
            if let Some(Ok(store)) = segments.next().map(version_of) {
                let plain = |s: &&str| !s.is_empty() && !s.starts_with(['_', '$']);
                let rtype = segments.next().filter(plain);
                let id = rtype.and(segments.next()).filter(plain);
                disclose(
                    store,
                    &crate::auth::rejected_audit(),
                    "unauthenticated",
                    rtype,
                    id,
                    None,
                    "rejected",
                    Some(0),
                )
                .await
                // The refusal carries no content, so it stands even when the
                // attempt could not be recorded.
                .ok();
            }
            refusal
        }
    }
}

/// Refuse unsupported `Accept`/`_format` (`406 Not Acceptable`) and missing
/// or unsupported `Content-Type` on `POST`/`PUT` (`415 Unsupported Media Type`)
/// (`SV2.3a`, **F-174**).
///
/// Sits inside [`require_credential`] so unauthenticated requests still fail
/// with `401` (`SV3.1`), while running before any body extractor or store call.
pub(crate) async fn negotiate_content(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> AxumResponse {
    let is_ndjson = request.uri().path().contains("/$export-file/");

    if let Some(q) = request.uri().query() {
        let Ok(pairs) = serde_urlencoded::from_str::<Vec<(String, String)>>(q) else {
            return outcome(
                StatusCode::BAD_REQUEST,
                "error",
                "invalid",
                "query string is not valid form-urlencoded text",
            );
        };
        let formats: Vec<&str> = pairs
            .iter()
            .filter(|(k, _)| k == "_format")
            .map(|(_, v)| v.as_str())
            .collect();
        if formats.len() > 1 {
            return outcome(
                StatusCode::NOT_ACCEPTABLE,
                "error",
                "not-supported",
                "the `_format` parameter may appear only once (SV2.3a)",
            );
        }
        if let Some(fmt) = formats.first() {
            if !supported_format(fmt, is_ndjson) {
                return outcome(
                    StatusCode::NOT_ACCEPTABLE,
                    "error",
                    "not-supported",
                    "requested `_format` media type is not supported (SV2.3a)",
                );
            }
        } else if let Err(r) = check_accept(request.headers(), is_ndjson) {
            return r;
        }
    } else if let Err(r) = check_accept(request.headers(), is_ndjson) {
        return r;
    }

    if matches!(
        *request.method(),
        axum::http::Method::POST | axum::http::Method::PUT
    ) {
        if let Err(r) = check_content_type(request.headers()) {
            return r;
        }
    }

    next.run(request).await
}

fn supported_format(raw: &str, is_ndjson: bool) -> bool {
    let mut parts = raw.split(';');
    // Unencoded `?_format=application/fhir+json` arrives with `+` decoded as a
    // space by `application/x-www-form-urlencoded`.
    let media = parts
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .replace(' ', "+");
    for param in parts {
        let Some((k, v)) = param.split_once('=') else {
            return false;
        };
        if k.trim().eq_ignore_ascii_case("charset") {
            let val = v.trim().trim_matches('"');
            if !val.eq_ignore_ascii_case("utf-8") {
                return false;
            }
        }
    }
    if is_ndjson {
        matches!(
            media.as_str(),
            "ndjson" | "application/fhir+ndjson" | "application/x-ndjson" | "application/ndjson"
        )
    } else {
        matches!(
            media.as_str(),
            "json" | "application/json" | "application/fhir+json" | "application/json+fhir"
        )
    }
}

#[allow(clippy::result_large_err)]
fn check_accept(headers: &HeaderMap, is_ndjson: bool) -> Result<(), AxumResponse> {
    let accept_vals: Vec<&HeaderValue> = headers.get_all(header::ACCEPT).iter().collect();
    if accept_vals.is_empty() {
        return Ok(());
    }
    let (sent, aliases) = if is_ndjson {
        (
            "application/fhir+ndjson",
            ["application/x-ndjson", "application/ndjson"],
        )
    } else {
        (
            "application/fhir+json",
            ["application/json+fhir", "application/json"],
        )
    };

    let mut ranges: Vec<(String, f32)> = Vec::new();
    for hv in accept_vals {
        let Ok(text) = hv.to_str() else {
            return Err(outcome(
                StatusCode::NOT_ACCEPTABLE,
                "error",
                "not-supported",
                "unreadable `Accept` header (SV2.3a)",
            ));
        };
        for item in text.split(',') {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut parts = trimmed.split(';');
            let media = parts.next().unwrap_or("").trim().to_ascii_lowercase();
            if !media.contains('/') {
                return Err(outcome(
                    StatusCode::NOT_ACCEPTABLE,
                    "error",
                    "not-supported",
                    "malformed media range in `Accept` header (SV2.3a)",
                ));
            }
            let mut q = 1.0_f32;
            for param in parts {
                let param = param.trim();
                if param.is_empty() {
                    continue;
                }
                if let Some((k, v)) = param.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("q") {
                        let Ok(parsed) = v.trim().parse::<f32>() else {
                            return Err(outcome(
                                StatusCode::NOT_ACCEPTABLE,
                                "error",
                                "not-supported",
                                "invalid `q` weight in `Accept` header (SV2.3a)",
                            ));
                        };
                        if !parsed.is_finite() || !(0.0..=1.0).contains(&parsed) {
                            return Err(outcome(
                                StatusCode::NOT_ACCEPTABLE,
                                "error",
                                "not-supported",
                                "out-of-range `q` weight in `Accept` header (SV2.3a)",
                            ));
                        }
                        q = parsed;
                    }
                }
            }
            ranges.push((media, q));
        }
    }

    if ranges.is_empty() {
        return Err(outcome(
            StatusCode::NOT_ACCEPTABLE,
            "error",
            "not-supported",
            "empty `Accept` header excludes all supported media types (SV2.3a)",
        ));
    }

    // What is sent is always `sent`; the other names are older spellings of it.
    // They count only when a client names one, never through a wildcard: `*/*`
    // must not bring back the type that `q=0` excludes.
    let weight_of = |name: &str| {
        ranges
            .iter()
            .filter(|(media, _)| media == name)
            .map(|(_, q)| *q)
            .reduce(f32::max)
    };
    let weight = weight_of(sent)
        .or_else(|| weight_of("application/*"))
        .or_else(|| weight_of("*/*"));
    let excluded = weight_of(sent) == Some(0.0);
    let named_otherwise = aliases
        .iter()
        .any(|name| weight_of(name).is_some_and(|q| q > 0.0));
    if weight.is_some_and(|q| q > 0.0) || (named_otherwise && !excluded) {
        return Ok(());
    }

    Err(outcome(
        StatusCode::NOT_ACCEPTABLE,
        "error",
        "not-supported",
        "requested `Accept` media type is not served (SV2.3a)",
    ))
}

#[allow(clippy::result_large_err)]
fn check_content_type(headers: &HeaderMap) -> Result<(), AxumResponse> {
    let ct_vals: Vec<&HeaderValue> = headers.get_all(header::CONTENT_TYPE).iter().collect();
    if ct_vals.len() != 1 {
        return Err(outcome(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "error",
            "not-supported",
            "POST and PUT require one `Content-Type` header (`application/fhir+json`, `application/json+fhir`, or `application/json`) (SV2.3a)",
        ));
    }
    let Ok(raw) = ct_vals[0].to_str() else {
        return Err(outcome(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "error",
            "not-supported",
            "unreadable `Content-Type` header (SV2.3a)",
        ));
    };
    let mut parts = raw.split(';');
    let media = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    if !matches!(
        media.as_str(),
        "application/fhir+json" | "application/json+fhir" | "application/json"
    ) {
        return Err(outcome(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "error",
            "not-supported",
            "unsupported `Content-Type`; send `application/fhir+json`, `application/json+fhir`, or `application/json` (SV2.3a)",
        ));
    }
    for param in parts {
        let param = param.trim();
        if param.is_empty() {
            continue;
        }
        let Some((k, v)) = param.split_once('=') else {
            return Err(outcome(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "error",
                "not-supported",
                "malformed parameter in `Content-Type` header (SV2.3a)",
            ));
        };
        if k.trim().eq_ignore_ascii_case("charset") {
            let val = v.trim().trim_matches('"');
            if !val.eq_ignore_ascii_case("utf-8") {
                return Err(outcome(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "error",
                    "not-supported",
                    "unsupported `Content-Type` charset; only UTF-8 is accepted (SV2.3a)",
                ));
            }
        }
    }
    Ok(())
}

/// Put [`require_credential`] and [`negotiate_content`] on every route of a
/// group.
///
/// On each method router, so that they cover exactly what the group serves.
pub(crate) fn guarded(mut routes: Routes) -> Routes {
    for handler in &mut routes.handlers {
        handler.method = std::mem::take(&mut handler.method)
            .layer(axum::middleware::from_fn(negotiate_content))
            .layer(axum::middleware::from_fn(require_credential));
    }
    routes
}

/// The base for routes built without one: what [`set_base_url`] said.
pub(crate) fn default_base() -> String {
    BASE_URL
        .get()
        .cloned()
        .unwrap_or_else(|| "http://127.0.0.1:5150".into())
}

pub fn routes() -> Routes {
    routes_with_base(default_base())
}

pub(crate) fn routes_with_base(base: String) -> Routes {
    let mut routes = guarded(
        Routes::new()
            .add("/{version}/metadata", get(metadata))
            .add("/{version}", post(system_post))
            .add("/{version}/_history", get(system_history))
            .add(
                "/{version}/{rtype}",
                get(search).post(create).delete(conditional_delete),
            )
            .add("/{version}/{rtype}/_history", get(type_history))
            .add(
                "/{version}/{rtype}/{id}",
                get(read).put(update).delete(delete_),
            )
            .add("/{version}/{rtype}/{id}/_history", get(history))
            .add("/{version}/{rtype}/{id}/_history/{vid}", get(vread)),
    );
    let base = Extension(ServiceBase(base.into()));
    for handler in &mut routes.handlers {
        handler.method = std::mem::take(&mut handler.method).layer(base.clone());
    }
    routes
}

#[cfg(test)]
mod negotiation_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use axum::routing::any;
    use axum::Router;
    use tower::ServiceExt;

    fn test_router() -> Router {
        Router::new()
            .route("/r5/Patient", any(|| async { (StatusCode::OK, "ok") }))
            .route(
                "/r5/$export-file/job/Patient",
                any(|| async { (StatusCode::OK, "ok") }),
            )
            .layer(axum::middleware::from_fn(negotiate_content))
    }

    async fn send(
        app: &Router,
        method: Method,
        uri: &str,
        headers: &[(&str, HeaderValue)],
    ) -> AxumResponse {
        let mut req = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            req = req.header(*k, v.clone());
        }
        app.clone()
            .oneshot(req.body(Body::empty()).expect("request"))
            .await
            .expect("oneshot")
    }

    #[tokio::test]
    async fn negotiate_content_handles_format_query_and_export_ndjson() {
        let app = test_router();

        let dup_fmt = send(
            &app,
            Method::GET,
            "/r5/Patient?_format=json&_format=json",
            &[],
        )
        .await;
        assert_eq!(dup_fmt.status(), StatusCode::NOT_ACCEPTABLE);

        let xml_fmt = send(&app, Method::GET, "/r5/Patient?_format=xml", &[]).await;
        assert_eq!(xml_fmt.status(), StatusCode::NOT_ACCEPTABLE);

        let valid_fmt = send(
            &app,
            Method::GET,
            "/r5/Patient?_format=application/fhir+json;charset=utf-8",
            &[],
        )
        .await;
        assert_eq!(valid_fmt.status(), StatusCode::OK);

        let bad_charset = send(
            &app,
            Method::GET,
            "/r5/Patient?_format=application/fhir+json;charset=latin1",
            &[],
        )
        .await;
        assert_eq!(bad_charset.status(), StatusCode::NOT_ACCEPTABLE);

        let bad_param = send(
            &app,
            Method::GET,
            "/r5/Patient?_format=application/fhir+json;badparam",
            &[],
        )
        .await;
        assert_eq!(bad_param.status(), StatusCode::NOT_ACCEPTABLE);

        // Query string without `_format` falls through to `Accept` negotiation.
        let html_accept = send(
            &app,
            Method::GET,
            "/r5/Patient?name=smith",
            &[("accept", HeaderValue::from_static("text/html"))],
        )
        .await;
        assert_eq!(html_accept.status(), StatusCode::NOT_ACCEPTABLE);

        let json_accept = send(
            &app,
            Method::GET,
            "/r5/Patient?name=smith",
            &[("accept", HeaderValue::from_static("application/fhir+json"))],
        )
        .await;
        assert_eq!(json_accept.status(), StatusCode::OK);

        // Export NDJSON routes accept NDJSON formats/headers and refuse JSON.
        let ndjson_fmt = send(
            &app,
            Method::GET,
            "/r5/$export-file/job/Patient?_format=ndjson",
            &[],
        )
        .await;
        assert_eq!(ndjson_fmt.status(), StatusCode::OK);

        let ndjson_accept = send(
            &app,
            Method::GET,
            "/r5/$export-file/job/Patient",
            &[(
                "accept",
                HeaderValue::from_static("application/fhir+ndjson"),
            )],
        )
        .await;
        assert_eq!(ndjson_accept.status(), StatusCode::OK);

        let ndjson_wrong_fmt = send(
            &app,
            Method::GET,
            "/r5/$export-file/job/Patient?_format=json",
            &[],
        )
        .await;
        assert_eq!(ndjson_wrong_fmt.status(), StatusCode::NOT_ACCEPTABLE);

        let ndjson_wrong_accept = send(
            &app,
            Method::GET,
            "/r5/$export-file/job/Patient",
            &[("accept", HeaderValue::from_static("application/fhir+json"))],
        )
        .await;
        assert_eq!(ndjson_wrong_accept.status(), StatusCode::NOT_ACCEPTABLE);

        // POST/PUT require a supported UTF-8 Content-Type.
        let missing_ct = send(&app, Method::POST, "/r5/Patient", &[]).await;
        assert_eq!(missing_ct.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

        let valid_put = send(
            &app,
            Method::PUT,
            "/r5/Patient",
            &[(
                "content-type",
                HeaderValue::from_static("application/fhir+json; charset=\"UTF-8\""),
            )],
        )
        .await;
        assert_eq!(valid_put.status(), StatusCode::OK);
    }

    #[test]
    fn supported_format_validates_params_and_media_types() {
        assert!(supported_format(
            "application/fhir+json; charset=UTF-8",
            false
        ));
        assert!(supported_format("application/fhir json", false));
        assert!(supported_format(
            "application/fhir+json; profile=http://example.org",
            false
        ));
        assert!(!supported_format(
            "application/fhir+json; charset=latin1",
            false
        ));
        assert!(!supported_format("application/fhir+json; bare", false));
        assert!(supported_format("application/x-ndjson", true));
        assert!(!supported_format("application/fhir+json", true));
    }

    #[test]
    fn check_accept_handles_malformed_weights_and_precedence() {
        let mut h = HeaderMap::new();
        h.insert(
            header::ACCEPT,
            HeaderValue::from_bytes(b"\xff\xfe").expect("raw bytes"),
        );
        assert_eq!(
            check_accept(&h, false).unwrap_err().status(),
            StatusCode::NOT_ACCEPTABLE
        );

        let mut h = HeaderMap::new();
        h.insert(header::ACCEPT, HeaderValue::from_static(" , "));
        assert_eq!(
            check_accept(&h, false).unwrap_err().status(),
            StatusCode::NOT_ACCEPTABLE
        );

        let mut h = HeaderMap::new();
        h.insert(
            header::ACCEPT,
            HeaderValue::from_static(", application/fhir+json;"),
        );
        assert!(check_accept(&h, false).is_ok());

        let mut h = HeaderMap::new();
        h.insert(header::ACCEPT, HeaderValue::from_static("json"));
        assert_eq!(
            check_accept(&h, false).unwrap_err().status(),
            StatusCode::NOT_ACCEPTABLE
        );

        let mut h = HeaderMap::new();
        h.insert(
            header::ACCEPT,
            HeaderValue::from_static("application/fhir+json;q=abc"),
        );
        assert_eq!(
            check_accept(&h, false).unwrap_err().status(),
            StatusCode::NOT_ACCEPTABLE
        );

        for bad_q in ["1.5", "-0.1", "NaN"] {
            let mut h = HeaderMap::new();
            let val = format!("application/fhir+json;q={bad_q}");
            h.insert(
                header::ACCEPT,
                HeaderValue::from_str(&val).expect("header value"),
            );
            assert_eq!(
                check_accept(&h, false).unwrap_err().status(),
                StatusCode::NOT_ACCEPTABLE,
                "q={bad_q}"
            );
        }

        // Wildcard specificity and q-value tie-breaking.
        let mut h = HeaderMap::new();
        h.insert(
            header::ACCEPT,
            HeaderValue::from_static("application/*;q=0.5, */*;q=0.8"),
        );
        assert!(check_accept(&h, false).is_ok());

        let mut h = HeaderMap::new();
        h.insert(
            header::ACCEPT,
            HeaderValue::from_static(
                "application/fhir+json;q=0, application/json;q=0, application/json+fhir;q=0, application/*;q=0.9",
            ),
        );
        assert_eq!(
            check_accept(&h, false).unwrap_err().status(),
            StatusCode::NOT_ACCEPTABLE
        );

        // The type that is sent is the one that must be acceptable.
        for (accept, ok) in [
            ("application/fhir+json;q=0, */*", false),
            ("application/fhir+json;q=0, application/json", false),
            ("application/json, */*;q=0", true),
            ("application/json;q=0, */*", true),
        ] {
            let mut h = HeaderMap::new();
            h.insert(header::ACCEPT, HeaderValue::from_static(accept));
            assert_eq!(check_accept(&h, false).is_ok(), ok, "{accept}");
        }

        let mut h = HeaderMap::new();
        h.insert(
            header::ACCEPT,
            HeaderValue::from_static("application/fhir+json;q=0.2, application/fhir+json;q=0.9"),
        );
        assert!(check_accept(&h, false).is_ok());

        let mut h = HeaderMap::new();
        h.insert(
            header::ACCEPT,
            HeaderValue::from_static("application/fhir+json;q=0.9, application/fhir+json;q=0.2"),
        );
        assert!(check_accept(&h, false).is_ok());
    }

    #[test]
    fn check_content_type_rejects_duplicates_bad_bytes_and_charsets() {
        assert_eq!(
            check_content_type(&HeaderMap::new()).unwrap_err().status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );

        let mut h = HeaderMap::new();
        h.append(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/fhir+json"),
        );
        h.append(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        assert_eq!(
            check_content_type(&h).unwrap_err().status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );

        let mut h = HeaderMap::new();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_bytes(b"\xff").expect("raw bytes"),
        );
        assert_eq!(
            check_content_type(&h).unwrap_err().status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );

        let mut h = HeaderMap::new();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        assert_eq!(
            check_content_type(&h).unwrap_err().status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );

        let mut h = HeaderMap::new();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/fhir+json;"),
        );
        assert!(check_content_type(&h).is_ok());

        let mut h = HeaderMap::new();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/fhir+json; utf-8"),
        );
        assert_eq!(
            check_content_type(&h).unwrap_err().status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );

        let mut h = HeaderMap::new();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/fhir+json; charset=iso-8859-1"),
        );
        assert_eq!(
            check_content_type(&h).unwrap_err().status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );

        let mut h = HeaderMap::new();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/fhir+json; version=4.0"),
        );
        assert!(check_content_type(&h).is_ok());
    }
}
