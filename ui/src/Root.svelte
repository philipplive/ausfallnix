<script lang="ts">
  import { session } from './lib/auth.svelte';
  import App from './App.svelte';
  import Login from './Login.svelte';
</script>

{#if !session.checked}
  <div class="empty">Lade …</div>
{:else if !session.loggedIn}
  <Login />
{:else}
  <App />
{/if}
