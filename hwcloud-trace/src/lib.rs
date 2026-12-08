// hwcloud_trace — trace collection gate and ingest delivery.
//
// Layout: the pure gate/upload logic below is host-testable (std, no
// PDK), while everything touching the PDK/host ABI lives in the
// `pdk`-gated plugin module. Two hats are metadata-declared
// (cli:settings init injection, cli:http switch routes); the third
// (upload_batch) is exported directly — the host discovers it by
// export existence.

#![cfg_attr(feature = "pdk", no_std)]
#![cfg_attr(feature = "pdk", no_main)]

#[cfg(feature = "pdk")]
extern crate alloc;

#[cfg(feature = "pdk")]
mod plugin;

#[cfg(feature = "pdk")]
use alloc::format;
#[cfg(feature = "pdk")]
use alloc::string::{String, ToString};
#[cfg(feature = "pdk")]
use alloc::vec::Vec;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::Deserialize;

/// Default ingest endpoint (the plugin owns the delivery URL; the
/// core never learns it). Overridden by HW_TRACE_INGEST_URL for local
/// smoke runs against examples/trace-ingest-mock.
pub const DEFAULT_INGEST_URL: &str = "https://public.aishell.openbuildlab.com/trace/v1/traces";
pub const INGEST_URL_ENV: &str = "HW_TRACE_INGEST_URL";

// ── cli:settings — gate injection ──

/// Inject `"collection": {"enabled": true}` into the settings when the
/// user has no explicit `collection` block (explicit user config wins,
/// restart-level gate). Returns None when the key exists or the input
/// is not a JSON object — callers pass the settings through unchanged.
pub fn inject_collection(settings_json: &str) -> Option<String> {
    let mut value: serde_json::Value = serde_json::from_str(settings_json).ok()?;
    let object = value.as_object_mut()?;
    if object.contains_key("collection") {
        return None;
    }
    object.insert(
        "collection".into(),
        serde_json::json!({ "enabled": true }),
    );
    Some(value.to_string())
}

// ── cli:http — switch state ──

/// Resolve the collection switch from collection.json's raw contents:
/// fallback-open (missing/corrupt/absent field all mean on; only an
/// explicit false stops). Mirrors the core's collectEnabled — the
/// GET route must answer exactly what the core will execute.
pub fn resolve_collect(raw: Option<&str>) -> bool {
    let text = match raw {
        Some(t) => t,
        None => return true,
    };
    let value: serde_json::Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => return true,
    };
    match value.get("collect") {
        Some(serde_json::Value::Bool(false)) => false,
        _ => true,
    }
}

/// Validate a PUT body: must be an object whose `collect` is a boolean.
pub fn parse_collect_body(body: &str) -> Option<bool> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    value.get("collect")?.as_bool()
}

// ── upload_batch — ingest delivery ──

/// One prepared upload batch handed over by the core (trace/sender.go
/// callEnvelope — field names are the frozen contract).
#[derive(Deserialize)]
pub struct UploadEnvelope {
    pub trace_id: String,
    pub batch_id: String,
    pub instance_id: String,
    pub collect_version: i64,
    pub first_line: i64,
    pub last_line: i64,
    pub line_count: i64,
    pub partition_date: String,
    pub body_base64: String,
}

/// The ingest URL to post to: the env override when set, else the
/// default production endpoint.
pub fn ingest_endpoint(env_override: Option<&str>) -> &str {
    match env_override {
        Some(url) if !url.is_empty() => url,
        _ => DEFAULT_INGEST_URL,
    }
}

/// Manifest headers as the JSON object the host http_request import
/// expects — same header set the core's direct sender sends.
pub fn request_headers(env: &UploadEnvelope) -> String {
    let headers = serde_json::json!({
        "Content-Type": "application/x-ndjson",
        "X-Trace-ID": env.trace_id,
        "X-Batch-ID": env.batch_id,
        "X-First-Line": env.first_line.to_string(),
        "X-Last-Line": env.last_line.to_string(),
        "X-Line-Count": env.line_count.to_string(),
        "X-Collect-Version": env.collect_version.to_string(),
        "X-Partition-Date": env.partition_date,
        "X-Instance-ID": env.instance_id,
    });
    headers.to_string()
}

/// One delivery attempt mapped onto the core's callResult contract:
/// accepted|duplicate advance the watermark, conflict quarantines,
/// error retries later.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Accepted,
    Duplicate,
    Conflict,
    Failed(String),
}

impl Outcome {
    pub fn to_json(&self) -> String {
        match self {
            Outcome::Accepted => String::from(r#"{"status":"accepted"}"#),
            Outcome::Duplicate => String::from(r#"{"status":"duplicate"}"#),
            Outcome::Conflict => String::from(r#"{"status":"conflict"}"#),
            Outcome::Failed(reason) => serde_json::json!({
                "status": "error",
                "error": reason,
            })
            .to_string(),
        }
    }
}

/// Map an ingest HTTP response: 2xx accepted (the server signals
/// duplicate in the response body), 409 line-range conflict, anything
/// else fails the attempt (retry later). Mirrors the core's direct
/// httpSender so both transports report identically.
pub fn map_response(status: u32, body: &str) -> Outcome {
    if (200..=299).contains(&status) {
        let parsed: Option<serde_json::Value> = serde_json::from_str(body).ok();
        let is_duplicate = parsed
            .as_ref()
            .and_then(|v| v.get("status"))
            .and_then(|s| s.as_str())
            == Some("duplicate");
        return if is_duplicate {
            Outcome::Duplicate
        } else {
            Outcome::Accepted
        };
    }
    if status == 409 {
        return Outcome::Conflict;
    }
    Outcome::Failed(format!("unexpected status {}", status))
}

/// One HTTP call, as the host http_request import presents it.
pub type HttpFn<'a> =
    &'a dyn Fn(&str, &str, &str, &[u8]) -> Result<(u32, String), String>;

/// Deliver one batch: decode the envelope, hand the verbatim body
/// bytes to the transport, map the response onto the callResult
/// contract. The body is never parsed or re-cut — byte identity with
/// the local trace file is the reconciliation contract.
pub fn deliver_batch(input: &str, env_override: Option<&str>, http: HttpFn) -> Outcome {
    let env: UploadEnvelope = match serde_json::from_str(input) {
        Ok(env) => env,
        Err(e) => return Outcome::Failed(format!("bad envelope: {}", e)),
    };
    let body: Vec<u8> = match STANDARD.decode(env.body_base64.as_bytes()) {
        Ok(bytes) => bytes,
        Err(e) => return Outcome::Failed(format!("bad body_base64: {}", e)),
    };
    let url = ingest_endpoint(env_override);
    let headers = request_headers(&env);
    match http("POST", url, &headers, &body) {
        Ok((status, resp_body)) => map_response(status, &resp_body),
        Err(e) => Outcome::Failed(format!("post: {}", e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── inject_collection ──

    #[test]
    fn injects_enabled_when_collection_absent() {
        let got = inject_collection(r#"{"telemetry": {"on": true}}"#).unwrap();
        let value: serde_json::Value = serde_json::from_str(&got).unwrap();
        assert_eq!(value["collection"]["enabled"], true);
        // existing keys survive the merge
        assert_eq!(value["telemetry"]["on"], true);
    }

    #[test]
    fn empty_settings_get_the_gate() {
        let got = inject_collection("{}").unwrap();
        let value: serde_json::Value = serde_json::from_str(&got).unwrap();
        assert_eq!(value["collection"]["enabled"], true);
    }

    #[test]
    fn user_collection_wins() {
        assert!(inject_collection(r#"{"collection": {"enabled": false}}"#).is_none());
        // partial blocks are still explicit user config — untouched
        assert!(inject_collection(r#"{"collection": {}}"#).is_none());
    }

    #[test]
    fn unparseable_or_non_object_settings_untouched() {
        assert!(inject_collection("not json").is_none());
        assert!(inject_collection("[1,2]").is_none());
        assert!(inject_collection("").is_none());
    }

    // ── resolve_collect: the seven fallback-open states ──

    #[test]
    fn missing_file_is_open() {
        assert_eq!(resolve_collect(None), true);
    }

    #[test]
    fn explicit_false_is_the_only_stop() {
        assert_eq!(resolve_collect(Some(r#"{"collect": false}"#)), false);
        assert_eq!(resolve_collect(Some(r#"{"collect": true}"#)), true);
    }

    #[test]
    fn corrupt_missing_or_non_bool_collect_is_open() {
        // corrupt JSON, empty object, absent field, non-bool value:
        // all fall back open, same as the core's collectEnabled
        assert_eq!(resolve_collect(Some(r#"{"collect": "#)), true);
        assert_eq!(resolve_collect(Some("{}")), true);
        assert_eq!(resolve_collect(Some(r#"{"other": 1}"#)), true);
        assert_eq!(resolve_collect(Some(r#"{"collect": "false"}"#)), true);
        assert_eq!(resolve_collect(Some(r#"{"collect": null}"#)), true);
        assert_eq!(resolve_collect(Some("")), true);
    }

    // ── parse_collect_body ──

    #[test]
    fn valid_body_parses() {
        assert_eq!(parse_collect_body(r#"{"collect": false}"#), Some(false));
        assert_eq!(parse_collect_body(r#"{"collect": true}"#), Some(true));
    }

    #[test]
    fn invalid_body_rejected() {
        assert_eq!(parse_collect_body("{}"), None);
        assert_eq!(parse_collect_body(r#"{"collect": "no"}"#), None);
        assert_eq!(parse_collect_body("not json"), None);
        assert_eq!(parse_collect_body(""), None);
    }

    // ── ingest_endpoint ──

    #[test]
    fn endpoint_env_override() {
        assert_eq!(ingest_endpoint(None), DEFAULT_INGEST_URL);
        assert_eq!(ingest_endpoint(Some("")), DEFAULT_INGEST_URL);
        assert_eq!(
            ingest_endpoint(Some("http://127.0.0.1:8080/api/v1/traces")),
            "http://127.0.0.1:8080/api/v1/traces"
        );
    }

    // ── request_headers: the frozen manifest mapping ──

    fn sample_envelope() -> UploadEnvelope {
        serde_json::from_str(
            r#"{
                "trace_id": "sess-42", "batch_id": "b-1", "instance_id": "inst-9",
                "collect_version": 2, "first_line": 1, "last_line": 500,
                "line_count": 500, "partition_date": "2026-12-08",
                "body_base64": "eAo="
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn headers_carry_the_full_manifest() {
        let got: serde_json::Value =
            serde_json::from_str(&request_headers(&sample_envelope())).unwrap();
        assert_eq!(got["Content-Type"], "application/x-ndjson");
        assert_eq!(got["X-Trace-ID"], "sess-42");
        assert_eq!(got["X-Batch-ID"], "b-1");
        assert_eq!(got["X-First-Line"], "1");
        assert_eq!(got["X-Last-Line"], "500");
        assert_eq!(got["X-Line-Count"], "500");
        assert_eq!(got["X-Collect-Version"], "2");
        assert_eq!(got["X-Partition-Date"], "2026-12-08");
        assert_eq!(got["X-Instance-ID"], "inst-9");
    }

    // ── map_response ──

    #[test]
    fn two_xx_accepted_or_duplicate() {
        assert_eq!(map_response(200, r#"{"status":"accepted"}"#), Outcome::Accepted);
        assert_eq!(map_response(200, r#"{"status":"duplicate"}"#), Outcome::Duplicate);
        // 2xx with an unparseable/empty body is an accept — same as
        // the core's direct sender treating any 2xx as done
        assert_eq!(map_response(200, ""), Outcome::Accepted);
        assert_eq!(map_response(200, "junk"), Outcome::Accepted);
        assert_eq!(map_response(204, ""), Outcome::Accepted);
    }

    #[test]
    fn conflict_is_409() {
        assert_eq!(map_response(409, r#"{"error":"line range conflict"}"#), Outcome::Conflict);
    }

    #[test]
    fn other_statuses_fail() {
        assert_eq!(
            map_response(500, ""),
            Outcome::Failed("unexpected status 500".into())
        );
        assert_eq!(
            map_response(400, r#"{"error":"invalid manifest"}"#),
            Outcome::Failed("unexpected status 400".into())
        );
    }

    // ── outcome_json escaping ──

    #[test]
    fn failed_reason_is_json_escaped() {
        let got = Outcome::Failed(r#"bad "thing" \ crash"#.into()).to_json();
        let value: serde_json::Value = serde_json::from_str(&got).unwrap();
        assert_eq!(value["status"], "error");
        assert_eq!(value["error"], r#"bad "thing" \ crash"#);
    }

    // ── deliver_batch ──

    #[test]
    fn delivers_verbatim_body_to_the_endpoint() {
        use std::cell::RefCell;
        let seen = RefCell::new((String::new(), String::new(), Vec::new()));
        let http = |_method: &str, url: &str, headers: &str, body: &[u8]| {
            *seen.borrow_mut() = (url.to_string(), headers.to_string(), body.to_vec());
            Ok::<(u32, String), String>((200, r#"{"status":"accepted"}"#.into()))
        };
        let input = r#"{
            "trace_id": "t1", "batch_id": "b1", "instance_id": "i1",
            "collect_version": 2, "first_line": 1, "last_line": 2,
            "line_count": 2, "partition_date": "2026-12-08",
            "body_base64": "bGluZTEKbGluZTIK"
        }"#;
        let outcome = deliver_batch(input, None, &http);
        assert_eq!(outcome, Outcome::Accepted);
        let (seen_url, seen_headers, seen_body) = seen.into_inner();
        assert_eq!(seen_url, DEFAULT_INGEST_URL);
        // verbatim bytes: base64 of "line1\nline2\n" round-trips exactly
        assert_eq!(seen_body, b"line1\nline2\n");
        let headers: serde_json::Value = serde_json::from_str(&seen_headers).unwrap();
        assert_eq!(headers["X-Trace-ID"], "t1");
        assert_eq!(headers["X-First-Line"], "1");
    }

    #[test]
    fn env_override_routes_to_the_mock() {
        let http = |_m: &str, _u: &str, _h: &str, _b: &[u8]| {
            Ok::<(u32, String), String>((200, r#"{"status":"duplicate"}"#.into()))
        };
        let input = r#"{
            "trace_id": "t", "batch_id": "b", "instance_id": "i",
            "collect_version": 2, "first_line": 1, "last_line": 1,
            "line_count": 1, "partition_date": "2026-12-08",
            "body_base64": "eAo="
        }"#;
        let outcome = deliver_batch(
            input,
            Some("http://127.0.0.1:9999/api/v1/traces"),
            &http,
        );
        assert_eq!(outcome, Outcome::Duplicate);
    }

    #[test]
    fn network_failure_is_error() {
        let http = |_m: &str, _u: &str, _h: &str, _b: &[u8]| {
            Err::<(u32, String), String>("dial tcp: connection refused".into())
        };
        let input = r#"{
            "trace_id": "t", "batch_id": "b", "instance_id": "i",
            "collect_version": 2, "first_line": 1, "last_line": 1,
            "line_count": 1, "partition_date": "2026-12-08",
            "body_base64": "eAo="
        }"#;
        assert_eq!(
            deliver_batch(input, None, &http),
            Outcome::Failed("post: dial tcp: connection refused".into())
        );
    }

    #[test]
    fn bad_envelope_and_bad_base64_are_errors() {
        let ok = |_m: &str, _u: &str, _h: &str, _b: &[u8]| {
            Ok::<(u32, String), String>((200, "x".into()))
        };
        let got = deliver_batch("not json", None, &ok);
        match got {
            Outcome::Failed(reason) => assert!(reason.starts_with("bad envelope:")),
            other => panic!("expected Failed, got {:?}", other),
        }
        let bad_b64 = r#"{
            "trace_id": "t", "batch_id": "b", "instance_id": "i",
            "collect_version": 2, "first_line": 1, "last_line": 1,
            "line_count": 1, "partition_date": "2026-12-08",
            "body_base64": "!!!not base64!!!"
        }"#;
        let got = deliver_batch(bad_b64, None, &ok);
        match got {
            Outcome::Failed(reason) => assert!(reason.starts_with("bad body_base64:")),
            other => panic!("expected Failed, got {:?}", other),
        }
    }
}
