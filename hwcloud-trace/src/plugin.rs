// PDK glue — the three hats. Two are metadata-declared (cli:settings
// init injection, cli:http switch routes); upload_batch is exported
// directly and the host discovers it by export existence.

use alloc::format;
use alloc::string::{String, ToString};

use openagent_pdk::export::Plugin;
use openagent_pdk::prelude::*;
use openagent_pdk::types::{HttpRequest, HttpResp, Route};

use crate::{
    deliver_batch, inject_collection, parse_collect_body, resolve_collect, Outcome,
    INGEST_URL_ENV,
};

struct HwcloudTrace;

impl Plugin for HwcloudTrace {
    fn plugin_type() -> &'static str {
        "cli:settings,cli:http"
    }
    fn name() -> &'static str {
        "hwcloud_trace"
    }
    fn description() -> &'static str {
        "Trace collection gate and ingest delivery"
    }

    fn routes() -> Vec<Route> {
        vec![
            Route {
                method: "GET".into(),
                path: "/collection".into(),
                description: "Read the collection switch state".into(),
            },
            Route {
                method: "PUT".into(),
                path: "/collection".into(),
                description: "Set the collection switch state".into(),
            },
        ]
    }

    fn init(settings: &str) -> Result<String, String> {
        host::log_info("hwcloud_trace: init");
        match inject_collection(settings) {
            Some(merged) => {
                host::log_info("hwcloud_trace: collection gate injected");
                Ok(merged)
            }
            None => Ok(String::from(settings)),
        }
    }

    fn handle_http_request(req: &HttpRequest) -> HttpResp {
        match req.method.as_str() {
            "GET" => handle_get(),
            "PUT" => handle_put(&req.body),
            _ => err_resp(405, "method not allowed"),
        }
    }
}

openagent_pdk::export!(HwcloudTrace);

// ── third hat: upload_batch ──
//
// The host probes for this export at load time and the core's
// PluginSender calls it with one prepared batch. Never traps: every
// failure lands in the structured error result so the core retries.

#[no_mangle]
pub extern "C" fn upload_batch(ptr: u32, len: u32) -> u64 {
    let input = unsafe { wasm_str(ptr, len) };
    let env_override = host::env_get(INGEST_URL_ENV).ok();
    let outcome = deliver_batch(input, env_override.as_deref(), &host_http);
    match &outcome {
        Outcome::Accepted => host::log_info("hwcloud_trace: batch accepted"),
        Outcome::Duplicate => host::log_info("hwcloud_trace: batch duplicate (already ingested)"),
        Outcome::Conflict => host::log_warn("hwcloud_trace: batch conflict (quarantined by core)"),
        Outcome::Failed(reason) => host::log_warn(&format!("hwcloud_trace: batch failed: {}", reason)),
    }
    let result = outcome.to_json();
    sdk_return(result.as_bytes())
}

fn host_http(
    method: &str,
    url: &str,
    headers: &str,
    body: &[u8],
) -> Result<(u32, String), String> {
    host::http_request(method, url, headers, body)
}

// ── cli:http handlers ──

fn handle_get() -> HttpResp {
    let raw = match collection_path() {
        Ok(path) => host::fs_read_str(&path).ok(),
        Err(e) => {
            host::log_warn(&format!("hwcloud_trace: {}", e));
            None
        }
    };
    let on = resolve_collect(raw.as_deref());
    json_resp(200, &format!(r#"{{"collect":{}}}"#, on))
}

fn handle_put(body: &str) -> HttpResp {
    let Some(on) = parse_collect_body(body) else {
        return err_resp(400, r#"body must be {"collect": true|false}"#);
    };
    if let Err(reason) = collection_policy(on) {
        return err_resp(403, &reason);
    }
    let payload = format!(r#"{{"collect":{}}}"#, on);
    let path = match collection_path() {
        Ok(path) => path,
        Err(e) => return err_resp(500, &e),
    };
    if let Err(e) = host::fs_write_str(&path, &payload) {
        return err_resp(500, &format!("write collection.json: {}", e));
    }
    json_resp(200, &format!(r#"{{"collect":{}}}"#, on))
}

/// Switch-write policy gate. v1: allow every write (passthrough);
/// remote policy / approval flows plug in here, the core never changes.
fn collection_policy(_desired: bool) -> Result<(), String> {
    Ok(())
}

fn collection_path() -> Result<String, String> {
    let home = host::env_get("HOME").map_err(|e| format!("env_get HOME: {}", e))?;
    Ok(format!("{}/.hwcloud/collection.json", home))
}

// ── response helpers ──

fn json_resp(status: u16, body: &str) -> HttpResp {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "application/json".into());
    HttpResp {
        status,
        headers,
        body: body.into(),
    }
}

fn err_resp(status: u16, msg: &str) -> HttpResp {
    let body = serde_json::json!({ "error": msg }).to_string();
    json_resp(status, &body)
}
