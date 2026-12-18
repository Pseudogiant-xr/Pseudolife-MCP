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
  const localSetup = $derived(unset || origin?.startsWith("http://localhost"));
  const keys = $derived(status?.passkeys?.filter((key) => key.state !== "revoked"));
</script>

{#if origin}
  <p class="caption reported">The daemon reports <code>{origin}</code> as its passkey address.
    {#if !matches}For enrolment or signing, verify that address with the owner and open the Console there.{/if}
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
      <p>Check which container publishes the selected host <code>PORT</code>. If it stopped,
        check its saved port mapping. Verify the bank and mapping before each action.
        Use that same container for <code>NAME</code>. It must be running for setup and key commands.</p>
    {:else}
      <p>Use the daemon’s configuration. Check that <code>PSEUDOLIFE_MCP_DATABASE_URL</code> in
        this terminal points to its bank. If you cannot verify it, stop. Keep this value private.
        Stop setup if Docker has a container named <code>pseudolife-mcp-daemon</code>. Setup may
        select it automatically. Stop if setup selects Docker or a different configuration.</p>
    {/if}
    {#if localSetup}
      <p><strong>Local setup or resume.</strong> Use the daemon’s HTTP port on the host for
        <code>PORT</code>, even on retry. Do not use a proxy’s public port.
        Skip setup if the correct address is already loaded and you only need a code.</p>
      <code>{setup}</code>
      {#if docker}
        <p>Before approving, check that the proposed restart names the container publishing this port.
          Decline any mismatch.</p>
      {/if}
    {/if}
    {#if localSetup || !status}
      <p><strong>Recover a local setup.</strong> Verify the original deployment even if the Console
        cannot refresh. Keep <code>--port PORT{docker ? " --container NAME" : ""}</code> on retry.
        The expected address is
        <code>http://localhost:PORT</code> or <code>http://localhost</code> for port 80.</p>
      <ul>
        <li>If you know nothing was saved after a decline or failure, recheck the target and run the corrected plan.</li>
        <li>If unsure what was saved, check the selected deployment’s <code>config.yaml</code> first.
          If unchanged, re-plan. If saved, check the restart. Stop on a partial or unexpected change.</li>
        <li>After a save, the same daemon must restart. If the restart failed or never happened,
          check the saved address and restart {docker ? "only that container" : "the native daemon as usual"}.
          A code or success message does not prove it restarted.</li>
      </ul>
      <p>Once it is running, open <code>http://localhost:PORT/ui/</code> on the host.
        For port 80 keep <code>--port 80</code> in setup even though the browser omits it.</p>
    {/if}
    {#if unset}
      <p>For other devices, serve the Console over HTTPS. Set <code>coordination.maintainer.rp_id</code>
        and <code>coordination.maintainer.origin</code> in the daemon’s <code>config.yaml</code>,
        restart that daemon and open the configured address. See “Maintainer messages and roles from
        the Console” in the configuration guide.</p>
    {/if}
    <p><strong>Before enrolment or confirmation</strong>, sign in at the intended address. In Console
      Settings → Your passkeys, choose <strong>Refresh passkeys</strong>. Check the reported address
      against the browser’s origin (scheme, host and nondefault port). Recheck the deployment above.</p>
    {#if !matches || !keys}
      <p>Wait for a successful, matching check before using a code or confirming a key.</p>
    {:else if !keys.length}
      <p>Use the code from the installer or setup if you have one. Otherwise run this on the verified
        target and keep the terminal open. A new code replaces any unused one.</p>
      <code>{command}enrol-code</code>
      <p>Enter the code below and create the key. Refresh passkeys before confirming it.</p>
    {/if}
    {#if keys?.length}
      <p><strong>Check keys on the host.</strong> The owner can check and revoke keys even if the
        passkey address is unreachable. Read the current list directly from the verified bank.</p>
      <code>{command}list</code>
      <p>Match the label and unique <code>PREFIX</code> in that list. Stop if unsure or if the list fails.</p>
      {#if matches && keys.some((key) => key.state === "pending")}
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
      <p>Run the same list command after a change or an interrupted reply. Check the result before
        retrying. Refresh passkeys when the Console is available.</p>
    {/if}
  {/if}
</details>

<style>
  summary { cursor: pointer; }
  p, ul, details details { margin-block: 8px; }
  select { margin-inline-start: 6px; max-width: 100%; }
  code { color: var(--ink); overflow-wrap: anywhere; }
</style>
