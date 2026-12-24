<script lang="ts">
  // The sign-in dialog, opened by ui.tokenOpen (a 401, the sidebar, a "Sign
  // in" button, or a sign-in link). The passkey (at the passkey origin) and a
  // one-time code from `pseudolife-mcp console` are the ways in; pasting a
  // token under Advanced stores it under localStorage "pl_token" as before.
  import { untrack } from "svelte";
  import { readKey } from "../lib/storage";
  import { loadHealth, saveToken, store, ui } from "../lib/state.svelte";

  import { PENDING_KEY, signinCapability, signinChoices } from "../lib/signin";
  import { fixtureMode } from "../lib/maintainerFlow.svelte";
  import { deviceUnlock, REPLACE_COMMAND, SETUP_COMMAND } from "../lib/passkeySteps";
  import CommandBox from "./CommandBox.svelte";
  import {
    answerReplace,
    cancelSignin,
    pasteToken,
    resetSigninMessage,
    signInWithCode,
    signInWithPasskey,
    signinFlow,
  } from "../lib/signinFlow.svelte";
  import { browserEnv, deviceCanUnlock } from "../lib/webauthn";

  let dialog: HTMLDialogElement | undefined = $state();
  let code = $state("");
  let value = $state("");
  let forgetting = $state(false);
  let pending = $state("");
  let advanced = $state(false);

  const healthKnown = $derived(store.health.data !== null);
  const cap = $derived(signinCapability(store.health.data));
  // Whether this page can run a passkey ceremony does not change while it is open.
  const env = browserEnv();
  const unlock = deviceUnlock(navigator.userAgent);
  let canUnlock = $state(true);
  $effect(() => {
    if (ui.tokenOpen && !fixtureMode()) void deviceCanUnlock().then((ok) => (canUnlock = ok));
  });
  const choices = $derived(signinChoices(cap, env, fixtureMode()));
  // The daemon signs in with a passkey, but not from this page (not HTTPS).
  const passkeyElsewhere = $derived(cap?.passkey === true && !choices.passkey);

  $effect(() => {
    if (!dialog) return;
    if (ui.tokenOpen && !dialog.open) {
      code = "";
      value = "";
      forgetting = false;
      pending = readKey(PENDING_KEY);
      resetSigninMessage();
      void loadHealth();
      advanced = !!store.health.data && signinChoices(signinCapability(store.health.data), env, fixtureMode()).pasteOnly;
      dialog.showModal();
    } else if (!ui.tokenOpen && dialog.open) {
      dialog.close();
    }
  });

  // An older daemon is known only once /health answers: open Advanced then
  // (once per verdict, so a later health reload never reopens it).
  const pasteOnly = $derived(healthKnown && choices.pasteOnly);
  $effect(() => {
    if (ui.tokenOpen && pasteOnly) untrack(() => (advanced = true));
  });

  function close() {
    ui.tokenOpen = false;
    cancelSignin();
    value = code = "";
  }

  function onCode(e: SubmitEvent) {
    e.preventDefault();
    void signInWithCode(code);
  }

  function onPaste(e: SubmitEvent) {
    e.preventDefault();
    if (value.trim()) void pasteToken(value);
  }

  async function forget() {
    if (!await saveToken("", undefined, pending)) {
      signinFlow.message = "The sign-in is changing or storage is unavailable. Close this dialog and retry.";
      signinFlow.tone = "warn";
    }
  }
</script>

<!-- Escape fires "cancel"; some engines then skip "close", so both reset the state. -->
<dialog bind:this={dialog} class="panel" aria-labelledby="signin-title" oncancel={close} onclose={() => { if (!dialog?.open && ui.tokenOpen) close(); }}>
  <div class="body">
    <h2 id="signin-title" class="panel-title">{ui.hasToken ? "Manage sign-in" : "Sign in to Cortex Console"}</h2>
    <p class="caption address">{location.origin}</p>

    {#if ui.settingsDirty}
      <p role="status">Changing sign-in would discard your settings edits. Close this dialog and save or discard them first. If you opened a sign-in link, reopen it afterwards.</p>
      <button class="btn btn-secondary" onclick={close}>Return to settings</button>
    {:else if signinFlow.question}
      <p class="question" role="alert">{signinFlow.question}</p>
      <p class="caption">
        This link gives you the account of whoever created it. Never use a link someone sent you.
      </p>
      <div class="actions">
        <span class="spacer"></span>
        <button type="button" class="btn btn-secondary btn-sm" onclick={() => answerReplace(false)}>{signinFlow.replacing ? "Keep this sign-in" : "Cancel"}</button>
        <button type="button" class="btn btn-primary btn-sm" onclick={() => answerReplace(true)}>{signinFlow.replacing ? "Replace" : "Sign in"}</button>
      </div>
    {:else if forgetting}
      <p>Remove the saved sign-in and any pending sign-in from all tabs at this address?
        A session may already exist on the server. Forgetting leaves it and any client token valid.
        To end a browser session on the server, use Signed-in browsers in Console Settings.</p>
      <div class="actions">
        <button class="btn btn-secondary" onclick={() => (forgetting = false)}>Keep sign-in</button>
        <button class="btn btn-danger" onclick={forget}>Forget on this browser</button>
      </div>
    {:else}
      {#if ui.hasToken}
        <p class="caption">Signing in again replaces the saved sign-in across tabs at this address.
          <a href="#/settings?section=browsers" onclick={close}>Manage browsers in Console Settings</a>
        </p>
      {/if}
      {#if choices.passkey}
        <div class="keys">
          {#if canUnlock}
            <button type="button" class="btn btn-primary btn-sm" disabled={signinFlow.busy} onclick={() => void signInWithPasskey("device", unlock)}
              >Sign in with {unlock}</button
            >
          {/if}
          <button
            type="button"
            class="btn btn-sm {canUnlock ? 'btn-secondary' : 'btn-primary'}"
            disabled={signinFlow.busy}
            onclick={() => void signInWithPasskey(canUnlock ? "other" : "any")}>Use a phone or a security key</button
          >
        </div>
      {/if}
      {#if choices.code}
        <form class="stack" onsubmit={onCode}>
          <label for="signin-code" class="field-label">Sign in with a code</label>
          <div class="field">
            <input
              id="signin-code"
              class="code"
              autocomplete="one-time-code"
              autocapitalize="characters"
              spellcheck="false"
              placeholder="ABCD-EFGH-JKMN"
              maxlength="20"
              disabled={signinFlow.busy}
              bind:value={code}
            />
            <button
              type="submit"
              class="btn btn-sm {choices.passkey ? 'btn-secondary' : 'btn-primary'}"
              disabled={signinFlow.busy || !code.trim()}>Sign in</button
            >
          </div>
          <p class="caption">
            Get one in a Console that is signed in with a client token: Settings, Signed-in browsers, Create sign-in code.
            Never use someone else’s code.
          </p>
          {#if passkeyElsewhere}
            <p class="caption">Keys work only at the Console’s own HTTPS address, or at localhost on the computer that runs the daemon.</p>
          {/if}
        </form>
      {:else if choices.passkey}
        <!-- The passkey alone: nothing more to offer above Advanced. -->
      {:else if !healthKnown}
        <p class="caption">
          {store.health.error
            ? "The daemon did not answer, so this Console cannot tell how to sign in. Refresh, or use Advanced below."
            : "Checking how this daemon signs in."}
        </p>
      {:else if cap}
        <p class="caption">This daemon does not offer sign-in with a code. Use Advanced below.</p>
      {:else}
        <p class="caption">
          This daemon cannot sign in with a code yet: it needs an update. Until then, paste a token under Advanced.
        </p>
      {/if}

      {#if healthKnown && store.health.data?.auth}
        <details class="stack">
          <summary>Lost your key, or never made one?</summary>
          <p class="caption">Run this command on the computer that runs the daemon. It prints a link that signs this browser in and makes a new key.</p>
          <CommandBox command={cap?.passkey ? REPLACE_COMMAND : SETUP_COMMAND} />
        </details>
        <details class="stack">
          <summary>Your key is on another device?</summary>
          <p class="caption">Run this command on a computer that already uses Pseudolife. It prints a link that signs a browser in.</p>
          <CommandBox command="pseudolife-mcp console" />
        </details>
      {/if}
      <details bind:open={advanced}>
        <summary>Advanced · Use a client token</summary>
        <form class="stack" onsubmit={onPaste}>
          <p class="caption">
            Use an existing bearer token only on a trusted device. After verification it stays in this browser’s
            local storage until you forget it. A code or PIN won’t work here.
          </p>
          <label for="token-input" class="field-label">Token</label>
          <div class="field">
            <input
              id="token-input"
              class="token"
              type="password"
              disabled={signinFlow.busy}
              autocomplete="off"
              spellcheck="false"
              bind:value
            />
          </div>
          <div class="actions">
            <button type="submit" class="btn btn-secondary btn-sm" disabled={!value.trim() || signinFlow.busy}>
              {ui.hasToken ? "Verify and replace" : "Verify and save"}
            </button>
          </div>
        </form>
      </details>

      <div class="actions">
        {#if ui.hasToken || pending || (!signinFlow.busy && readKey(PENDING_KEY))}
          <button type="button" class="btn btn-secondary btn-sm danger" disabled={signinFlow.busy}
            onclick={() => { pending = readKey(PENDING_KEY); forgetting = true; }}>Forget sign-in…</button>
        {/if}
        {#if store.health.error}
          <button type="button" class="btn btn-secondary btn-sm" onclick={() => loadHealth()}>Retry</button>
        {/if}
        <span class="spacer"></span>
        <button type="button" class="btn btn-secondary btn-sm" onclick={close}>Close</button>
      </div>
    {/if}
    {#if signinFlow.message}
      <p class="msg {signinFlow.tone}" role="status">{signinFlow.message}</p>
      {#if !signinFlow.busy && readKey(PENDING_KEY)}
        <button class="btn btn-secondary btn-sm" onclick={() => location.reload()}>Recheck sign-in</button>
      {/if}
    {/if}
  </div>
</dialog>

<style>
  dialog {
    width: min(480px, calc(100vw - 32px));
    padding: 22px;
    color: var(--ink);
    background: var(--ground);
    border-radius: 20px;
  }
  :global(:root[data-theme="dark"]) dialog {
    background: rgb(18, 18, 22);
  }
  dialog::backdrop {
    background: var(--scrim);
    -webkit-backdrop-filter: blur(6px);
    backdrop-filter: blur(6px);
  }
  .body,
  .stack {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  details :global(.command) {
    margin-top: 8px;
  }
  .field-label {
    font-size: 12.5px;
    color: var(--ink-3);
  }
  .address { overflow-wrap: anywhere; color: var(--ink-2); }
  .body .field {
    flex-direction: row;
    display: flex;
    gap: 8px;
  }
  input {
    flex: 1 1 auto;
    min-width: 0;
    height: 36px;
    padding: 0 14px;
    border-radius: 999px;
    border: 1px solid var(--panel-border);
    background: var(--fill);
    color: var(--ink);
    font-family: "Geist Mono", ui-monospace, Consolas, monospace;
    font-size: 12.5px;
  }
  input.code {
    font-size: 14px;
    letter-spacing: 0.02em;
    text-transform: uppercase;
  }
  .body { overflow-wrap: anywhere; }
  .question {
    font-weight: 600;
  }
  .keys {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
  }
  .msg {
    font-size: 12.5px;
    overflow-wrap: anywhere;
  }
  .msg.info {
    color: var(--ink-2);
  }
  .msg.warn {
    color: var(--warn);
  }
  .msg.danger {
    color: var(--danger-ink);
  }
  details {
    padding-top: 10px;
    border-top: 1px solid var(--hairline);
  }
  details[open] summary {
    margin-bottom: 10px;
  }
  summary {
    cursor: pointer;
    font-size: 12.5px;
    color: var(--ink-3);
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    margin-top: 4px;
  }
  .spacer {
    flex: 1 1 auto;
  }
  .danger {
    color: var(--danger-ink);
    border-color: color-mix(in srgb, var(--danger) 35%, transparent);
    background: color-mix(in srgb, var(--danger) 10%, transparent);
  }
</style>
