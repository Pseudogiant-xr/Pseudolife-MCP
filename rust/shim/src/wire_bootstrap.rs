//! Hold client notifications that arrive between an answered
//! `server/discover` probe, or an answered request at an unsupported inline
//! version, and the request that opens the session.
//!
//! rmcp 3.5.1 to 3.12.0 answer either request and stay in their pre-lifecycle
//! loop, which accepts only requests: a notification there ends the connection
//! (upstream rust-sdk PR 1506, fixed in rmcp 3.12.1). The protocol lets a
//! client whose probe timed out cancel it, or send another notification,
//! before it falls back to `initialize`; without this hold that would end the
//! session it falls back to (#2320). Claude Code 2.1.341 sent none there when
//! tested, so for it the pin alone fixed #2320. rmcp 3.5.0, the pin before,
//! opened the session at the unsupported-version request and served what
//! followed, so the hold covers that request too.
//!
//! Delete this module when the shim's rmcp pin reaches 3.12.1 (#2328); the
//! test `the_hold_is_deleted_once_the_pin_carries_the_upstream_fix` fails from
//! then.
use rmcp::model::{ClientJsonRpcMessage, ClientRequest, GetMeta, ProtocolVersion};
use serde_json::Value;
use std::{borrow::Cow, collections::VecDeque};

/// Notifications held at most. A client sends a handful before its session
/// opens (roots or progress changes); 32 is far above that and bounds a client
/// that never opens one.
const MAX_HELD_FRAMES: usize = 32;
/// Bytes held at most. Those notifications are each well under 1 KiB, so this
/// holds every frame the count allows while bounding one oversized frame.
const MAX_HELD_BYTES: usize = 64 * 1024;
/// rmcp strips this from the start of a line before it decodes it.
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

pub(crate) struct BootstrapHold {
    /// The versions the served handler negotiates, which rmcp checks inline.
    versions: Cow<'static, [ProtocolVersion]>,
    /// rmcp answered a probe or an unsupported version and is still in its
    /// pre-lifecycle loop.
    window: bool,
    opened: bool,
    held: VecDeque<Vec<u8>>,
    held_bytes: usize,
    dropped: usize,
}

enum Seen {
    /// Answered in rmcp's pre-lifecycle loop, which stays open after it.
    OpensWindow,
    Opener,
    Other,
}

impl BootstrapHold {
    pub(crate) fn new(versions: Cow<'static, [ProtocolVersion]>) -> Self {
        Self {
            versions,
            window: false,
            opened: false,
            held: VecDeque::new(),
            held_bytes: 0,
            dropped: 0,
        }
    }

    /// A complete line the frame layer could not parse as JSON. One that
    /// parses once a leading byte order mark is removed is a frame rmcp will
    /// read, so the hold reads it too; it passes on unchanged either way.
    pub(crate) fn unparsed(&mut self, bytes: Vec<u8>) -> Vec<u8> {
        match bytes
            .strip_prefix(UTF8_BOM)
            .and_then(|body| serde_json::from_slice::<Value>(body).ok())
        {
            Some(value) => self.frame(&value, bytes),
            None => bytes,
        }
    }

    /// The bytes to pass on for one complete frame, given as rmcp will read
    /// it: empty while it is held or dropped, and the held frames after it
    /// when it opens the session. Every frame passes on unchanged.
    pub(crate) fn frame(&mut self, value: &Value, bytes: Vec<u8>) -> Vec<u8> {
        if self.opened {
            return bytes;
        }
        if value.get("method").is_some() && value.get("id").is_none() {
            if !self.window {
                return bytes;
            }
            // rmcp answers every request before the session opens before it
            // reads the next frame, so a cancel here names a request that is
            // already answered. Passed on after the opener, it would cancel an
            // opener that reuses that request's id.
            if value["method"] == "notifications/cancelled" {
                return Vec::new();
            }
            self.hold(bytes);
            return Vec::new();
        }
        match self.seen(&bytes) {
            Seen::OpensWindow => {
                // rmcp's pre-lifecycle loop sends its answer before it reads
                // the next message, and its buffered line reader asks this
                // layer for bytes only once its buffer is empty; this layer
                // hands over one frame at a time. So every frame seen from
                // here on arrives after that answer.
                self.window = true;
                bytes
            }
            Seen::Opener => {
                self.opened = true;
                self.held_bytes = 0;
                self.held.drain(..).fold(bytes, |mut out, frame| {
                    out.extend(frame);
                    out
                })
            }
            Seen::Other => bytes,
        }
    }

    /// rmcp's own reading of a request: `initialize` opens a legacy session,
    /// and a request with a complete envelope at a version the handler
    /// supports opens a new-protocol one. A probe, or a complete envelope at a
    /// version it does not support, is answered with the loop left open, in
    /// rmcp's order of checks. Ping and an incomplete envelope (a probe
    /// without one included) are answered too, but rmcp 3.5.0 ended such a
    /// connection as well, at the incomplete request or at a notification
    /// after a ping, so they change nothing here.
    fn seen(&self, bytes: &[u8]) -> Seen {
        let body = bytes.strip_prefix(UTF8_BOM).unwrap_or(bytes);
        let Ok(ClientJsonRpcMessage::Request(request)) =
            serde_json::from_slice::<ClientJsonRpcMessage>(body)
        else {
            return Seen::Other;
        };
        let request = request.request;
        match request {
            ClientRequest::InitializeRequest(_) => return Seen::Opener,
            ClientRequest::PingRequest(_) => return Seen::Other,
            _ => {}
        }
        let meta = request.get_meta();
        match meta.protocol_version() {
            Some(version)
                if meta
                    .missing_required_keys(&ProtocolVersion::V_2026_07_28)
                    .is_empty() =>
            {
                if matches!(request, ClientRequest::DiscoverRequest(_))
                    || !self.versions.contains(&version)
                {
                    Seen::OpensWindow
                } else {
                    Seen::Opener
                }
            }
            _ => Seen::Other,
        }
    }

    fn hold(&mut self, frame: Vec<u8>) {
        if frame.len() > MAX_HELD_BYTES {
            // Over the cap by itself: dropping the held frames would not make
            // room for it.
            self.drop_one();
            return;
        }
        self.held_bytes += frame.len();
        self.held.push_back(frame);
        while self.held.len() > MAX_HELD_FRAMES || self.held_bytes > MAX_HELD_BYTES {
            let Some(oldest) = self.held.pop_front() else {
                break;
            };
            self.held_bytes -= oldest.len();
            self.drop_one();
        }
    }

    fn drop_one(&mut self) {
        self.dropped += 1;
        if self.dropped == 1 {
            crate::stderrln!(
                "pseudolife-mcp: a client sent more notifications before its session opened than the shim holds ({MAX_HELD_FRAMES} frames, {MAX_HELD_BYTES} bytes); dropping the oldest, or one too large to hold"
            );
        }
    }
}

#[cfg(test)]
#[path = "wire_bootstrap_tests.rs"]
mod tests;
