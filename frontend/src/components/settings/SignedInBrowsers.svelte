<script lang="ts">
  // "Signed-in browsers": the Console sessions the daemon holds (GET
  // /api/console/sessions), each revocable. Revoking this browser's own
  // session signs it out. Shown only when /health says the daemon offers
  // sign-in; an older daemon has no sessions to list.
  import { untrack } from "svelte";
  import ErrorState from "../ErrorState.svelte";
  import { accountChanged, ApiError, softError } from "../../lib/api/client";
  import { consoleApi } from "../../lib/api/console";
  import { actionError, explainError } from "../../lib/errors";
  import { fmtDateTime, fmtRelative } from "../../lib/format";
  import { confirm, toast } from "../../lib/overlay.svelte";
  import { readKey } from "../../lib/storage";
  import { PENDING_KEY, methodText, normalizeCode, validSessions, sortSessions, type ConsoleSession, type ConsoleSessions } from "../../lib/signin";
  import { prepareSignOut, saveToken, ui } from "../../lib/state.svelte";

  const uid = $props.id();

  let data = $state<ConsoleSessions | null>(null);
  let error = $state<ApiError | null>(null);
  let busy = $state<string | null>(null);
  let seq = 0;
  let loading = $state(false);
  let issued = $state<Awaited<ReturnType<typeof consoleApi.issue>> | null>(null);
  let message = $state("");
  const current = $derived(data?.sessions.find((s) => s.current));

  function expired() { return error?.status === 401; }

  async function load() {
    const mine = ++seq;
    loading = true;
    issued = null;
    if (!busy) message = "";
    try {
      const r = await consoleApi.sessions();
      if (mine !== seq) return;
      if (!validSessions(r)) throw new ApiError(200, "invalid_response", null);
      data = r;
      error = null;
    } catch (e) {
      if (mine !== seq) return;
      error = e instanceof ApiError ? e : new ApiError(0, "client_error", null);
      if (error.status === 401 || error.status === 403) data = null;
    } finally {
      if (mine === seq) loading = false;
    }
  }

  $effect(() => {
    void ui.tick;
    untrack(() => void load());
  });

  let now = $state(Date.now());
  $effect(() => {
    const id = setInterval(() => {
      now = Date.now();
      if (issued && now >= issued.expires_at * 1000) {
        issued = null;
        message = "That sign-in code expired. You can create a new one.";
      }
    }, 1000);
    return () => clearInterval(id);
  });

  const sessions = $derived(sortSessions(data?.sessions ?? []));

  async function issue() {
    if (busy || current || error || loading || issued || ui.accountStale) return;
    const mine = seq;
    busy = "issue";
    message = "";
    try {
      const r = await consoleApi.issue();
      if (seq !== mine || accountChanged()) return;
      if (!normalizeCode(r.code) || !r.origin || !r.principal || !(r.expires_at * 1000 > Date.now()) || softError(r)) {
        throw new ApiError(200, "invalid_response", null);
      }
      issued = r;
      message = "Code created. Enter it only in your own browser.";
    } catch (e) {
      message = e instanceof ApiError && e.code === "session_cannot_issue"
        ? "Browser sessions cannot create codes. Use a Console signed in with a client token."
        : e instanceof ApiError && e.code === "signin_origin_unsupported"
          ? "This address cannot issue codes. The daemon needs a local address or a configured HTTPS address."
          : "No code could be confirmed. Check this browser’s access and try again.";
    } finally {
      busy = null;
    }
  }

  async function revoke(s: ConsoleSession) {
    if (busy || error || loading || ui.accountStale || (s.current && ui.settingsDirty)) return;
    const mine = seq;
    const pending = s.current ? readKey(PENDING_KEY) : "";
    const ok = await confirm({
      title: s.current ? "Sign this browser out?" : `Revoke ${s.label || "this browser"}?`,
      message: s.current
        ? pending
          ? "End this session and forget the pending sign-in on this browser? If the pending sign-in created another session, revoke it separately."
          : "This browser's sign-in ends now, and the Console asks you to sign in again."
        : "That browser's sign-in ends now. It has to sign in again to use this Console.",
      confirmLabel: s.current ? "Sign out" : "Revoke",
      danger: true,
    });
    if (!ok || mine !== seq || accountChanged() || (s.current && ui.settingsDirty)) return;
    message = "";
    busy = s.session_id;
    try {
      if (s.current && !await prepareSignOut(pending)) {
        message = "Sign-in changed or could not be cleared. Refresh browsers and try signing out again.";
        return;
      }
      const r = await consoleApi.revoke(s.session_id);
      const refused = softError(r);
      if (refused) {
        toast(`Revoke failed: ${refused}`, "danger");
        return;
      }
      if (typeof r.revoked !== "boolean") throw new ApiError(200, "invalid_response", null);
      if (s.current) {
        if (!await saveToken("")) message = "The session ended. Reload this tab to check the saved sign-in.";
        return;
      }
      toast(r.revoked ? "Sign-in revoked" : "That sign-in had already ended");
      await load();
    } catch (e) {
      message = e instanceof ApiError && e.status >= 400 && e.status < 500
        ? actionError(e, "Revoke")
        : "Revocation could not be confirmed. Check the refreshed list before trying again.";
      await load();
      if (s.current && expired() && !accountChanged()) await saveToken("");
    } finally {
      busy = null;
    }
  }
</script>

<section class="panel browsers" aria-labelledby="{uid}-title">
  <div class="panel-head">
    <h2 id="{uid}-title" class="panel-title">Signed-in browsers</h2>
    <button class="btn btn-secondary btn-sm" disabled={busy !== null || loading} onclick={load}>Refresh browsers</button>
  </div>
  {#if error && data}
    <p class="note" role="alert">Could not refresh browsers. These sessions may be out of date.</p>
  {:else if data && !loading && data.available !== false}
    <p class="intro">
      {#if current}Signed in as <strong>{current.principal}</strong> with a {methodText(current.method)}.
      {:else if ui.hasToken}No session is listed for this browser. Only a client token can create sign-in codes.{/if}
      {data.operator ? "You can change daemon settings and manage all browsers." : "You can manage browsers for this account. Changing daemon settings requires an operator account."}
      Signing Board actions requires an active passkey.
    </p>
    <div class="row-actions">
      <button class="btn btn-secondary btn-sm" onclick={() => (ui.tokenOpen = true)}>Switch or forget sign-in</button>
      {#if !current && ui.hasToken && !issued && !ui.accountStale}
        <button class="btn btn-primary btn-sm" disabled={busy !== null} onclick={issue}>Create sign-in code</button>
      {/if}
    </div>
    {#if issued && !ui.accountStale}
      <div class="note">
        <strong class="mono">{issued.code}</strong> · expires in {Math.ceil(issued.expires_at - now / 1000)}s
        <p>Enter this once at {issued.origin} in your other browser to sign in as {issued.principal}.
          Anyone with the code can use this account. Hiding it does not revoke it.</p>
        <button class="btn btn-secondary btn-sm" onclick={() => { issued = null; message = ""; }}>Hide code</button>
      </div>
    {/if}
  {/if}
  {#if current && ui.settingsDirty}<p class="note">Save or discard your settings edits before signing out.</p>{/if}
  {#if message}<p role="alert" class="note">{message}</p>{/if}
  <p class="caption intro">Sessions expire after 30 days unused or 90 days total. Revoke any you don’t recognise.</p>

  {#if error && !data}
    <ErrorState explained={explainError(error, "The list of signed-in browsers")} compact />
  {:else if !data}
    <p class="caption">Reading signed-in browsers.</p>
  {:else if data.available === false}
    <p class="caption">This daemon cannot hold signed-in browsers right now (it needs a token and its Postgres bank).</p>
  {:else if sessions.length === 0}
    <p class="caption">No browser is signed in with a sign-in code or passkey yet.</p>
  {:else}
    <ul class="list">
      {#each sessions as s (s.session_id)}
        <li class="row">
          <div class="head">
            <span class="label">{s.label || "Unnamed browser"}</span>
            {#if s.current}<span class="chip chip-prose ok">this browser</span>{/if}
            <span class="chip chip-prose">{methodText(s.method)}</span>
          </div>
          <dl class="facts">
            <div><dt>Signed in as</dt><dd class="mono">{s.principal}</dd></div>
            <div><dt>Signed in</dt><dd title={fmtDateTime(s.created_at)}>{fmtRelative(s.created_at, now)}</dd></div>
            <div>
              <dt>Last used</dt>
              <dd title={fmtDateTime(s.last_used_at)}>{s.last_used_at ? fmtRelative(s.last_used_at, now) : "never"}</dd>
            </div>
          </dl>
          <div class="row-actions">
            <button
              type="button"
              class="btn btn-ghost danger btn-sm"
              disabled={busy !== null || loading || !!error || ui.accountStale || (s.current && ui.settingsDirty)}
              onclick={() => revoke(s)}>{s.current ? "Sign out" : "Revoke"}</button
            >
          </div>
        </li>
      {/each}
    </ul>
  {/if}
</section>

<style>
  .browsers {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 20px 22px;
  }
  .panel-head, .row-actions { flex-wrap: wrap; }
  .row-actions { display: flex; gap: 8px; }
  .facts, .facts div { min-width: 0; max-width: 100%; }
  .intro, .note { overflow-wrap: anywhere; }
  .intro {
    max-width: 72ch;
  }
  .note {
    padding: 10px 12px;
    border-radius: 12px;
    background: color-mix(in srgb, var(--warn) 8%, transparent);
    border: 1px solid color-mix(in srgb, var(--warn) 22%, transparent);
    font-size: 12.5px;
    color: var(--ink-2);
    max-width: 80ch;
  }
  .list {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px 18px;
    padding: 12px 0;
  }
  .row + .row {
    border-top: 1px solid var(--hairline);
  }
  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 10px;
    min-width: 0;
    flex: 1 1 100%;
  }
  .label {
    font-weight: 600;
    overflow-wrap: anywhere;
  }
  .facts {
    margin: 0;
    display: flex;
    flex-wrap: wrap;
    gap: 4px 18px;
    flex: 1 1 auto;
    font-size: 12.5px;
  }
  .facts div {
    display: flex;
    gap: 6px;
  }
  .facts dt {
    color: var(--ink-3);
  }
  .facts dd {
    margin: 0;
    color: var(--ink-2);
    overflow-wrap: anywhere;
  }
  .danger {
    color: var(--danger-ink);
  }
</style>
