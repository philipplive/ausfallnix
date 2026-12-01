<script lang="ts">
  // Kontextmenü an der Mausposition. Schliesst bei Klick daneben, Escape, Scrollen oder Fenstergrösse.
  import { onMount, untrack } from 'svelte';
  import Icon from './Icon.svelte';

  export interface MenuItem {
    label: string;
    icon?: string;
    danger?: boolean;
    action: () => void;
  }

  let { x, y, title = '', items, onclose }: { x: number; y: number; title?: string; items: MenuItem[]; onclose: () => void } =
    $props();

  let el = $state<HTMLDivElement>();
  let pos = $state(untrack(() => ({ left: x, top: y })));

  // Im sichtbaren Bereich halten
  onMount(() => {
    const r = el!.getBoundingClientRect();
    pos = {
      left: Math.min(x, window.innerWidth - r.width - 8),
      top: y + r.height > window.innerHeight - 8 ? Math.max(8, y - r.height) : y,
    };
    el!.querySelector<HTMLButtonElement>('button')?.focus();
    // Scrollen irgendwo (auch im Baum) schliesst das Menü; Capture, weil Scroll nicht hochblubbert
    const close = () => onclose();
    window.addEventListener('scroll', close, true);
    return () => window.removeEventListener('scroll', close, true);
  });

  function pick(it: MenuItem) {
    onclose();
    it.action();
  }
  function key(e: KeyboardEvent) {
    if (e.key === 'Escape') onclose();
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      const bs = [...el!.querySelectorAll<HTMLButtonElement>('button')];
      const i = bs.indexOf(document.activeElement as HTMLButtonElement);
      bs[(i + (e.key === 'ArrowDown' ? 1 : bs.length - 1)) % bs.length]?.focus();
    }
  }
</script>

<svelte:window
  onmousedown={(e) => !el?.contains(e.target as Node) && onclose()}
  onkeydown={key}
  onresize={onclose}
  onblur={onclose}
/>

<div class="menu panel" role="menu" bind:this={el} style:left="{pos.left}px" style:top="{pos.top}px">
  {#if title}<div class="title ellipsis">{title}</div>{/if}
  {#each items as it (it.label)}
    <button class="item ghost" class:danger={it.danger} role="menuitem" onclick={() => pick(it)}>
      {#if it.icon}<Icon name={it.icon} size={15} />{/if}{it.label}
    </button>
  {/each}
</div>

<style>
  .menu {
    position: fixed;
    z-index: 150;
    min-width: 200px;
    max-width: 300px;
    padding: 6px;
    display: flex;
    flex-direction: column;
    gap: 2px;
    box-shadow:
      0 4px 10px rgb(30 34 70 / 0.08),
      0 12px 32px rgb(30 34 70 / 0.12);
  }
  .title {
    padding: 4px 10px 6px;
    font-size: 11.5px;
    font-weight: 700;
    color: var(--faint);
    border-bottom: 1px solid var(--border);
    margin-bottom: 2px;
  }
  .item {
    justify-content: flex-start;
    border-radius: 8px;
    padding: 7px 10px;
    font-weight: 600;
    width: 100%;
  }
  .item :global(svg) {
    color: var(--muted);
  }
  .item.danger,
  .item.danger :global(svg) {
    color: var(--st-down);
  }
  .item:focus-visible {
    outline: none;
    background: var(--hover);
  }
</style>
