**MCP-REFUSAL-CLEANUP** (narrowed 2026-10-20): every refusal, REST, hook
or MCP, is answered at once, as uvicorn answers it. The rest of the body is
then discarded, at most 8 MiB more (twice the largest admitted body) within
250 ms; a body read to its end keeps the connection, as Python's does. An
unread `Expect: 100-continue` body (never polled, so Hyper sends no interim
100) or a declared `Content-Length` past that budget is not read, and that
answer carries `Connection: close`, so no client pools a connection about to
close; Python keeps both open and discards without a limit. A connection
that closes (those two, a budget or deadline cut, a failed read) goes
through the listener's lingering close (`src/linger.rs`): FIN after the
answer, then discard until the client closes, 250 ms pass with nothing
arriving, or 2 s pass. Before this the daemon closed with request bytes
unread, its stack sent RST, and Windows clients discarded the answer they
had already received: a read-after-send probe on Windows 11 lost 34 of 2000
refusals idle and 117 of 2000 under 15 CPU burners, against 0 of 3800 for
Python. The strict MCP corpus kept two `body_limit` differences (indices 4
and 5, GETs declaring 9999999 bytes: the added `Connection: close` on the
413); `mcp_ci.py` declared exactly those until it was deleted in #2154, and
cannot be run again. Indices 0, 2 and 3, which used to differ the same way,
matched. Rust tests today:
`http.rs::refusal_that_will_close_says_so` (the added header) and
`::refused_body_is_discarded_and_the_connection_kept`. D7 bucket: behaviour with no caller. Accepted (maintainer, 2026-11-07): no caller impact. Same refusal body; an oversized/`Expect` refusal also closes the connection (client reconnects). This was the fix for Windows clients losing refusals to RST. Code verification: `rust/daemon/src/http.rs::handle` bounds post-response discard and adds close; `rust/daemon/src/linger.rs` lingers the socket, versus the Python uvicorn response path reached by `pseudolife_memory/web/api.py::_read_body`. The extra close changes connection lifetime, not just header typography. Caller: HTTP clients in `rust/shim/src/raw_http.rs` or `pseudolife_memory/shim.py` after a body-limit/early refusal; direct clients may use Expect; B14b owner: none (accepted).
