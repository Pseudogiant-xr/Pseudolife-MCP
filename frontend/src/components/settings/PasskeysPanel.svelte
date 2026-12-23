<script lang="ts">
  // "Your passkeys": the one next step, then a short list of the keys. The
  // daemon's record of the keys is the authority; the page reads it again by
  // itself while it is visible, so nobody has to say "refresh" after doing
  // something on the daemon's computer. lib/passkeySteps.ts decides the step.
  // A key change this browser did not make stays a notice for a week: anyone
  // with a shell on the daemon's computer or the database password can change
  // keys. Rare cases belong to the command or the guide, not to this page.
  import { tick, untrack } from "svelte";
  import CommandBox from "../CommandBox.svelte";
  import type { Passkey } from "../../lib/api/maintainer";
  import { fmtClock, fmtDateTime, fmtRelative, keyPrefix } from "../../lib/format";
  import { dropKeyLink, holdKeyLink, KEY_LINK_MS, keyCode, keyLink } from "../../lib/keyLink.svelte";
  import { inQuarantine, KEY_NOTICE_DAYS, keyChangeText, usableKey } from "../../lib/maintainer";
  import {
    acknowledgeChange,
    addKey,
    bindKeyForSignin,
    cancelKey,
    enrolBootstrap,
    fixtureMode,
    followMaintainer,
    keyChangeNotices,
    keyNotes,
    loadMaintainer,
    maintainer,
  } from "../../lib/maintainerFlow.svelte";
  import {
    deviceUnlock,
    followDelay,
    isLoopback,
    keyAddress,
    liveKeys,
    passkeyStep,
    REPLACE_COMMAND,
    SETUP_COMMAND,
    signsIn,
    UPDATE_COMMAND,
    type Asked,
  } from "../../lib/passkeySteps";
  import { browserLabel, signinCapability } from "../../lib/signin";
  import { useKeyLinkSignin } from "../../lib/signinFlow.svelte";
  import { store, ui } from "../../lib/state.svelte";
  import { browserEnv, deviceCanUnlock, webauthnSupport, type Where } from "../../lib/webauthn";

  const uid = $props.id();
  const agent = typeof navigator === "undefined" ? "" : navigator.userAgent;
  const unlock = deviceUnlock(agent);
  const support = webauthnSupport(browserEnv());
  // The daemon's own computer, when this page is open on it.
  const onHost = isLoopback(location.origin);
  const where = onHost ? "in a terminal on this computer" : "on the computer that runs the daemon";

  // ---- what the daemon says now --------------------------------------------------

  $effect(() => {
    void ui.tick;
    untrack(() => void loadMaintainer({ quiet: true }));
  });

  let now = $state(Date.now());
  let asked = $state<Asked>(null);
  let madeHere = $state("");
  let busy = $state<"" | Where>("");
  let problem = $state("");
  let canUnlock = $state(true);
  $effect(() => {
    if (!fixtureMode()) void deviceCanUnlock().then((ok) => (canUnlock = ok));
  });

  const computed = $derived(
    passkeyStep({
      status: maintainer.status,
      error: maintainer.error,
      pageOrigin: location.origin,
      support,
      fixtures: fixtureMode(),
      nowMs: now,
      code: keyLink.code !== "",
      asked,
      own: keyNotes.own,
      onDevice: keyNotes.onDevice,
      madeHere,
    }),
  );

  // The step never changes under a prompt that is open or a name being typed.
  let typing = $state(false);
  // svelte-ignore state_referenced_locally
  let step = $state.raw(computed);
  let since = Date.now();
  $effect.pre(() => {
    const next = computed;
    if (busy || typing) return;
    untrack(() => {
      if (next.kind !== step.kind) {
        since = Date.now();
        problem = "";
      }
      step = next;
    });
  });

  const kind = $derived(step.kind);
  const offline = $derived(maintainer.error !== null && (maintainer.status !== null || step.kind === "reading"));
  const keys = $derived(maintainer.status?.passkeys ?? []);
  const live = $derived(liveKeys(maintainer.status).sort((a, b) => a.created_at - b.created_at));
  const removed = $derived(keys.filter((k) => k.state === "revoked").sort((a, b) => (b.revoked_at ?? 0) - (a.revoked_at ?? 0)));
  const listed = $derived(step.kind === "confirm" ? live.filter((k) => k.state !== "pending") : live);
  const notices = $derived(keyChangeNotices(now));
  const history = $derived((maintainer.status?.key_changes ?? []).slice(0, 10));
  const signinByPasskey = $derived(signinCapability(store.health.data)?.passkey === true);
  /** Disabled while the state on screen may be out of date. */
  const stale = $derived(maintainer.error !== null);

  // ---- following ---------------------------------------------------------------------

  // The page's clock moves by itself, never from an effect that depends on it.
  $effect(() => {
    void maintainer.status;
    now = Date.now();
    const id = setInterval(() => (now = Date.now()), 15_000);
    return () => clearInterval(id);
  });

  $effect(() => {
    const current = kind;
    let timer: ReturnType<typeof setTimeout> | undefined;
    // Set when the page or the step is left, perhaps while a read is under way.
    let over = false;
    const next = () => {
      clearTimeout(timer);
      if (over) return;
      const wait = followDelay(current, Date.now() - since);
      if (wait === null || document.visibilityState !== "visible") return;
      timer = setTimeout(async () => {
        if (document.visibilityState === "visible" && !busy) await followMaintainer();
        next();
      }, wait);
    };
    const seen = () => {
      if (document.visibilityState !== "visible") return;
      if (followDelay(current, 0) !== null) void followMaintainer();
      next();
    };
    untrack(next);
    document.addEventListener("visibilitychange", seen);
    return () => {
      over = true;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", seen);
    };
  });

  // A key link in a browser that turns out not to be signed in (any more).
  $effect(() => {
    if (step.kind === "signed-out" && keyLink.signin) untrack(useKeyLinkSignin);
  });

  // A link just opened: the keys on screen may be from before it, for example
  // a key that the terminal has removed since. Read them again at once.
  $effect(() => {
    if (keyLink.code && keyLink.at > untrack(() => maintainer.askedAt)) void loadMaintainer({ replace: true, quiet: true });
  });

  // A code is of no use once a key exists, or after its ten minutes. Only a
  // read asked for after the code came can say so.
  $effect(() => {
    if (!keyLink.code) return;
    if (live.length && maintainer.askedAt >= keyLink.at) return untrack(() => dropKeyLink());
    const left = keyLink.at + KEY_LINK_MS - Date.now();
    const timer = setTimeout(() => dropKeyLink(true), Math.max(0, left));
    return () => clearTimeout(timer);
  });

  // What was asked for is over when its key is gone or was added.
  $effect(() => {
    if (!live.length && maintainer.status) untrack(() => (asked = null));
  });

  // ---- moving on without losing anyone -------------------------------------------------

  let heading: HTMLElement | undefined = $state();
  let card: HTMLElement | undefined = $state();
  let announced = $state("");
  let shown = "";
  $effect.pre(() => {
    const id = step.kind + (step.kind === "confirm" ? step.key.credential_id : "");
    if (id === shown) return;
    const first = shown === "" || shown === "reading";
    const held = !!card && card.contains(document.activeElement);
    shown = id;
    if (first) return;
    void tick().then(() => {
      announced = heading?.textContent ?? "";
      // Only a control the change took away gives its focus to the heading.
      if (held && !card?.contains(document.activeElement)) heading?.focus();
    });
  });

  async function ask(what: Asked) {
    asked = what;
    problem = "";
    await tick();
    heading?.focus();
  }

  // ---- making a key ------------------------------------------------------------------

  let name = $state(browserLabel(agent));
  let typed = $state("");
  const typedCode = $derived(keyCode(typed));
  // Bound, so a read in the background never closes the fold on someone typing.
  let typeOpen = $state(false);
  $effect(() => {
    if (keyLink.dead === "typed") typeOpen = true;
  });

  async function make(choice: Where) {
    if (busy || !name.trim() || !keyLink.code) return;
    typing = false;
    busy = choice;
    problem = "";
    const { code } = keyLink;
    try {
      const r = await enrolBootstrap(code, name.trim(), choice);
      if (r.kind === "made") madeHere = r.credential_id;
      // A link opened meanwhile brought a newer code: the old one's end is not its end.
      else if (r.kind === "dead") {
        if (keyLink.code === code) dropKeyLink(true);
      }
      else if (r.kind === "signed-out") {
        if (!useKeyLinkSignin()) ui.tokenOpen = true;
      } else {
        problem =
          r.kind === "closed"
            ? "No key was made. Try again."
            : r.kind === "unknown"
              ? "The daemon did not answer. This page checks by itself whether the key was made."
              : r.message;
      }
    } finally {
      busy = "";
    }
  }

  // What the person typed, else a name for the place they chose.
  let addName = $state<string | null>(null);
  const nameFor = (choice: Where) => (choice === "device" ? browserLabel(agent) : "Phone or security key");
  async function add(choice: Where) {
    const label = (addName ?? nameFor(choice)).trim();
    if (stale || !label) return;
    typing = false;
    if (await addKey(label, choice)) {
      addName = null;
      await ask(null);
    }
  }

  let binding = $state(false);
  async function bind(id?: string) {
    if (binding) return;
    binding = true;
    try {
      await bindKeyForSignin(id);
    } finally {
      binding = false;
    }
  }

  // ---- the list ----------------------------------------------------------------------

  function stateText(k: Passkey): { text: string; tone: string } {
    if (k.state === "pending") return { text: "Waiting for your answer", tone: "warn" };
    if (inQuarantine(k, now)) return { text: `Works from ${fmtClock(k.active_from, now)}`, tone: "warn" };
    if (k.flagged_at) return { text: "Check this key", tone: "danger" };
    if (!signsIn(k)) return { text: "Signs Board messages only", tone: "ok" };
    return { text: "Works", tone: "ok" };
  }

  /** An older key that works can stop one still in its first 24 hours. */
  const cancellable = (k: Passkey) =>
    inQuarantine(k, now) && live.some((o) => o.created_at < k.created_at && usableKey(o, now));
</script>

{#snippet typeCode()}
  <details bind:open={typeOpen}>
    <summary>Type the code instead</summary>
    <form
      class="typed"
      onsubmit={(e) => {
        e.preventDefault();
        if (!typedCode) return;
        typing = false;
        holdKeyLink(typedCode, "", true);
        typed = "";
      }}
    >
      <label class="field">
        <span class="field-label">Key code from the terminal</span>
        <input class="input mono" bind:value={typed} autocomplete="one-time-code" autocapitalize="characters" spellcheck="false" maxlength="16" />
      </label>
      <button type="submit" class="btn btn-secondary btn-sm" disabled={!typedCode}>Continue</button>
    </form>
  </details>
{/snippet}

{#snippet nameField(value: string, set: (v: string) => void)}
  <label class="field name">
    <span class="field-label">Name</span>
    <input
      class="input"
      {value}
      maxlength="64"
      disabled={busy !== ""}
      oninput={(e) => set(e.currentTarget.value)}
      onfocus={() => (typing = true)}
      onblur={() => (typing = false)}
    />
  </label>
{/snippet}

{#snippet keyFacts(k: Passkey)}
  <dl class="facts">
    <div><dt>Name</dt><dd>{k.label}</dd></div>
    <div><dt>Made</dt><dd title={fmtDateTime(k.created_at)}>{fmtClock(k.created_at, now)}</dd></div>
    <div><dt>ID</dt><dd class="mono">{keyPrefix(k.credential_id)}</dd></div>
  </dl>
{/snippet}

<section class="panel keys" aria-labelledby="{uid}-title">
  <h2 id="{uid}-title" class="panel-title">Your passkeys</h2>
  {#if fixtureMode()}<p class="caption">This is demo data: no real key is made here.</p>{/if}

  {#each notices as c (`${c.at}:${c.change}:${c.credential_id}`)}
    <div class="alert" role="alert">
      <p>
        <span class="alert-title">This browser did not make this change:</span>
        {keyChangeText(c)}, <span title={fmtDateTime(c.at)}>{fmtClock(c.at, now)}</span>.
      </p>
      <button type="button" class="btn btn-ghost btn-sm" onclick={() => acknowledgeChange(c)}>I made it</button>
      {#if live.length && asked !== "replace"}
        <button type="button" class="btn btn-ghost danger btn-sm" onclick={() => ask("replace")}>That was not me</button>
      {/if}
    </div>
  {/each}

  <p class="sr-only" role="status">{announced}</p>

  <div class="step" bind:this={card} class:offline aria-busy={busy !== ""}>
    {#if step.kind === "reading"}
      <p class="caption" bind:this={heading} tabindex="-1">Reading your keys.</p>
    {:else if step.kind === "outdated"}
      <h3 bind:this={heading} tabindex="-1">Update the daemon to use keys</h3>
      <p>This daemon is older than this page. Run this command {where}, then reload.</p>
      <CommandBox command={UPDATE_COMMAND} primary />
    {:else if step.kind === "tokenless"}
      <h3 bind:this={heading} tabindex="-1">This daemon cannot use keys</h3>
      <p>It runs without a token and lets everyone in. Keys need a daemon that was installed with a token.</p>
    {:else if step.kind === "refused"}
      <h3 bind:this={heading} tabindex="-1">This sign-in cannot use keys</h3>
      <p>The daemon keeps them for the owner of this bank. Sign in as the owner to see them.</p>
      <div class="actions">
        <button type="button" class="btn btn-primary btn-sm" onclick={() => (ui.tokenOpen = true)}>Switch sign-in</button>
      </div>
    {:else if step.kind === "signed-out"}
      {#if step.replaced}
        <h3 bind:this={heading} tabindex="-1">Open the link from the terminal</h3>
        <p>Your old key was removed, so this browser was signed out. The link signs you in again and makes your new key.</p>
        <div class="actions">
          <button type="button" class="btn btn-ghost btn-sm" onclick={() => (ui.tokenOpen = true)}>Sign in another way</button>
        </div>
      {:else}
        <h3 bind:this={heading} tabindex="-1">Sign in to see your keys</h3>
        <p>This browser is not signed in.</p>
        <div class="actions">
          <button type="button" class="btn btn-primary btn-sm" onclick={() => (ui.tokenOpen = true)}>Sign in</button>
        </div>
      {/if}
    {:else if step.kind === "elsewhere"}
      <h3 bind:this={heading} tabindex="-1">Open the Console at its key address</h3>
      {#if step.here}
        <p>Keys for this Console work only at <span class="mono">{step.origin}</span>.</p>
        <div class="actions">
          <a class="btn btn-primary btn-sm" href={keyAddress(step.origin)}>Open it there</a>
        </div>
      {:else}
        <p>Keys for this Console work only in a browser on the computer that runs the daemon, at <span class="mono">{step.origin}/ui/</span>.</p>
      {/if}
    {:else if step.kind === "start"}
      <h3 bind:this={heading} tabindex="-1">
        {keyLink.dead === "link"
          ? "This link no longer works"
          : keyLink.dead === "typed"
            ? "That code did not work"
            : step.again
              ? "Make a new key"
              : "Make a key for this Console"}
      </h3>
      {#if keyLink.dead === "link"}
        <p>A link works once, for a few minutes. Press Enter in the terminal for a new one. Terminal closed? Run the command again {where}.</p>
      {:else if keyLink.dead === "typed"}
        <p>Check it and type it again, or press Enter in the terminal for a new one.</p>
      {:else}
        <p>
          A key lets you sign in with your fingerprint, face or PIN. Run this command {where}. It prints a link. Open the
          link in this browser.
        </p>
      {/if}
      <CommandBox command={SETUP_COMMAND} primary />
      <p class="wait">Waiting for a new key. This page moves on by itself.</p>
      {@render typeCode()}
    {:else if step.kind === "create"}
      <h3 bind:this={heading} tabindex="-1">Create your key</h3>
      {#if canUnlock}
        <p>This device asks for your fingerprint, face or PIN. The browser calls the key a “passkey” for “maintainer”.</p>
      {:else}
        <p>This device has no fingerprint, face or PIN sign-in, so your phone or a security key holds the key.</p>
      {/if}
      <form
        class="form"
        onsubmit={(e) => {
          e.preventDefault();
          void make(canUnlock ? "device" : "any");
        }}
      >
        {@render nameField(name, (v) => (name = v))}
        <!-- aria-disabled, not disabled: the pressed button keeps the focus while the browser asks. -->
        <div class="actions">
          <button type="submit" class="btn btn-primary btn-sm" disabled={!name.trim()} aria-disabled={busy !== ""}>
            {canUnlock ? `Use ${unlock}` : "Use a phone or a security key"}
          </button>
          {#if canUnlock}
            <button type="button" class="btn btn-secondary btn-sm" disabled={!name.trim()} aria-disabled={busy !== ""} onclick={() => make("other")}>
              Use a phone or a security key
            </button>
          {/if}
        </div>
      </form>
      {#if busy}
        <p class="wait" role="status">{busy === "device" ? `Waiting for ${unlock}. Look for its window.` : "Waiting for your key. Look for the browser’s window."}</p>
      {/if}
    {:else if step.kind === "confirm"}
      {#if step.fresh}
        <h3 bind:this={heading} tabindex="-1">Last step: answer y in the terminal</h3>
        <p>This browser made the key below. The terminal shows it too and asks “Is this yours?”. Check the ID, then type y.</p>
      {:else}
        <h3 bind:this={heading} tabindex="-1">A key is waiting for your answer</h3>
        <p>
          Run this command {where}. It shows this key and asks “Is this yours?”.
          {step.own ? "This browser made it." : "This browser did not make it: type y only if you made it yourself."}
        </p>
        <CommandBox command={SETUP_COMMAND} primary />
      {/if}
      {@render keyFacts(step.key)}
      <p class="wait">Waiting for your answer. This page moves on by itself.</p>
      {#if step.fresh}
        <details>
          <summary>Terminal closed?</summary>
          <p>Run the command again, now or another day. The key waits.</p>
          <CommandBox command={SETUP_COMMAND} />
        </details>
      {/if}
    {:else if step.kind === "later"}
      <h3 bind:this={heading} tabindex="-1">Your new key works from {fmtClock(step.key.active_from, now)}</h3>
      <p>An added key waits 24 hours before it works. There is nothing to do.</p>
      <div class="actions">
        <button type="button" class="btn btn-ghost btn-sm" onclick={() => ask("replace")}>I lost my key</button>
      </div>
    {:else if step.kind === "ready"}
      <h3 bind:this={heading} tabindex="-1">
        {madeHere ? "Done. Your key works." : step.keys.length > 1 ? "Your keys work" : "Your key works"}
      </h3>
      {#if signinByPasskey && !step.signsIn}
        <p>It signs your Board messages and roles. It does not sign you in yet.</p>
      {:else}
        <p>
          It signs you in, and signs your Board messages and roles.
          {#if live.length === 1}Add a second device, so that losing this one does not lock you out.{/if}
        </p>
      {/if}
      <div class="actions">
        {#if signinByPasskey && !step.signsIn}
          <button type="button" class="btn btn-primary btn-sm" disabled={stale || binding} onclick={() => bind(step.kind === "ready" && step.keys.length === 1 ? step.keys[0].credential_id : undefined)}>
            {binding ? "Waiting for your key" : "Use it to sign in"}
          </button>
        {:else}
          <button type="button" class="btn btn-sm {live.length === 1 ? 'btn-primary' : 'btn-secondary'}" disabled={stale} onclick={() => ask("add")}
            >Add another device</button
          >
        {/if}
        <button type="button" class="btn btn-ghost btn-sm" onclick={() => ask("replace")}>I lost my key</button>
      </div>
    {:else if step.kind === "add"}
      <h3 bind:this={heading} tabindex="-1">Add another device</h3>
      {@const first = !step.hasKeyHere && canUnlock ? "device" : "other"}
      <p>
        {first === "device"
          ? "First approve with a key you have, for example on your phone. Then make a new key on this device."
          : "First approve with a key you have. Then make the new key on your phone or a security key."}
        It works after 24 hours.
      </p>
      <form
        class="form"
        onsubmit={(e) => {
          e.preventDefault();
          void add(first);
        }}
      >
        {@render nameField(addName ?? nameFor(first), (v) => (addName = v))}
        <div class="actions">
          <button type="submit" class="btn btn-primary btn-sm" disabled={stale || addName?.trim() === ""}>
            {first === "device" ? `Use ${unlock}` : "Add a phone or a security key"}
          </button>
          {#if canUnlock}
            {@const second = first === "device" ? "other" : "device"}
            <button type="button" class="btn btn-secondary btn-sm" disabled={stale || addName?.trim() === ""} onclick={() => add(second)}>
              {second === "device" ? `Use ${unlock}` : "Use a phone or a security key"}
            </button>
          {/if}
          <button type="button" class="btn btn-ghost btn-sm" onclick={() => ask(null)}>Back</button>
        </div>
      </form>
    {:else if step.kind === "replace"}
      <h3 bind:this={heading} tabindex="-1">Replace your key</h3>
      <p>
        Run this command {where}. It asks once, removes the old key and prints a link for a new one. Every browser the old
        key signed in is signed out within seconds, perhaps this one too.
      </p>
      <CommandBox command={REPLACE_COMMAND} primary />
      <p class="wait">Nothing changes until you answer y in the terminal.</p>
      <div class="actions">
        <button type="button" class="btn btn-ghost btn-sm" onclick={() => ask(null)}>Back</button>
      </div>
    {:else}
      <h3 bind:this={heading} tabindex="-1">This browser cannot use keys</h3>
      <p>Open the Console in a current Chrome, Edge, Safari or Firefox.</p>
    {/if}
    {#if problem}<p class="problem" role="alert">{problem}</p>{/if}
  </div>
  {#if offline}<p class="wait" role="status">The daemon is not answering. This page tries again by itself.</p>{/if}

  {#if listed.length}
    <ul class="list" aria-label="Your keys">
      {#each listed as k (k.credential_id)}
        {@const st = stateText(k)}
        <li>
          <span class="label" title="ID {keyPrefix(k.credential_id)}">{k.label}</span>
          <span class="chip chip-prose {st.tone}">{st.text}</span>
          <span class="meta" title={fmtDateTime(k.last_used_at)}>{k.last_used_at ? `Last used ${fmtRelative(k.last_used_at, now)}` : "Never used"}</span>
          {#if cancellable(k)}
            <button type="button" class="btn btn-ghost danger btn-sm" disabled={stale} onclick={() => cancelKey(k)}>Cancel it</button>
          {:else if usableKey(k, now) && signinByPasskey && !signsIn(k) && step.kind === "ready" && step.signsIn}
            <button type="button" class="btn btn-ghost btn-sm" disabled={stale || binding} onclick={() => bind(k.credential_id)}>Use it to sign in</button>
          {:else if usableKey(k, now) && step.kind !== "replace"}
            <button type="button" class="btn btn-ghost btn-sm" onclick={() => ask("replace")}>Replace this key</button>
          {/if}
          {#if k.flagged_at}
            <p class="flagged">
              The daemon refused a signature that looked copied, {fmtClock(k.flagged_at, now)}. If you cannot explain it, replace this key.
            </p>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}

  {#if removed.length || history.length}
    <details class="past">
      <summary>Removed keys and history</summary>
      {#if removed.length}
        <ul class="plain">
          {#each removed as k (k.credential_id)}
            <li><span class="label">{k.label}</span> <span class="meta" title={fmtDateTime(k.revoked_at)}>removed {fmtRelative(k.revoked_at, now)}</span></li>
          {/each}
        </ul>
      {/if}
      {#if history.length}
        <ul class="plain">
          {#each history as c (`${c.at}:${c.change}:${c.credential_id}`)}
            <li><span class="meta" title={fmtDateTime(c.at)}>{fmtClock(c.at, now)}</span> {keyChangeText(c)}</li>
          {/each}
        </ul>
        <p class="caption">From the daemon’s audit log. A change this browser did not make stays a notice above for {KEY_NOTICE_DAYS} days.</p>
      {/if}
    </details>
  {/if}
</section>

<style>
  .keys {
    display: flex;
    flex-direction: column;
    gap: 14px;
    padding: 20px 22px;
    overflow-wrap: anywhere;
  }
  .step,
  .form {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 12px;
    min-width: 0;
    max-width: 100%;
  }
  .step {
    /* Two states of similar size follow each other without a jump. */
    min-height: 148px;
  }
  .step > p,
  .step details p {
    max-width: 62ch;
    color: var(--ink-2);
  }
  h3 {
    font-size: 17px;
    font-weight: 600;
    letter-spacing: -0.01em;
  }
  .offline {
    opacity: 0.6;
  }
  .wait {
    font-size: 12.5px;
    color: var(--ink-3);
  }
  .step > .problem {
    color: var(--danger-ink);
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
  }
  .btn {
    max-width: 100%;
  }
  .name {
    width: min(320px, 100%);
  }
  .typed {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    gap: 8px;
  }
  summary {
    cursor: pointer;
    font-size: 12.5px;
    color: var(--ink-3);
  }
  details[open] > summary {
    margin-bottom: 10px;
  }
  details {
    max-width: 100%;
  }
  details > p {
    margin-bottom: 10px;
  }
  .facts {
    margin: 0;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .facts div {
    display: grid;
    grid-template-columns: 4.5em minmax(0, 1fr);
  }
  .facts dt {
    color: var(--ink-4);
  }
  .facts dd {
    margin: 0;
  }
  .alert {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 10px;
    padding: 10px 12px;
    border-radius: 12px;
    background: color-mix(in srgb, var(--danger-ink) 8%, transparent);
    border: 1px solid color-mix(in srgb, var(--danger-ink) 28%, transparent);
    font-size: 12.5px;
    color: var(--ink-2);
  }
  .alert p {
    flex: 1 1 32ch;
  }
  .alert-title {
    font-weight: 600;
    color: var(--danger-ink);
  }
  .list,
  .plain {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .list {
    border-top: 1px solid var(--hairline);
  }
  .list li {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 12px;
    min-height: 46px;
    padding: 6px 0;
    border-bottom: 1px solid var(--hairline);
  }
  .list .btn {
    margin-left: auto;
  }
  .label {
    font-weight: 600;
  }
  .flagged {
    flex-basis: 100%;
    font-size: 12.5px;
    color: var(--danger-ink);
  }
  .plain {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-bottom: 10px;
    font-size: 12.5px;
    color: var(--ink-2);
  }
</style>
