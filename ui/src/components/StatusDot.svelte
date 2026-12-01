<script lang="ts">
  import { STATUS_LABEL, statusVar } from '../lib/status';
  let { s, size = 9 }: { s: number; size?: number } = $props();
</script>

<span class="dot" title={STATUS_LABEL[s]} style:background={statusVar(s)} style:width="{size}px" style:height="{size}px"></span>
