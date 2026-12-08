// PDK glue — the two hats: cli:settings (init injection, metadata
// declared) and upload_batch (exported directly; the host discovers it
// by export existence).

use alloc::format;
use alloc::string::String;

use openagent_pdk::export::Plugin;
use openagent_pdk::prelude::*;

use crate::{deliver_batch, inject_collection, Outcome, INGEST_URL_ENV};

struct HwcloudTrace;

impl Plugin for HwcloudTrace {
    fn plugin_type() -> &'static str {
        "cli:settings"
    }
    fn name() -> &'static str {
        "hwcloud_trace"
    }
    fn description() -> &'static str {
        "Trace collection gate and ingest delivery"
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
