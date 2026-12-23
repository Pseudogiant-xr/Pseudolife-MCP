<script lang="ts">
  // One command that runs as it stands, with a copy button. The answer to a
  // copy is said in place: a page that is not a secure context has no
  // clipboard, and the command can then be selected by hand.
  let { command, primary = false }: { command: string; primary?: boolean } = $props();

  let said = $state("");
  let timer: ReturnType<typeof setTimeout> | undefined;

  async function copy() {
    clearTimeout(timer);
    try {
      await navigator.clipboard.writeText(command);
      said = "Copied.";
      timer = setTimeout(() => (said = ""), 4000);
    } catch {
      said = "Could not copy. Select the command and copy it by hand.";
    }
  }
</script>

<div class="command">
  <!-- On a phone a long command goes on in a second line, broken only between words. -->
  <div class="line" role="group" aria-label="Command">
    <code class="mono">{#each command.split(" ") as word, i (i)}{i ? " " : ""}<span>{word}</span>{/each}</code>
  </div>
  <button type="button" class="btn btn-sm {primary ? 'btn-primary' : 'btn-secondary'}" onclick={copy}>Copy the command</button>
  <span class="caption" role="status">{said}</span>
</div>

<style>
  .command {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px 10px;
    min-width: 0;
  }
  .line {
    max-width: 100%;
    padding: 7px 12px;
    border-radius: 10px;
    border: 1px solid var(--panel-border);
    background: var(--fill);
    color: var(--ink);
    font-size: 12.5px;
  }
  code {
    user-select: all;
  }
  code span {
    white-space: nowrap;
  }
</style>
