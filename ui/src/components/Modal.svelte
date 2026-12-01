<script lang="ts">
  import type { Snippet } from 'svelte';
  let { title, onclose, children, footer, width = 460 }: {
    title: string;
    onclose: () => void;
    children: Snippet;
    footer?: Snippet;
    width?: number;
  } = $props();
</script>

<svelte:window onkeydown={(e) => e.key === 'Escape' && onclose()} />
<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
<div class="backdrop" onclick={onclose}>
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div class="modal panel" style:width="min({width}px, 94vw)" onclick={(e) => e.stopPropagation()}>
    <div class="panel-head"><h2>{title}</h2><button class="ghost" onclick={onclose} aria-label="Schliessen">✕</button></div>
    <div class="panel-body">{@render children()}</div>
    {#if footer}<div class="foot">{@render footer()}</div>{/if}
  </div>
</div>

<style>
  .backdrop {
    position: fixed;
    inset: 0;
    background: rgb(0 0 0 / 0.35);
    z-index: 90;
    display: flex;
    align-items: flex-start;
    justify-content: center;
    padding-top: 10vh;
  }
  .modal {
    max-height: 80vh;
    display: flex;
    flex-direction: column;
  }
  .panel-body {
    overflow-y: auto;
  }
  .foot {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
    padding: 10px 12px;
    border-top: 1px solid var(--border);
  }
</style>
