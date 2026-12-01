<script lang="ts">
  import { STATUS_LABEL, statusVar } from '../lib/status';
  let { s, small = false }: { s: number; small?: boolean } = $props();
</script>

<span class="pill" class:small style:--c={statusVar(s)}><span class="d"></span>{STATUS_LABEL[s]}</span>

<style>
  .pill {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 2px 11px 2px 9px;
    border-radius: 999px;
    font-size: 12.5px;
    font-weight: 700;
    color: var(--c);
    border: 1px solid color-mix(in srgb, var(--c) 45%, transparent);
    background: color-mix(in srgb, var(--c) 9%, transparent);
    white-space: nowrap;
  }
  .pill.small {
    font-size: 11.5px;
    padding: 1px 9px 1px 7px;
  }
  .d {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--c);
  }
</style>
