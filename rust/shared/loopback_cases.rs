//! Addresses, and whether each names this computer's loopback. The daemon and
//! the client each have a rule of their own, and a test of each reads this
//! list, so the two stay alike.

pub const CASES: [(&str, bool); 18] = [
    ("http://127.0.0.1:8082/v1", true),
    ("https://127.0.0.1/v1", true),
    ("http://127.0.0.2:8082", true),
    ("http://127.1:8082", true),
    ("http://127%2e0%2e0%2e1:8082", true),
    ("http://localhost:8082/v1", true),
    ("http://LOCALHOST:8082/v1", true),
    ("http://[::1]:8082/v1", true),
    ("http://[0:0:0:0:0:0:0:1]:8082/v1", true),
    ("http://[::ffff:127.0.0.1]:8082/v1", true),
    ("http://10.0.0.6:8082", false),
    ("http://172.17.0.1:8082", false),
    ("http://0.0.0.0:8082", false),
    ("http://[::ffff:10.0.0.6]:8082", false),
    ("http://127.example.com:8082", false),
    ("http://localhost.example.com:8082", false),
    ("http://127.0.0.1.example.com:8082", false),
    ("http://example.com/127.0.0.1", false),
];
