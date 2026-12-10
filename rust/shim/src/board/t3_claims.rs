//! T3 claims on board replies (docs/specs/2026-12-09-board-wake-across-hosts.md
//! §4.4): the shim asks for them with one header, removes them from every
//! reply before anything else reads it, parses the ones it may carry, and
//! puts the daemon's final receipt in place of a send's provisional one.
//!
//! What must never happen (§4.10): a claim's token or thread id in a tool
//! result a model reads. So every copy of a result is stripped, whatever the
//! header said and whether or not this shim executes, and a text copy that
//! cannot be read back is rebuilt from the stripped structured copy rather
//! than forwarded.
use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::{Map, Value};

/// The request header saying this client runs its claims and strips them
/// (the daemon's `dispatch::HOST_CLAIMS_HEADER`); only [`STRIP`] counts.
pub const HEADER: &str = "x-pl-host-claims";
pub const STRIP: &str = "strip";

/// The key claims ride under on a reply.
const KEY: &str = "host_claims";

/// The longest a send waits for its own ring's final report (§4.4).
pub const SEND_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// One claim as the daemon issues it (§4.4). Only this exact shape is run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    pub wake_id: i64,
    pub message_id: String,
    pub token: String,
    pub agent_id: String,
    pub thread_id: String,
    pub env: String,
    pub generation: i64,
    pub count: u64,
}

impl Claim {
    /// The claim in `value`, or `None` for any other shape. The thread id
    /// is only required to be text here: one outside the admitted class is
    /// refused by the carrier, which reports it to the daemon.
    pub fn parse(value: &Value) -> Option<Self> {
        let text = |key: &str, max: usize| {
            value
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && s.len() <= max)
                .map(str::to_owned)
        };
        let positive = |key: &str| value.get(key).and_then(Value::as_i64).filter(|n| *n >= 1);
        let token = text("token", 32).filter(|t| {
            t.len() == 32 && t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })?;
        Some(Self {
            wake_id: positive("wake_id")?,
            message_id: text("message_id", 256)?,
            token,
            agent_id: text("agent_id", 256)?,
            thread_id: text("thread_id", 1024)?,
            env: text("env", 256)?,
            generation: positive("generation")?,
            count: u64::try_from(positive("count")?).ok()?,
        })
    }
}

/// Remove `host_claims` from a reply object, returning what it held.
pub fn take(value: &mut Value) -> Vec<Value> {
    match value.as_object_mut().and_then(|object| object.remove(KEY)) {
        Some(Value::Array(claims)) => claims,
        _ => Vec::new(),
    }
}

/// The daemon's text copy of a structured result (`envelope::success_result`).
fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

/// Strip one text copy. Returns the claims it held (when it parsed) and the
/// text to keep: unchanged when it never mentioned claims, re-rendered when
/// it parsed, and otherwise rebuilt from `fallback` (the stripped structured
/// copy) or emptied, never forwarded as it was.
fn strip_text(text: &str, fallback: Option<&Value>) -> (Vec<Value>, Option<String>) {
    if !text.contains(KEY) {
        return (Vec::new(), None);
    }
    if let Ok(mut parsed) = serde_json::from_str::<Value>(text)
        && parsed.is_object()
    {
        let claims = take(&mut parsed);
        if !pretty(&parsed).contains(KEY) {
            return (claims, Some(pretty(&parsed)));
        }
    }
    (
        Vec::new(),
        Some(fallback.map(pretty).unwrap_or_else(|| "{}".to_owned())),
    )
}

/// Remove `host_claims` from every copy of a tool result (§4.4): the
/// structured content and each text block, in the parsed result and in the
/// raw reply forwarded beside it. Returns the claims, taken from the
/// structured copy when it carried them, else from a text copy.
pub fn strip(result: &mut CallToolResult, raw: &mut Option<Value>) -> Vec<Value> {
    let mut claims = result
        .structured_content
        .as_mut()
        .map(take)
        .unwrap_or_default();
    let fallback = result.structured_content.clone();
    for block in &mut result.content {
        if let ContentBlock::Text(content) = block {
            let (found, keep) = strip_text(&content.text, fallback.as_ref());
            if claims.is_empty() {
                claims = found;
            }
            if let Some(keep) = keep {
                content.text = keep;
            }
        }
    }
    if let Some(raw) = raw.as_mut().and_then(Value::as_object_mut) {
        strip_raw(raw);
    }
    claims
}

fn strip_raw(raw: &mut Map<String, Value>) {
    if let Some(structured) = raw.get_mut("structuredContent") {
        take(structured);
    }
    let fallback = raw.get("structuredContent").cloned();
    if let Some(content) = raw.get_mut("content").and_then(Value::as_array_mut) {
        for block in content {
            if let Some(text) = block.get("text").and_then(Value::as_str) {
                let (_, keep) = strip_text(text, fallback.as_ref());
                if let Some(keep) = keep {
                    block["text"] = Value::String(keep);
                }
            }
        }
    }
}

/// The message id of a single-recipient send's result, whose own ring's
/// claim the send waits for (§4.4); `None` for anything else.
pub fn sent_message(result: &CallToolResult) -> Option<String> {
    let structured = result.structured_content.as_ref()?;
    structured.get("wake")?;
    structured
        .get("message_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Wait up to [`SEND_WAIT`] for a send's own ring's last report, then put
/// the daemon's receipt for the state reached in place of the provisional
/// one (§4.4). Without any report answered, the send's own receipt stands.
pub async fn settle_receipt(
    mut progress: tokio::sync::watch::Receiver<super::adapter::Progress>,
    result: &mut CallToolResult,
    raw: &mut Option<Value>,
) {
    let _ = tokio::time::timeout(SEND_WAIT, progress.wait_for(|p| p.done)).await;
    let receipt = progress.borrow().receipt.clone();
    if let Some(receipt) = receipt {
        replace_receipt(result, raw, &receipt);
    }
}

/// Put the daemon's receipt in place of the send's provisional `wake` in
/// every copy (§4.4): the shim never writes receipt text of its own.
pub fn replace_receipt(result: &mut CallToolResult, raw: &mut Option<Value>, receipt: &Value) {
    let swap = |value: &mut Value| -> bool {
        match value.as_object_mut() {
            Some(object) if object.contains_key("wake") && object.contains_key("message_id") => {
                object.insert("wake".into(), receipt.clone());
                true
            }
            _ => false,
        }
    };
    let swap_text = |text: &mut String| {
        if let Ok(mut parsed) = serde_json::from_str::<Value>(text)
            && swap(&mut parsed)
        {
            *text = pretty(&parsed);
        }
    };
    if let Some(structured) = result.structured_content.as_mut() {
        swap(structured);
    }
    for block in &mut result.content {
        if let ContentBlock::Text(content) = block {
            swap_text(&mut content.text);
        }
    }
    let Some(raw) = raw.as_mut().and_then(Value::as_object_mut) else {
        return;
    };
    if let Some(structured) = raw.get_mut("structuredContent") {
        swap(structured);
    }
    if let Some(content) = raw.get_mut("content").and_then(Value::as_array_mut) {
        for block in content {
            if let Some(Value::String(text)) = block.get_mut("text") {
                swap_text(text);
            }
        }
    }
}

#[cfg(test)]
#[path = "t3_claims_tests.rs"]
mod tests;
