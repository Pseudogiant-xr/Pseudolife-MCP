<script lang="ts">
  import type { MaintainerStatus } from "../../lib/api/maintainer";

  let { status }: { status: MaintainerStatus | null } = $props();
  let installation = $state("");
  const docker = $derived(installation === "docker");
  const setup = $derived("pseudolife-mcp maintainer setup --local --port PORT" + (docker ? " --container NAME" : ""));
  const command = $derived(
    (docker ? "docker exec -it -e PSEUDOLIFE_DAEMON_EXEC=1 NAME " : "") + "pseudolife-mcp maintainer ",
  );
  const unset = $derived(status?.reason === "maintainer_https_required");
  const origin = $derived(status?.origin);
  const matches = $derived(!!origin && origin === window.location.origin);
  const keys = $derived(status?.passkeys?.filter((key) => key.state !== "revoked"));
</script>

{#if origin}
  <p class="caption reported">The daemon reports <code>{origin}</code> as its passkey address.
    {#if !matches}Open the Console at that address after verifying it with the owner.{/if}
  </p>
{/if}
<details class="caption">
  <summary>Owner guide on the daemon host</summary>
  <p>The bank owner runs these commands on the daemon host. Before each step, recheck the host, bank and daemon HTTP port.
    Stop if the target is unclear or has changed. Ignore reminders that omit the selected port or container. A matching address alone cannot identify the bank.</p>
  <label>Installation
    <select bind:value={installation}>
      <option value="">Choose the deployment</option>
      <option value="native">Native</option>
      <option value="docker">Docker</option>
    </select>
  </label>
  {#if installation}
    {#if docker}
      <p>Check which running container publishes the selected host <code>PORT</code>.
        Use its name for <code>NAME</code> in every command. Verify its bank and port mapping again
        before each action.</p>
    {:else}
      <p>Use the daemon’s configuration. Check that <code>PSEUDOLIFE_MCP_DATABASE_URL</code> in
        this terminal points to its bank. If you cannot verify it, stop. Keep this value private.
        Stop if Docker has a container named <code>pseudolife-mcp-daemon</code>. Setup may select it
        automatically. Stop if setup selects Docker or a different configuration.</p>
    {/if}
    {#if unset || origin?.startsWith("http://localhost")}
      <p><strong>Local setup or resume.</strong> Use the daemon’s HTTP port on the host for
        <code>PORT</code>, even on retry. Do not use a proxy’s public port.
        Skip setup if the correct address is already loaded and you only need a code.</p>
      <code>{setup}</code>
      {#if docker}
        <p>Before approving, check that the proposed restart names the container publishing this port.
          Decline any mismatch.</p>
      {/if}
      <ul>
        <li>If you know nothing was saved after a decline or failure, recheck the target and run the corrected plan.</li>
        <li>If unsure what was saved, check the selected deployment’s <code>config.yaml</code> first.
          If unchanged, re-plan. If saved, check the restart. Stop on a partial or unexpected change.</li>
        <li>After a save, the same daemon must restart. If the restart failed or never happened,
          recheck the target and restart {docker ? "only that container" : "the native daemon as usual"}.
          A code or success message does not prove it restarted.</li>
      </ul>
      <p>Open <code>http://localhost:PORT/ui/</code> on the host. For port 80 keep <code>--port 80</code>
        in setup. The browser shows <code>http://localhost</code> without the port.</p>
    {/if}
    {#if unset}
      <p>For other devices, serve the Console over HTTPS. Set <code>coordination.maintainer.rp_id</code>
        and <code>coordination.maintainer.origin</code> in the daemon’s <code>config.yaml</code>,
        restart that daemon and open the configured address. See “Maintainer messages and roles from
        the Console” in the configuration guide.</p>
    {/if}
    <p><strong>Before enrolment or a key change</strong>, sign in at the intended address. In Console
      Settings → Your passkeys, choose <strong>Refresh passkeys</strong>. Check the reported address
      against the browser’s origin (scheme, host and nondefault port). Recheck the deployment above.</p>
    {#if !matches || !keys}
      <p>Wait for a successful, matching address check before using a code or changing keys.</p>
    {:else}
      {#if !keys.length}
        <p>Use the code from the installer or setup if you have one. Otherwise run this on the verified
          target and keep the terminal open. A new code replaces any unused one.</p>
        <code>{command}enrol-code</code>
        <p>Enter the code below and create the key. Refresh passkeys before confirming it.</p>
      {:else}
        <p>Check the key list on the same bank. For <code>PREFIX</code> use the unique prefix of the
          intended key. Stop on an ambiguous match.</p>
        <code>{command}list</code>
        {#if keys.some((key) => key.state === "pending")}
          <p>Confirm only a key you just created. Match its label and prefix to the original enrolment
            output. If the output is missing or different, do not confirm. If setup or the installer
            is waiting, read its prompt carefully. Declining can revoke a newly created key.
            Otherwise use this command on the same target.</p>
          <code>{command}confirm -- PREFIX</code>
        {/if}
        <details>
          <summary>Remove a lost or unrecognised key</summary>
          <p>Revocation is permanent and ends sessions using this key. Removing the last active key
            stops signing. Recheck the bank and key list. Proceed only if you intend to remove the key
            even if it has since been confirmed.</p>
          <code>{command}revoke -- PREFIX</code>
        </details>
        <p>Refresh passkeys after any change and check the result before trying again.</p>
      {/if}
    {/if}
  {/if}
</details>

<style>
  summary { cursor: pointer; }
  p, ul, details details { margin-block: 8px; }
  select { margin-inline-start: 6px; max-width: 100%; }
  code { color: var(--ink); overflow-wrap: anywhere; }
</style>
