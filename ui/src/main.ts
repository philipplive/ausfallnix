import { mount } from 'svelte';
import '@fontsource-variable/mulish';
import './app.css';
import Root from './Root.svelte';
import { initSession } from './lib/auth.svelte';
import { start } from './lib/store.svelte';

// Daten und Live-Verbindung erst nach erfolgreicher Anmeldung
initSession().then((ok) => ok && start());
mount(Root, { target: document.getElementById('app')! });
