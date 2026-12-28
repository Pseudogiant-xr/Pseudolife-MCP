**MCP-TOKENLESS-GUARD** is closed (B6, under D3): tokenless `/mcp` is
served behind the SDK's loopback Host/Origin allowlist (spec.md M4), checked
on every request, the stateless era's included. `mcp_ci.py` compared the
tokenless corpus (`rebinding`, `rebinding_edges`, `open_lists`) with Python on
Linux in #987 (October 2026), legitimate near misses beside each refusal,
without a difference (MCP-PORT-DIGITS was declared later), and caught
`mcp-bare-host`, `mcp-any-origin` and `mcp-era-skips-security`. It was deleted
in #2154 and cannot be run again; on both OSes the `routes/mcp.rs` tests run the
same Host and Origin cases in-process against the Python answers they
pin (the near misses, duplicate headers, the numeric-port rule, the stateless era,
bound identity, router order and a live session's POST, GET and DELETE), and
the W1-A `tokenless` golden compares `GET /mcp` with Python's recorded 406.
**MCP-BOUND-IDENTITY** is closed: an authenticated `/mcp` request carrying
`X-PL-Bank` / `X-PL-Principal` is checked against the bearer's W2-F board
context before the MCP layer (spec.md M18); the `bound_identity` case
compared 19 requests with Python (#772, October 2026) and caught the
`mcp-binding-open` mutant. D7 bucket: closed. Code verification: `rust/daemon/src/mcp/mod.rs::security` applies Host/Origin allowlists and `rust/daemon/src/routes/mcp.rs::route` calls `board::http::mcp_binding`, matching `pseudolife_memory/mcp_server.py::transport_security_for` and Python bound identity; Rust tests today: `rust/daemon/src/routes/mcp.rs`. B14b owner: none (closed).
