// A stand-in for the daemon's key and sign-in routes, for the rendered tests:
// the same answers and refusals as rust/daemon (routes/signin.rs,
// maintainer_ops.rs, read/maintainer.rs) for one owner and one browser at a
// time. It checks what a browser must get right (origin, challenge, code,
// bearer) and nothing cryptographic. The methods under "the daemon's
// computer" are what a person does in the terminal there.
import { createHash, randomBytes } from "node:crypto";

const sha = (text) => createHash("sha256").update(text).digest();
const hex = (text) => sha(text).toString("hex");
const b64 = (bytes) => Buffer.from(bytes).toString("base64url");
const now = () => Date.now() / 1000;
const DAY = 86400;

export class FakeDaemon {
  constructor(origin) {
    this.origin = origin;
    this.address = origin;
    this.keys = [];
    this.changes = [];
    this.sessions = new Map(); // token sha256 -> {key, label, id}
    this.lagging = new Map(); // revoked on the host, still accepted by the running daemon
    this.catchUpAtChallenge = false;
    this.held = new Map(); // path -> promise: the answer waits for it
    this.status = null; // [http status, body] instead of the keys
    this.codes = new Map(); // key code -> {expires, used, failed}
    this.signinCodes = new Map();
    this.down = false;
    this.version = "0.32.0";
    this.reads = 0;
    this.enrolments = [];
    this.approvals = 0;
  }

  // ---- the daemon's computer -------------------------------------------------

  /** `pseudolife-mcp maintainer setup`: a fresh link. */
  link({ signin = true, life = 600 } = {}) {
    const code = [...randomBytes(10)].map((b) => "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"[b & 31]).join("");
    for (const [old, row] of this.codes) if (!row.used) this.codes.delete(old);
    this.codes.set(code, { expires: now() + life, used: false, failed: 0 });
    let part = "";
    let shown = "";
    if (signin) {
      shown = "ABCD-EFGH-" + [...randomBytes(4)].map((b) => "0123456789ABCDEFGHJKMNPQRSTVWXYZ"[b & 31]).join("");
      this.signinCodes.set(shown.replaceAll("-", ""), now() + 300);
      part = `code=${shown}&`;
    }
    return { code, signin: shown, url: `${this.address}/ui/#/signin?${part}to=settings&key=${code}` };
  }

  sayYes() {
    const key = this.keys.find((k) => k.state === "pending");
    key.state = "active";
    key.active_from = now() - 1;
    this.#changed("confirm", key, "host", "host");
  }

  /** Remove a key on the host; the running daemon notices its sessions `lag` later. */
  remove(key, { lag = false } = {}) {
    key.state = "revoked";
    key.revoked_at = now();
    for (const [hash, s] of this.sessions) {
      if (s.key !== key.credential_id) continue;
      this.sessions.delete(hash);
      if (lag) this.lagging.set(hash, s);
    }
    this.#changed("revoke", key, "host", "host");
  }

  /** Let answers on this path wait until the returned function is called. */
  hold(path) {
    let release;
    this.held.set(path, new Promise((resolve) => { release = resolve; }));
    return () => {
      this.held.delete(path);
      release();
    };
  }

  catchUp() {
    this.lagging.clear();
  }

  addKey(fields = {}) {
    const key = {
      credential_id: b64(randomBytes(16)),
      label: "Chrome on Windows",
      state: "active",
      enrolled_by: "bootstrap",
      active_from: now() - DAY,
      created_at: now() - 2 * DAY,
      last_used_at: now() - 7200,
      revoked_at: null,
      revoked_by: null,
      flagged_at: null,
      signs_in_as: "default",
      ...fields,
    };
    this.keys.push(key);
    return key;
  }

  signIn(token, key = "") {
    this.sessions.set(hex(token), { key, id: b64(randomBytes(8)), label: "Chrome on Windows", at: now() });
  }

  // ---- HTTP --------------------------------------------------------------------

  /** `page.route` handler for every request that is not a page asset. */
  async handle(route) {
    const request = route.request();
    const url = new URL(request.url());
    if (this.down) return route.abort("connectionrefused");
    const body = request.method() === "POST" ? (request.postDataJSON() ?? {}) : null;
    const [status, answer] = this.#answer(url.pathname, body, request.headers());
    await this.held.get(url.pathname);
    await route.fulfill({ status, contentType: "application/json", body: JSON.stringify(answer) });
  }

  #answer(path, body, headers) {
    const refuse = (status, error, more = {}) => [status, { error, ...more }];
    if (path === "/health") {
      return [200, { status: "ok", auth: true, version: this.version, console_signin: { link: true, passkey: this.address !== "" } }];
    }
    if (path === "/api/console/session") return this.#newSession(body, headers, refuse);
    if (path === "/api/console/passkey-challenge") {
      const keys = this.keys.filter((k) => k.state === "active" && k.active_from <= now() && k.signs_in_as);
      if (!keys.length) return refuse(409, "passkey_signin_unavailable");
      return [200, this.#challenge({ purpose: "sign-in", token_sha256: body.token_sha256, label: body.label }, keys)];
    }
    const hash = hex((headers.authorization ?? "").replace(/^Bearer /, ""));
    // The removal reaches the running daemon just as the page asks for a key.
    if (this.catchUpAtChallenge && path === "/api/maintainer/challenge") this.catchUp();
    const session = this.sessions.get(hash) ?? this.lagging.get(hash);
    if (!session) return refuse(401, "unauthorized");
    if (path === "/api/console/sessions") {
      const rows = [...this.sessions.values()].map((s) => ({
        session_id: s.id, principal: "default", method: s.key ? "passkey" : "link", label: s.label,
        created_at: s.at, last_used_at: s.at, expires_at: s.at + 90 * DAY, current: s === session,
      }));
      return [200, { sessions: rows, operator: true, available: true }];
    }
    if (path === "/api/console/passkey-bind") return this.#bind(body, refuse);
    if (path === "/api/config") return [200, { config_path: "/data/config.yaml", groups: [] }];
    if (!path.startsWith("/api/maintainer")) return [200, {}];
    if (!this.address) return refuse(409, "maintainer_https_required", { config_problem: "unset" });
    if (path === "/api/maintainer") {
      this.reads++;
      if (this.status) return this.status;
      const available = this.keys.some((k) => k.state === "active" && k.active_from <= now());
      return [200, {
        available, ...(available ? {} : { reason: "maintainer_not_enrolled" }), rp_id: "localhost",
        origin: this.address, passkeys: this.keys, roles: {}, key_changes: this.changes,
      }];
    }
    if (path === "/api/maintainer/challenge") {
      const live = this.keys.filter((k) => k.state === "pending" || k.state === "active");
      if (body.purpose === "enrol-bootstrap") {
        if (live.length) return refuse(409, "enrolment_closed");
        return [200, this.#creation({ purpose: body.purpose, label: body.label })];
      }
      const signing = live.filter((k) => k.state === "active" && k.active_from <= now());
      if (!signing.length) return refuse(409, "maintainer_not_enrolled");
      return [200, this.#challenge({ ...body }, signing)];
    }
    if (path === "/api/maintainer/enrol") return this.#enrol(body, refuse);
    return refuse(404, "not_found");
  }

  #payload(fields) {
    const payload = JSON.stringify({ ...fields, nonce: randomBytes(8).toString("hex"), expires_at: now() + 120 });
    return { payload, mac: hex("mac:" + payload) };
  }

  #challenge(fields, keys) {
    const signed = this.#payload(fields);
    return {
      ...signed,
      publicKey: {
        challenge: b64(sha(signed.payload)), rpId: "localhost", userVerification: "required", timeout: 120000,
        allowCredentials: keys.map((k) => ({ type: "public-key", id: k.credential_id })),
      },
    };
  }

  #creation(fields) {
    const signed = this.#payload(fields);
    return {
      ...signed,
      publicKey: {
        challenge: b64(sha(signed.payload)),
        rp: { id: "localhost", name: "Pseudolife maintainer" },
        user: { id: b64(sha("pseudolife-maintainer:localhost").subarray(0, 16)), name: "maintainer", displayName: "Pseudolife maintainer" },
        pubKeyCredParams: [-7, -8, -257].map((alg) => ({ type: "public-key", alg })),
        authenticatorSelection: { userVerification: "required", residentKey: "preferred" },
        attestation: "none", timeout: 120000,
        excludeCredentials: this.keys.filter((k) => k.state !== "revoked").map((k) => ({ type: "public-key", id: k.credential_id })),
      },
    };
  }

  /** The browser answered this exact payload, at this address. */
  #opened(body, credential, type) {
    if (body.mac !== hex("mac:" + body.payload)) return null;
    const client = JSON.parse(Buffer.from(credential.response.clientDataJSON, "base64url").toString());
    const ok = client.type === type && client.origin === this.address && client.challenge === b64(sha(body.payload));
    return ok ? JSON.parse(body.payload) : null;
  }

  #enrol(body, refuse) {
    if (body.assertion) {
      const fields = this.#opened(body, body.assertion, "webauthn.get");
      const by = this.keys.find((k) => k.credential_id === body.assertion.id && k.state === "active" && k.active_from <= now());
      if (!fields || !by) return refuse(403, "assertion_invalid");
      by.last_used_at = now();
      this.approvals++;
      return [200, this.#creation({ purpose: "enrol", label: fields.label, by: by.credential_id })];
    }
    const fields = this.#opened(body, body.attestation, "webauthn.create");
    if (!fields) return refuse(403, "assertion_invalid");
    this.enrolments.push(body.attestation);
    const key = { credential_id: body.attestation.id, label: fields.label, created_at: now(), last_used_at: null };
    if (fields.purpose === "enrol") {
      const added = this.addKey({ ...key, enrolled_by: fields.by, active_from: now() + DAY });
      this.#changed("add", added, fields.by, "console");
      return [200, { credential_id: added.credential_id, label: added.label, state: "active", active_from: added.active_from }];
    }
    const code = this.codes.get(body.code);
    if (!code || code.used || code.expires < now() || code.failed >= 5) {
      for (const row of this.codes.values()) if (!row.used) row.failed++;
      return refuse(403, "bootstrap_code_invalid");
    }
    if (this.keys.some((k) => k.state !== "revoked")) return refuse(409, "enrolment_closed");
    code.used = true;
    const made = this.addKey({ ...key, state: "pending", active_from: null });
    this.#changed("enrol", made, "bootstrap", "console");
    return [200, { credential_id: made.credential_id, label: made.label, state: "pending", active_from: null }];
  }

  #bind(body, refuse) {
    if (!body.assertion) return [200, this.#challenge({ purpose: "bind-signin" }, this.keys.filter((k) => k.state === "active"))];
    const fields = this.#opened(body, body.assertion, "webauthn.get");
    const key = this.keys.find((k) => k.credential_id === body.assertion.id && k.state === "active");
    if (!fields || !key) return refuse(403, "assertion_invalid");
    key.signs_in_as = "default";
    return [200, { credential_id: key.credential_id, label: key.label, signs_in_as: "default" }];
  }

  #newSession(body, headers, refuse) {
    if (headers.authorization) return refuse(400, "signin_refused");
    let hash = body.token_sha256;
    let key = "";
    if (body.assertion) {
      const fields = this.#opened(body, body.assertion, "webauthn.get");
      const row = this.keys.find((k) => k.credential_id === body.assertion.id && k.state === "active");
      if (!fields || !row) return refuse(400, "signin_refused");
      row.last_used_at = now();
      hash = fields.token_sha256;
      key = row.credential_id;
    } else {
      const expires = this.signinCodes.get(body.code);
      if (!expires || expires < now()) return refuse(400, "signin_refused");
      this.signinCodes.delete(body.code);
    }
    const session = { key, id: b64(randomBytes(8)), label: body.label ?? "", at: now() };
    this.sessions.set(hash, session);
    return [200, { principal: "default", session_id: session.id, expires_at: now() + 90 * DAY }];
  }

  #changed(change, key, by, path) {
    this.changes.unshift({
      at: now(), change, credential_id: key.credential_id, label: key.label, by, path,
      principal: path === "console" ? "default" : null, revoked: null,
    });
  }
}
