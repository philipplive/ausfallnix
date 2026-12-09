<script lang="ts">
  import { live, M, model } from './lib/store.svelte';
  import { route, link } from './lib/router.svelte';
  import { toasts } from './lib/toast.svelte';
  import { S_DOWN, S_DOWN_ACK, S_PAUSED, S_UP, S_WARNING, STATUS_LABEL, STATUS_NAMES, statusVar } from './lib/status';
  import { num } from './lib/format';
  import Tree from './components/Tree.svelte';
  import Search from './components/Search.svelte';
  import Icon from './components/Icon.svelte';
  import logo from './assets/logo.webp';
  import ObjectEditor from './components/ObjectEditor.svelte';
  import Dashboard from './views/Dashboard.svelte';
  import GroupView from './views/GroupView.svelte';
  import DeviceView from './views/DeviceView.svelte';
  import SensorView from './views/SensorView.svelte';
  import SensorsView from './views/SensorsView.svelte';
  import SchedulerView from './views/SchedulerView.svelte';
  import HealthView from './views/HealthView.svelte';
  import KeysView from './views/KeysView.svelte';
  import AuditView from './views/AuditView.svelte';
  import NotificationsView from './views/NotificationsView.svelte';
  import { can, logout, session } from './lib/auth.svelte';

  let searchOpen = $state(false);
  let addDevice = $state(false);

  // Mobile: Seitenleiste als einblendbares Overlay; schliesst bei jeder Navigation
  let navOpen = $state(false);
  $effect(() => {
    route.r;
    navOpen = false;
  });
  function sideClick(e: MouseEvent) {
    if ((e.target as HTMLElement).closest('a')) navOpen = false;
  }

  // Theme: auto / hell / dunkel
  let theme = $state<string>(readTheme());
  function readTheme() {
    try {
      return localStorage.getItem('ausfallnix.theme') ?? 'auto';
    } catch {
      return 'auto';
    }
  }
  $effect(() => {
    if (theme === 'auto') document.documentElement.removeAttribute('data-theme');
    else document.documentElement.setAttribute('data-theme', theme);
    try {
      localStorage.setItem('ausfallnix.theme', theme);
    } catch {
      /* egal */
    }
  });
  const nextTheme = () => (theme = theme === 'auto' ? 'dark' : theme === 'dark' ? 'light' : 'auto');
  const THEME_LABEL: Record<string, string> = { auto: 'System', dark: 'Dunkel', light: 'Hell' };

  function onkey(e: KeyboardEvent) {
    if (e.key === 'Escape' && navOpen) {
      navOpen = false;
      return;
    }
    const t = e.target as HTMLElement;
    const typing = t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.tagName === 'SELECT';
    if ((e.key === 'k' && (e.metaKey || e.ctrlKey)) || (e.key === '/' && !typing)) {
      e.preventDefault();
      searchOpen = true;
    }
  }

  // Titel mit Anzahl Down-Sensoren
  $effect(() => {
    const down = M().total[S_DOWN];
    document.title = down ? `(${down}) Ausfallnix` : 'Ausfallnix';
  });

  // "Gerät hinzufügen": in der aktuell geöffneten Gruppe, sonst in Root
  const addParent = $derived.by(() => {
    const r = route.r;
    const m = model;
    if (r.name === 'group') return r.id;
    if (r.name === 'device') return m.gId[m.dGroup[m.dIdx.get(r.id) ?? -1] ?? -1] ?? 0;
    return 0;
  });

  const TOP = [S_DOWN, S_DOWN_ACK, S_WARNING, S_UP, S_PAUSED];
  type NavItem = { r: string; href: string; label: string; icon: string; children?: NavItem[] };
  const NAV: NavItem[] = $derived([
    { r: 'dashboard', href: '', label: 'Übersicht', icon: 'home' },
    { r: 'sensors', href: 'sensors', label: 'Alle Sensoren', icon: 'list' },
    { r: 'scheduler', href: 'scheduler', label: 'Prüfungen', icon: 'activity' },
    { r: 'health', href: 'health', label: 'Health', icon: 'cpu' },
    ...(can('admin')
      ? [
          { r: 'notifications', href: 'notifications', label: 'Benachrichtigungen', icon: 'bell' },
          {
            r: 'keys', href: 'keys', label: 'API-Keys', icon: 'key',
            children: [{ r: 'audit', href: 'audit', label: 'Audit-Log', icon: 'clock' }],
          },
        ]
      : []),
  ]);

  // Untermenüs: per Pfeil aufgeklappt (gemerkt) oder automatisch, solange der Punkt oder ein Unterpunkt aktiv ist
  let navExpanded = $state<string[]>(readNavExpanded());
  function readNavExpanded(): string[] {
    try {
      return JSON.parse(localStorage.getItem('ausfallnix.nav') ?? '[]');
    } catch {
      return [];
    }
  }
  function toggleNav(e: MouseEvent, r: string) {
    e.preventDefault();
    e.stopPropagation();
    if (route.r.name === r || NAV.find((n) => n.r === r)?.children?.some((c) => c.r === route.r.name)) return;
    navExpanded = navExpanded.includes(r) ? navExpanded.filter((x) => x !== r) : [...navExpanded, r];
    try {
      localStorage.setItem('ausfallnix.nav', JSON.stringify(navExpanded));
    } catch {
      /* ignorieren */
    }
  }
  const navActive = (n: NavItem) => route.r.name === n.r || !!n.children?.some((c) => route.r.name === c.r);
  const navOpenFor = (n: NavItem) => navActive(n) || navExpanded.includes(n.r);
  const ROLE_LABEL = { read: 'Lesen', write: 'Schreiben', admin: 'Admin' } as const;
</script>

<svelte:window onkeydown={onkey} />

<div class="app">
  {#if navOpen}
    <button class="backdrop" onclick={() => (navOpen = false)} aria-label="Menü schliessen"></button>
  {/if}
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
  <aside class="side" class:open={navOpen} onclick={sideClick}>
    <a class="brand" href={link('')} title="Übersicht">
      <img src={logo} alt="Ausfallnix" />
    </a>
    <nav class="menu">
      {#each NAV as n (n.r)}
        <a href={link(n.href)} class:on={route.r.name === n.r}>
          <Icon name={n.icon} />{n.label}
          {#if n.children}
            <button class="caret ghost" class:open={navOpenFor(n)} class:locked={navActive(n)}
              aria-label={navOpenFor(n) ? 'zuklappen' : 'aufklappen'} aria-expanded={navOpenFor(n)}
              onclick={(e) => toggleNav(e, n.r)}>
              <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true"><path d="M3 1.5 6.5 5 3 8.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" /></svg>
            </button>
          {/if}
        </a>
        {#if n.children && navOpenFor(n)}
          {#each n.children as c (c.r)}
            <a class="sub" href={link(c.href)} class:on={route.r.name === c.r}><Icon name={c.icon} size={15} />{c.label}</a>
          {/each}
        {/if}
      {/each}
    </nav>
    <div class="sect">Objekte</div>
    <div class="treebox"><Tree /></div>
    <div class="user">
      <span class="ellipsis">
        {#if session.auth === 'none'}
          <b>Ohne Login</b>
        {:else}
          <b>{session.name}</b>
        {/if}
        <span class="role">{ROLE_LABEL[session.role]}{session.uiReadOnly ? ' (UI nur lesen)' : ''}</span>
      </span>
      {#if session.auth === 'key'}
        <button class="ghost small" onclick={logout} title="Abmelden"><Icon name="logout" size={15} />Abmelden</button>
      {/if}
    </div>
    <div class="foot">
      <span class="live" class:on={live.connected}>
        <span class="pulse"></span>{live.connected ? 'Live verbunden' : 'Verbindung unterbrochen'}
      </span>
      <button class="ghost small" onclick={nextTheme} title="Darstellung umschalten">
        <Icon name={theme === 'dark' ? 'moon' : theme === 'light' ? 'sun' : 'auto'} size={15} />
        {THEME_LABEL[theme]}
      </button>
    </div>
    {#if session.version}<div class="version">Ausfallnix {session.version}</div>{/if}
  </aside>

  <div class="mainwrap">
    <header class="top">
      <button class="burger" onclick={() => (navOpen = true)} aria-label="Menü öffnen" aria-expanded={navOpen}>
        <Icon name="menu" size={20} />
      </button>
      <button class="search" onclick={() => (searchOpen = true)}>
        <Icon name="search" size={16} /><span>Suchen …</span><kbd>Ctrl K</kbd>
      </button>
      <span style:flex="1"></span>
      <nav class="totals">
        {#each TOP as s (s)}
          <a class="tot" href={link('sensors?status=' + STATUS_NAMES[s])} class:zero={M().total[s] === 0}
            title={STATUS_LABEL[s]}>
            <span class="dot" style:background={statusVar(s)}></span><span class="num">{num(M().total[s])}</span>
          </a>
        {/each}
      </nav>
      {#if can('write')}
        <button class="primary" onclick={() => (addDevice = true)}><Icon name="plus" size={16} stroke={2.2} /><span class="lbl">Gerät hinzufügen</span></button>
      {/if}
    </header>

    <main class="main">
      {#if live.loading}
        <div class="empty">Lade Daten …</div>
      {:else if live.error && M().nSensors === 0 && M().gId.length === 0}
        <div class="empty">Fehler: {live.error}</div>
      {:else if route.r.name === 'group'}
        {#key route.r.id}<GroupView id={route.r.id} />{/key}
      {:else if route.r.name === 'device'}
        {#key route.r.id}<DeviceView id={route.r.id} />{/key}
      {:else if route.r.name === 'sensor'}
        {#key route.r.id}<SensorView id={route.r.id} />{/key}
      {:else if route.r.name === 'sensors'}
        <SensorsView params={route.r.params} />
      {:else if route.r.name === 'scheduler'}
        <SchedulerView />
      {:else if route.r.name === 'health'}
        <HealthView />
      {:else if route.r.name === 'notifications'}
        {#if can('admin')}<NotificationsView />{:else}<div class="empty">Nur mit einem Admin-Key verfügbar</div>{/if}
      {:else if route.r.name === 'keys'}
        {#if can('admin')}<KeysView />{:else}<div class="empty">Nur mit einem Admin-Key verfügbar</div>{/if}
      {:else if route.r.name === 'audit'}
        {#if can('admin')}<AuditView />{:else}<div class="empty">Nur mit einem Admin-Key verfügbar</div>{/if}
      {:else}
        <Dashboard />
      {/if}
    </main>
  </div>
</div>

<Search bind:open={searchOpen} />
{#if addDevice}<ObjectEditor kind="device" parent={addParent} onclose={() => (addDevice = false)} />{/if}

<div class="toasts">
  {#each toasts as t (t.id)}
    <div class="toast panel" class:error={t.kind === 'error'}>{t.text}</div>
  {/each}
</div>

<style>
  .app {
    display: grid;
    grid-template-columns: 284px minmax(0, 1fr);
    height: 100%;
  }
  /* Seitenleiste: gleicher Hintergrund wie die Fläche, ohne Trennlinie */
  .side {
    display: flex;
    flex-direction: column;
    min-height: 0;
    padding: 18px 12px 12px;
  }
  .brand {
    display: flex;
    justify-content: center;
    padding: 0 10px 14px;
  }
  .brand img {
    display: block;
    width: 100%;
    max-width: 230px;
    height: auto;
  }
  .menu {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .menu a {
    display: flex;
    align-items: center;
    gap: 11px;
    padding: 9px 12px;
    border-radius: 11px;
    color: var(--muted);
    font-weight: 600;
  }
  .menu a:hover {
    color: var(--text);
    background: var(--hover);
  }
  /* Unterpunkt (Audit-Log unter API-Keys) */
  .menu a.sub {
    margin-left: 22px;
    padding: 6px 12px;
    font-size: 13px;
    gap: 9px;
  }
  .menu .caret {
    margin-left: auto;
    width: 22px;
    height: 22px;
    padding: 0;
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: var(--muted);
    border-radius: 6px;
    transition: transform 0.1s;
  }
  .menu .caret.open {
    transform: rotate(90deg);
  }
  .menu .caret.locked {
    opacity: 0.45;
    cursor: default;
  }
  .menu a.on {
    background: var(--sel);
    color: var(--text);
    box-shadow: var(--shadow-pill);
  }
  .sect {
    margin: 18px 12px 6px;
    padding-top: 14px;
    border-top: 1px solid var(--border-strong);
    font-size: 11px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--faint);
  }
  .treebox {
    flex: 1;
    min-height: 0;
  }
  .user {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 10px 6px 0;
    border-top: 1px solid var(--border-strong);
    margin-top: 8px;
    font-size: 12px;
  }
  .user > span {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }
  .user .role {
    color: var(--muted);
  }
  .foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 10px 6px 0;
    border-top: 1px solid var(--border-strong);
    margin-top: 8px;
    font-size: 12px;
  }
  .version {
    padding: 6px 6px 0;
    font-size: 11px;
    color: var(--muted);
    font-variant-numeric: tabular-nums;
  }
  .live {
    display: flex;
    align-items: center;
    gap: 7px;
    color: var(--st-down);
    font-weight: 600;
  }
  .live.on {
    color: var(--muted);
  }
  .pulse {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--st-down);
  }
  .live.on .pulse {
    background: var(--st-up);
    box-shadow: 0 0 0 3px color-mix(in srgb, var(--st-up) 22%, transparent);
  }

  .mainwrap {
    display: flex;
    flex-direction: column;
    min-width: 0;
    min-height: 0;
  }
  .top {
    display: flex;
    align-items: center;
    gap: 14px;
    padding: 16px 24px 4px;
  }
  .search {
    width: 340px;
    justify-content: flex-start;
    gap: 9px;
    color: var(--muted);
    font-weight: 500;
    border-color: var(--border);
    background: var(--panel);
    padding: 8px 14px;
  }
  .search kbd {
    margin-left: auto;
    font: 600 11px var(--font);
    color: var(--faint);
    background: var(--hover);
    border-radius: 6px;
    padding: 1px 6px;
  }
  .totals {
    display: flex;
    gap: 4px;
    background: var(--panel);
    border: 1px solid var(--border);
    border-radius: 999px;
    padding: 4px;
  }
  .tot {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 3px 10px;
    border-radius: 999px;
    font-weight: 700;
  }
  .tot:hover {
    background: var(--hover);
    color: inherit;
  }
  .tot.zero {
    color: var(--faint);
    font-weight: 500;
  }
  .tot.zero .dot {
    opacity: 0.35;
  }
  .main {
    flex: 1;
    min-height: 0;
    min-width: 0;
    overflow: hidden;
  }
  .burger,
  .backdrop {
    display: none;
  }
  .toasts {
    position: fixed;
    right: 20px;
    bottom: 20px;
    display: flex;
    flex-direction: column;
    gap: 8px;
    z-index: 200;
  }
  .toast {
    padding: 11px 16px;
    border-left: 4px solid var(--st-up);
    max-width: 420px;
    font-weight: 600;
  }
  .toast.error {
    border-left-color: var(--st-down);
  }
  @media (max-width: 860px) {
    .app {
      grid-template-columns: 1fr;
    }
    /* Seitenleiste als Overlay von links */
    .side {
      position: fixed;
      inset: 0 auto 0 0;
      z-index: 80;
      width: min(300px, 86vw);
      background: var(--bg);
      box-shadow: 0 0 40px rgb(0 0 0 / 0.25);
      transform: translateX(-105%);
      visibility: hidden;
      transition:
        transform 0.2s ease,
        visibility 0.2s;
    }
    .side.open {
      transform: none;
      visibility: visible;
    }
    .backdrop,
    .backdrop:hover:not(:disabled) {
      display: block;
      position: fixed;
      inset: 0;
      z-index: 79;
      padding: 0;
      border: 0;
      border-radius: 0;
      background: rgb(0 0 0 / 0.4);
      box-shadow: none;
    }
    .burger {
      display: inline-flex;
      flex: none;
      padding: 8px 10px;
    }
    .top {
      gap: 10px;
      padding: 12px 14px 4px;
    }
    .search {
      width: auto;
      flex: 1;
      min-width: 0;
    }
    .search kbd {
      display: none;
    }
    .totals {
      display: none;
    }
  }
  @media (max-width: 520px) {
    .lbl {
      display: none;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .side {
      transition: none;
    }
  }
</style>
