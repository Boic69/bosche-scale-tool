<svelte:head>
  <link rel="preconnect" href="https://fonts.googleapis.com" />
  <link rel="preconnect" href="https://fonts.gstatic.com" crossorigin="anonymous" />
  <link href="https://fonts.googleapis.com/css2?family=Plus+Jakarta+Sans:wght@400;500;600;700&family=JetBrains+Mono:wght@400;500;600&display=swap" rel="stylesheet" />
</svelte:head>

<script lang="ts">
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { onMount, onDestroy } from 'svelte';
  import CommissionWizard from '$lib/CommissionWizard.svelte';

  // ── types ──────────────────────────────────────────────────────────────────

  interface Scale {
    id: number;
    rawValue: number;
    flags: number;
    address: number | null;
    filter: number | null;
    maxRaw: number | null;
    incIdx: number | null;
    version: string | null;
    lastSeenMs: number;
    pendingNewId: number | null;
  }

  interface Frame {
    ts_ms: number;
    dir: string;
    hex: string;
  }

  interface SerialReply {
    ts_ms: number;
    id: number;
    opcode: number;
    value: number;
    extra: number;
    hex: string;
  }

  // ── constants ──────────────────────────────────────────────────────────────

  const INC_LABELS = ['0.001', '0.002', '0.005', '0.010', '0.020', '0.050', '0.100', '0.200', '0.500', '1.000'];
  const STALE_MS = 5000;

  // ── state ──────────────────────────────────────────────────────────────────

  interface PortInfo {
    name: string;
    is_usb: boolean;
  }

  let scales = $state<Scale[]>([]);
  let selId = $state<number | null>(null);
  let connected = $state(false);
  let ports = $state<PortInfo[]>([]);
  let port = $state('');
  let frames = $state<Frame[]>([]);
  let errMsg = $state('');

  let scaleIds = $state<number[]>([1, 2, 3, 4]);
  let addIdInput = $state('');
  let wizardOpen = $state(false);

  // Cal panel inputs
  let calFilter = $state('');
  let calMax = $state('');
  let calLoad = $state('');
  let calIncIdx = $state(0);
  let calNewAddr = $state('');

  // ── derived ────────────────────────────────────────────────────────────────

  let sel = $derived(selId !== null ? scales.find(s => s.id === selId) ?? null : null);
  const RENAME_HOLD_MS = 15000;
  let visibleScales = $derived(
    scales.filter(s => Date.now() - s.lastSeenMs < (s.pendingNewId !== null ? RENAME_HOLD_MS : STALE_MS))
  );

  // ── helpers ────────────────────────────────────────────────────────────────

  function signedValue(raw: number, flags: number): number {
    return (flags & 0xC0) === 0x80 ? -raw : raw;
  }

  function formatWeight(raw: number, flags: number): string {
    return (signedValue(raw, flags) / 1000).toFixed(3);
  }

  function statusLabel(flags: number): string {
    if (flags === 0xE0) return 'UNCAL';
    if (flags === 0x70) return 'ZERO';
    if (flags === 0x60 || flags === 0x20 || flags === 0x30 || flags === 0xA0) return 'OK';
    return `0x${flags.toString(16).toUpperCase().padStart(2, '0')}`;
  }

  function statusClass(flags: number): string {
    if (flags === 0xE0) return 'status-uncal';
    if (flags === 0x70) return 'status-zero';
    return 'status-ok';
  }

  function upsertScale(id: number, patch: Partial<Scale>): void {
    const idx = scales.findIndex(s => s.id === id);
    if (idx === -1) {
      scales = [...scales, { id, rawValue: 0, flags: 0x60, address: null, filter: null, maxRaw: null, incIdx: null, version: null, lastSeenMs: Date.now(), pendingNewId: null, ...patch }];
    } else {
      scales = scales.map((s, i) => i === idx ? { ...s, ...patch } : s);
    }
  }

  function handleReply(reply: SerialReply): void {
    switch (reply.opcode) {
      case 0x82: {
        // Check if this reply is confirming a pending rename
        const renameSource = scales.find(s => s.pendingNewId === reply.id);
        if (renameSource) {
          if (selId === renameSource.id) selId = reply.id;
          scales = scales.filter(s => s.id !== renameSource.id);
        }
        upsertScale(reply.id, { rawValue: reply.value, flags: reply.extra, lastSeenMs: Date.now() });
        break;
      }
      case 0x81: upsertScale(reply.id, { address: reply.value }); break;
      case 0x84: upsertScale(reply.id, { maxRaw: reply.value }); break;
      case 0x85: upsertScale(reply.id, { incIdx: reply.value }); break;
      case 0x8C: upsertScale(reply.id, { version: `${(reply.value >> 8) & 0xFF}.${reply.value & 0xFF}` }); break;
      case 0x8D: upsertScale(reply.id, { filter: reply.value }); break;
    }
  }

  function appendFrame(f: Frame): void {
    frames = [...frames.slice(-199), f];
  }

  function parseScaleIds(): number[] {
    return scaleIds;
  }

  function addId(): void {
    const raw = addIdInput.trim();
    // Support range like "1-10" or "1–10"
    const rangeMatch = raw.match(/^(\d+)\s*[-–]\s*(\d+)$/);
    if (rangeMatch) {
      const from = parseInt(rangeMatch[1], 10);
      const to   = parseInt(rangeMatch[2], 10);
      if (!isNaN(from) && !isNaN(to) && from <= to && to <= 199) {
        const next = [...scaleIds];
        for (let i = from; i <= to; i++) {
          if (!next.includes(i)) next.push(i);
        }
        scaleIds = next.sort((a, b) => a - b);
      }
    } else {
      const n = parseInt(raw, 10);
      if (!isNaN(n) && n >= 1 && n <= 199 && !scaleIds.includes(n)) {
        scaleIds = [...scaleIds, n].sort((a, b) => a - b);
      }
    }
    addIdInput = '';
  }

  function removeId(id: number): void {
    scaleIds = scaleIds.filter(n => n !== id);
  }

  function handleAddKeydown(e: KeyboardEvent): void {
    if (e.key === 'Enter') { e.preventDefault(); addId(); }
    if (e.key === 'Backspace' && addIdInput === '' && scaleIds.length > 0) {
      scaleIds = scaleIds.slice(0, -1);
    }
  }

  // ── event listeners ────────────────────────────────────────────────────────

  let unlisten: Array<() => void> = [];
  let staleTimer: ReturnType<typeof setInterval> | null = null;

  onMount(async () => {
    const ul = await Promise.all([
      listen<SerialReply>('serial-reply', e => handleReply(e.payload)),
      listen<Frame>('serial-frame', e => appendFrame(e.payload)),
      listen<string>('serial-connected', () => { connected = true; errMsg = ''; }),
      listen<void>('serial-disconnected', () => {
        connected = false;
        // Keep scales during a rename so the pending card stays visible
        if (!scales.some(s => s.pendingNewId !== null)) scales = [];
      }),
      listen<string>('serial-error', e => { errMsg = e.payload; connected = false; }),
    ]);
    unlisten = ul;

    // Prune scales that haven't replied recently so the grid stays accurate
    staleTimer = setInterval(() => {
      const now = Date.now();
      const pruned = scales.filter(s => {
        const threshold = s.pendingNewId !== null ? RENAME_HOLD_MS : STALE_MS;
        return now - s.lastSeenMs < threshold;
      });
      if (pruned.length !== scales.length) {
        const removedIds = new Set(scales.filter(s => {
          const threshold = s.pendingNewId !== null ? RENAME_HOLD_MS : STALE_MS;
          return now - s.lastSeenMs >= threshold;
        }).map(s => s.id));
        if (selId !== null && removedIds.has(selId)) selId = null;
        scales = pruned;
      }
    }, 1000);

    try {
      ports = await invoke<PortInfo[]>('list_ports');
      if (!port) {
        const best = ports.find(p => p.is_usb) ?? ports[0];
        if (best) port = best.name;
      }
    } catch {
      // no ports
    }
  });

  onDestroy(() => {
    unlisten.forEach(fn => fn());
    if (staleTimer !== null) clearInterval(staleTimer);
  });

  // ── actions ────────────────────────────────────────────────────────────────

  async function refreshPorts(): Promise<void> {
    try {
      ports = await invoke<PortInfo[]>('list_ports');
      if (!port) {
        const best = ports.find(p => p.is_usb) ?? ports[0];
        if (best) port = best.name;
      }
    } catch (e: unknown) {
      errMsg = String(e);
    }
  }

  async function connect(): Promise<void> {
    const ids = parseScaleIds();
    if (!port || ids.length === 0) { errMsg = 'Select a port and enter valid scale IDs.'; return; }
    try {
      await invoke('connect', { portName: port, scaleIds: ids });
    } catch (e: unknown) {
      errMsg = String(e);
    }
  }

  async function disconnect(): Promise<void> {
    try { await invoke('disconnect'); } catch { /* ignore */ }
  }

  async function doZero(id: number): Promise<void> {
    try { await invoke('send_zero', { id }); } catch (e: unknown) { errMsg = String(e); }
  }

  async function doCalZero(id: number): Promise<void> {
    try { await invoke('send_cal_zero', { id }); } catch (e: unknown) { errMsg = String(e); }
  }

  async function doReadParams(id: number): Promise<void> {
    try { await invoke('read_params', { id }); } catch (e: unknown) { errMsg = String(e); }
  }

  async function applyFilter(id: number): Promise<void> {
    const v = parseInt(calFilter, 10);
    if (isNaN(v)) return;
    try { await invoke('set_filter', { id, value: v }); } catch (e: unknown) { errMsg = String(e); }
  }

  async function applyMax(id: number): Promise<void> {
    const v = parseInt(calMax, 10);
    if (isNaN(v)) return;
    try { await invoke('set_max', { id, value: v }); } catch (e: unknown) { errMsg = String(e); }
  }

  async function applyLoad(id: number): Promise<void> {
    const v = parseInt(calLoad, 10);
    if (isNaN(v)) return;
    try { await invoke('set_load', { id, value: v }); } catch (e: unknown) { errMsg = String(e); }
  }

  async function applyInc(id: number): Promise<void> {
    try { await invoke('set_increment', { id, comboIndex: calIncIdx }); } catch (e: unknown) { errMsg = String(e); }
  }

  async function applyAddr(id: number): Promise<void> {
    const newId = parseInt(calNewAddr, 10);
    if (isNaN(newId) || newId < 1 || newId > 199) return;
    try {
      await invoke('set_address', { oldAddr: id, newAddr: newId });
      // Mark old scale as renaming — keeps card visible, sidebar stays open
      upsertScale(id, { pendingNewId: newId, lastSeenMs: Date.now() });
      // Update poll list on the running thread — no disconnect needed
      const updated = scaleIds.map(n => n === id ? newId : n);
      if (!updated.includes(newId)) updated.push(newId);
      scaleIds = updated.sort((a, b) => a - b);
      await invoke('update_scale_ids', { ids: updated });
      // selId stays on old card until new ID confirms in handleReply
    } catch (e: unknown) {
      errMsg = String(e);
    }
  }

  function selectScale(id: number): void {
    selId = selId === id ? null : id;
    if (selId !== null) {
      const s = scales.find(sc => sc.id === id);
      if (s) {
        calFilter = s.filter !== null ? String(s.filter) : '';
        calMax = s.maxRaw !== null ? String(s.maxRaw) : '';
        calIncIdx = s.incIdx ?? 0;
        calNewAddr = s.address !== null ? String(s.address) : '';
      }
      doReadParams(id);
    }
  }
</script>

<div class="app">
  <!-- ── header ── -->
  <header class="header">
    <div class="header-brand">
      <span class="header-logo">⚖</span>
      <span class="header-title">Bosche Scale Tool</span>
      <button class="commission-btn" onclick={() => { wizardOpen = true; }} disabled={!connected} title={!connected ? 'Connect to a port first' : ''}>Commission</button>
    </div>
    <div class="header-status">
      <span class="dot {connected ? 'dot-green' : 'dot-red'}"></span>
      <span class="status-text">{connected ? 'Connected' : 'Disconnected'}</span>
    </div>
  </header>

  <!-- ── body ── -->
  <div class="body">
    <!-- ── left sidebar: cal panel ── -->
    <aside class="sidebar" class:sidebar-hidden={selId === null}>
      {#if sel}
        <div class="panel-header">
          {#if sel.pendingNewId !== null}
            <span class="panel-title">Scale {sel.id} <span class="rename-arrow">→ {sel.pendingNewId}</span></span>
          {:else}
            <span class="panel-title">Scale {sel.id}</span>
          {/if}
          <button class="icon-btn" onclick={() => { selId = null; }} title="Close">✕</button>
        </div>

        <div class="panel-weight">
          <span class="big-value">{formatWeight(sel.rawValue, sel.flags)}</span>
          <span class="big-unit">kg</span>
        </div>

        <div class="panel-badges">
          {#if sel.pendingNewId !== null}
            <span class="badge status-pending">RENAMING → {sel.pendingNewId}</span>
          {:else}
            <span class="badge {statusClass(sel.flags)}">{statusLabel(sel.flags)}</span>
            {#if sel.version}<span class="badge badge-dim">v{sel.version}</span>{/if}
          {/if}
        </div>

        <div class="panel-actions">
          <button class="action-btn action-zero" onclick={() => doZero(sel!.id)}>Tare</button>
          <button class="action-btn action-calzero" onclick={() => doCalZero(sel!.id)}>Cal Zero</button>
          <button class="action-btn action-read" onclick={() => doReadParams(sel!.id)}>Read Params</button>
        </div>

        <div class="cal-section">
          <div class="cal-group">
            <label class="cal-label" for="cal-filter">Filter</label>
            <div class="cal-row">
              <input id="cal-filter" class="cal-input" type="number" bind:value={calFilter} placeholder={sel.filter !== null ? String(sel.filter) : '—'} />
              <button class="set-btn" onclick={() => applyFilter(sel!.id)}>Set</button>
            </div>
          </div>

          <div class="cal-group">
            <label class="cal-label" for="cal-max">Max (raw counts)</label>
            <div class="cal-row">
              <input id="cal-max" class="cal-input" type="number" bind:value={calMax} placeholder={sel.maxRaw !== null ? String(sel.maxRaw) : '—'} />
              <button class="set-btn" onclick={() => applyMax(sel!.id)}>Set</button>
            </div>
          </div>

          <div class="cal-group">
            <label class="cal-label" for="cal-load">Load (grams)</label>
            <div class="cal-row">
              <input id="cal-load" class="cal-input" type="number" bind:value={calLoad} />
              <button class="set-btn" onclick={() => applyLoad(sel!.id)}>Set</button>
            </div>
          </div>

          <div class="cal-group">
            <label class="cal-label" for="cal-inc">
              Increment
              {#if sel.incIdx !== null}<span class="cal-current">({INC_LABELS[sel.incIdx] ?? '?'} kg)</span>{/if}
            </label>
            <div class="cal-row">
              <select id="cal-inc" class="cal-select" bind:value={calIncIdx}>
                {#each INC_LABELS as label, i}
                  <option value={i}>{label} kg</option>
                {/each}
              </select>
              <button class="set-btn" onclick={() => applyInc(sel!.id)}>Set</button>
            </div>
          </div>

          <div class="cal-group">
            <label class="cal-label" for="cal-addr">
              Address
              {#if sel.address !== null}<span class="cal-current">(current: {sel.address})</span>{/if}
            </label>
            <div class="cal-row">
              <input id="cal-addr" class="cal-input" type="number" min="0" max="255" bind:value={calNewAddr} />
              <button class="set-btn set-btn-warn" onclick={() => applyAddr(sel!.id)}>Set</button>
            </div>
          </div>
        </div>
      {/if}
    </aside>

    <!-- ── main: scale grid ── -->
    <main class="main">
      {#if errMsg}
        <div class="error-banner">{errMsg} <button class="err-close" onclick={() => { errMsg = ''; }}>✕</button></div>
      {/if}

      {#if visibleScales.length === 0}
        <div class="empty-state">
          <span class="empty-icon">⚖</span>
          <p>No scales detected yet.</p>
          <p class="empty-sub">Connect to a COM port and scales will appear as they respond.</p>
        </div>
      {:else}
        <div class="scale-grid">
          {#each visibleScales as scale (scale.id)}
            <div
              class="scale-card {statusClass(scale.flags)} {selId === scale.id ? 'card-selected' : ''}"
              role="button"
              tabindex="0"
              onclick={() => selectScale(scale.id)}
              onkeydown={(e) => { if (e.key === 'Enter' || e.key === ' ') selectScale(scale.id); }}
            >
              <div class="card-header">
                {#if scale.pendingNewId !== null}
                  <span class="card-id">ID {scale.id} <span class="rename-arrow">→ {scale.pendingNewId}</span></span>
                  <span class="card-status status-pending">RENAMING</span>
                {:else}
                  <span class="card-id">ID {scale.id}</span>
                  <span class="card-status {statusClass(scale.flags)}">{statusLabel(scale.flags)}</span>
                {/if}
              </div>
              <div class="card-weight">
                <span class="card-value">{formatWeight(scale.rawValue, scale.flags)}</span>
                <span class="card-unit">kg</span>
              </div>
              <div class="card-footer">
                {#if scale.filter !== null}<span class="card-meta">F:{scale.filter}</span>{/if}
                {#if scale.incIdx !== null}<span class="card-meta">Δ{INC_LABELS[scale.incIdx] ?? '?'}</span>{/if}
                {#if scale.maxRaw !== null}<span class="card-meta">Max:{scale.maxRaw}</span>{/if}
                <button class="zero-pill" onclick={(e) => { e.stopPropagation(); doZero(scale.id); }}>Tare</button>
              </div>
            </div>
          {/each}
        </div>
      {/if}
    </main>
  </div>

  <!-- ── debug log ── -->
  <section class="debug-panel">
    <div class="debug-header">
      <span class="debug-title">Serial Frames</span>
      <button class="icon-btn" onclick={() => { frames = []; }}>Clear</button>
    </div>
    <div class="debug-log">
      {#each frames as f (f.ts_ms + f.dir + f.hex)}
        <div class="frame {f.dir === 'TX' ? 'frame-tx' : 'frame-rx'}">
          <span class="frame-ts">{new Date(f.ts_ms).toISOString().slice(11, 23)}</span>
          <span class="frame-dir">{f.dir}</span>
          <span class="frame-hex">{f.hex}</span>
        </div>
      {/each}
    </div>
  </section>

  {#if wizardOpen}
    <CommissionWizard
      {scales}
      {port}
      onClose={() => { wizardOpen = false; }}
    />
  {/if}

  <!-- ── connection bar ── -->
  <footer class="conn-bar">
    <div class="conn-group">
      <label class="conn-label" for="conn-port">Port</label>
      <select id="conn-port" class="conn-select" bind:value={port} disabled={connected}>
        {#each ports as p}
          <option value={p.name}>{p.name}{p.is_usb ? ' ★' : ''}</option>
        {/each}
        {#if ports.length === 0}
          <option value="">— no ports —</option>
        {/if}
      </select>
      <button class="icon-btn" onclick={refreshPorts} title="Refresh ports">↻</button>
    </div>
    <div class="conn-group">
      <label class="conn-label" for="conn-ids-add">Scale IDs</label>
      <div class="ids-chips" class:ids-chips--disabled={connected}>
        {#each scaleIds as id (id)}
          <span class="id-chip">
            {id}
            {#if !connected}
              <button class="chip-remove" onclick={() => removeId(id)} aria-label="Remove {id}">×</button>
            {/if}
          </span>
        {/each}
        {#if !connected}
          <input
            id="conn-ids-add"
            class="ids-add-input"
            type="text"
            placeholder={scaleIds.length === 0 ? '1 or 1-10' : '+'}
            bind:value={addIdInput}
            onkeydown={handleAddKeydown}
            onblur={addId}
          />
        {/if}
      </div>
    </div>
    {#if !connected}
      <button class="conn-btn conn-btn-connect" onclick={connect}>Connect</button>
    {:else}
      <button class="conn-btn conn-btn-disconnect" onclick={disconnect}>Disconnect</button>
    {/if}
  </footer>
</div>

<style>
  /* ── design tokens ── */
  :global(*) { box-sizing: border-box; margin: 0; padding: 0; }
  :global(body) {
    background: #09090B;
    color: #E4E4E7;
    font-family: 'Plus Jakarta Sans', system-ui, sans-serif;
    font-size: 14px;
    overflow: hidden;
  }

  :root {
    --bg: #09090B;
    --s0: #0A0A0E;
    --s1: #111115;
    --s2: #18181C;
    --s3: #27272A;
    --s4: #3F3F46;
    --text: #E4E4E7;
    --muted: #71717A;
    --indigo: #818CF8;
    --indigo-dim: #4F46E5;
    --emerald: #34D399;
    --rose: #FB7185;
    --amber: #FBBF24;
    --border: #27272A;
    --r: 8px;
  }

  /* ── layout ── */
  .app {
    display: flex;
    flex-direction: column;
    height: 100vh;
    background: var(--bg);
    overflow: hidden;
  }

  .body {
    flex: 1;
    display: flex;
    overflow: hidden;
  }

  /* ── header ── */
  .header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0 20px;
    height: 48px;
    background: var(--s1);
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }

  .header-brand {
    display: flex;
    align-items: center;
    gap: 10px;
  }

  .header-logo { font-size: 20px; }

  .header-title {
    font-size: 15px;
    font-weight: 600;
    letter-spacing: -0.01em;
    color: var(--text);
  }

  .commission-btn {
    background: rgba(129,140,248,0.1);
    border: 1px solid rgba(129,140,248,0.3);
    border-radius: 6px;
    color: #818CF8;
    font-family: inherit;
    font-size: 12px;
    font-weight: 600;
    padding: 4px 12px;
    cursor: pointer;
    transition: background 0.15s;
    margin-left: 12px;
  }

  .commission-btn:hover { background: rgba(129,140,248,0.2); }
  .commission-btn:disabled { opacity: 0.35; cursor: not-allowed; }

  .header-status {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    flex-shrink: 0;
  }

  .dot-green { background: var(--emerald); box-shadow: 0 0 6px var(--emerald); }
  .dot-red   { background: var(--rose); }

  .status-text { color: var(--muted); font-size: 12px; }

  /* ── sidebar ── */
  .sidebar {
    width: 280px;
    flex-shrink: 0;
    background: var(--s1);
    border-right: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    overflow-y: auto;
    transition: width 0.2s ease;
  }

  .sidebar-hidden {
    width: 0;
    overflow: hidden;
  }

  .panel-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 16px 16px 8px;
  }

  .panel-title { font-weight: 600; font-size: 14px; color: var(--indigo); }

  .panel-weight {
    display: flex;
    align-items: baseline;
    gap: 6px;
    padding: 8px 16px 4px;
  }

  .big-value {
    font-family: 'JetBrains Mono', monospace;
    font-size: 42px;
    font-weight: 600;
    color: var(--text);
    line-height: 1;
    letter-spacing: -0.03em;
  }

  .big-unit { color: var(--muted); font-size: 16px; }

  .panel-badges {
    display: flex;
    gap: 6px;
    padding: 4px 16px 12px;
  }

  .panel-actions {
    display: flex;
    gap: 6px;
    padding: 0 16px 16px;
  }

  .action-btn {
    flex: 1;
    padding: 7px 6px;
    border-radius: var(--r);
    border: 1px solid var(--border);
    background: var(--s2);
    color: var(--text);
    font-family: inherit;
    font-size: 12px;
    font-weight: 500;
    cursor: pointer;
    transition: background 0.15s, border-color 0.15s;
  }

  .action-btn:hover { background: var(--s3); border-color: var(--s4); }
  .action-zero:hover    { border-color: var(--indigo); color: var(--indigo); }
  .action-calzero:hover { border-color: var(--emerald); color: var(--emerald); }
  .action-read:hover    { border-color: var(--muted); }

  /* ── cal section ── */
  .cal-section {
    padding: 0 16px 20px;
    display: flex;
    flex-direction: column;
    gap: 12px;
    border-top: 1px solid var(--border);
    padding-top: 16px;
  }

  .cal-group { display: flex; flex-direction: column; gap: 5px; }

  .cal-label {
    font-size: 11px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--muted);
  }

  .cal-current { font-weight: 400; text-transform: none; letter-spacing: 0; margin-left: 4px; }

  .cal-row { display: flex; gap: 6px; }

  .cal-input, .cal-select {
    flex: 1;
    background: var(--s2);
    border: 1px solid var(--border);
    border-radius: var(--r);
    color: var(--text);
    font-family: 'JetBrains Mono', monospace;
    font-size: 13px;
    padding: 6px 8px;
    outline: none;
    transition: border-color 0.15s;
  }

  .cal-input:focus, .cal-select:focus { border-color: var(--indigo); }

  .set-btn {
    padding: 6px 12px;
    border-radius: var(--r);
    border: 1px solid var(--indigo-dim);
    background: transparent;
    color: var(--indigo);
    font-family: inherit;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    transition: background 0.15s;
  }

  .set-btn:hover { background: rgba(129, 140, 248, 0.12); }
  .set-btn-warn  { border-color: var(--rose); color: var(--rose); }
  .set-btn-warn:hover { background: rgba(251, 113, 133, 0.12); }

  /* ── main ── */
  .main {
    flex: 1;
    overflow-y: auto;
    padding: 20px;
  }

  .error-banner {
    background: rgba(251, 113, 133, 0.12);
    border: 1px solid rgba(251, 113, 133, 0.4);
    border-radius: var(--r);
    color: var(--rose);
    padding: 10px 14px;
    margin-bottom: 16px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    font-size: 13px;
  }

  .err-close {
    background: none;
    border: none;
    color: var(--rose);
    cursor: pointer;
    font-size: 14px;
    padding: 0 4px;
    opacity: 0.7;
  }
  .err-close:hover { opacity: 1; }

  .empty-state {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    height: 100%;
    gap: 10px;
    color: var(--muted);
    text-align: center;
    padding: 60px 20px;
  }

  .empty-icon { font-size: 48px; opacity: 0.3; }
  .empty-sub  { font-size: 13px; max-width: 300px; line-height: 1.6; }

  /* ── scale grid ── */
  .scale-grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
    gap: 14px;
  }

  .scale-card {
    background: var(--s1);
    border: 1px solid var(--border);
    border-radius: 10px;
    padding: 0;
    cursor: pointer;
    text-align: left;
    font-family: inherit;
    color: var(--text);
    overflow: hidden;
    transition: border-color 0.15s, box-shadow 0.15s, transform 0.1s;
    position: relative;
  }

  .scale-card::before {
    content: '';
    display: block;
    height: 3px;
    width: 100%;
  }

  .status-ok::before    { background: var(--emerald); }
  .status-zero::before  { background: var(--indigo); }
  .status-uncal::before { background: var(--rose); }

  .scale-card:hover { border-color: var(--s4); box-shadow: 0 4px 20px rgba(0,0,0,0.4); transform: translateY(-1px); }
  .card-selected    { border-color: var(--indigo) !important; box-shadow: 0 0 0 1px var(--indigo), 0 4px 20px rgba(129,140,248,0.15) !important; }

  .card-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 12px 14px 4px;
  }

  .card-id { font-size: 11px; font-weight: 700; letter-spacing: 0.05em; text-transform: uppercase; color: var(--muted); }

  .card-status {
    font-size: 10px;
    font-weight: 700;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    padding: 2px 7px;
    border-radius: 99px;
  }

  .card-status.status-ok      { background: rgba(52,211,153,0.12); color: var(--emerald); }
  .card-status.status-zero    { background: rgba(129,140,248,0.12); color: var(--indigo); }
  .card-status.status-uncal   { background: rgba(251,113,133,0.12); color: var(--rose); }
  .card-status.status-pending { background: rgba(251,191,36,0.12); color: var(--amber); animation: pulse 1.2s ease-in-out infinite; }

  .card-weight {
    display: flex;
    align-items: baseline;
    gap: 5px;
    padding: 6px 14px 10px;
  }

  .card-value {
    font-family: 'JetBrains Mono', monospace;
    font-size: 36px;
    font-weight: 600;
    line-height: 1;
    letter-spacing: -0.03em;
  }

  .card-unit { font-size: 13px; color: var(--muted); }

  .card-footer {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 8px 14px 12px;
    border-top: 1px solid var(--border);
    flex-wrap: wrap;
  }

  .card-meta { font-size: 10px; color: var(--muted); font-family: 'JetBrains Mono', monospace; }

  .zero-pill {
    margin-left: auto;
    padding: 3px 10px;
    border-radius: 99px;
    border: 1px solid var(--border);
    background: var(--s2);
    color: var(--muted);
    font-family: inherit;
    font-size: 10px;
    font-weight: 600;
    cursor: pointer;
    transition: border-color 0.15s, color 0.15s;
  }

  .zero-pill:hover { border-color: var(--indigo); color: var(--indigo); }

  /* ── badge ── */
  .badge {
    font-size: 10px;
    font-weight: 700;
    letter-spacing: 0.06em;
    text-transform: uppercase;
    padding: 3px 8px;
    border-radius: 99px;
  }

  .badge.status-ok      { background: rgba(52,211,153,0.12); color: var(--emerald); }
  .badge.status-zero    { background: rgba(129,140,248,0.12); color: var(--indigo); }
  .badge.status-uncal   { background: rgba(251,113,133,0.12); color: var(--rose); }
  .badge.status-pending { background: rgba(251,191,36,0.12); color: var(--amber); animation: pulse 1.2s ease-in-out infinite; }
  .badge-dim            { background: var(--s2); color: var(--muted); }

  .rename-arrow { color: var(--amber); font-weight: 700; }

  @keyframes pulse {
    0%, 100% { opacity: 1; }
    50%       { opacity: 0.45; }
  }

  /* ── debug panel ── */
  .debug-panel {
    height: 160px;
    background: var(--s0);
    border-top: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    flex-shrink: 0;
  }

  .debug-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 6px 14px;
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }

  .debug-title { font-size: 11px; font-weight: 600; text-transform: uppercase; letter-spacing: 0.06em; color: var(--muted); }

  .debug-log {
    flex: 1;
    overflow-y: auto;
    padding: 4px 0;
    font-family: 'JetBrains Mono', monospace;
    font-size: 11px;
  }

  .frame {
    display: flex;
    gap: 10px;
    align-items: baseline;
    padding: 1px 14px;
    line-height: 1.8;
  }

  .frame:hover { background: var(--s1); }

  .frame-ts  { color: var(--muted); min-width: 100px; flex-shrink: 0; }
  .frame-dir { min-width: 24px; font-weight: 700; flex-shrink: 0; }
  .frame-hex { color: var(--text); word-break: break-all; }

  .frame-tx .frame-dir { color: var(--indigo); }
  .frame-rx .frame-dir { color: var(--emerald); }

  /* ── connection bar ── */
  .conn-bar {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 0 16px;
    height: 48px;
    background: var(--s1);
    border-top: 1px solid var(--border);
    flex-shrink: 0;
  }

  .conn-group { display: flex; align-items: center; gap: 6px; }
  .conn-label { font-size: 11px; font-weight: 600; text-transform: uppercase; letter-spacing: 0.06em; color: var(--muted); white-space: nowrap; }

  .conn-select, .conn-input {
    background: var(--s2);
    border: 1px solid var(--border);
    border-radius: var(--r);
    color: var(--text);
    font-family: 'JetBrains Mono', monospace;
    font-size: 13px;
    padding: 5px 8px;
    outline: none;
    transition: border-color 0.15s;
  }

  .conn-select:focus { border-color: var(--indigo); }
  .conn-select:disabled { opacity: 0.5; cursor: not-allowed; }

  /* ── id chips ── */
  .ids-chips {
    display: flex;
    align-items: center;
    flex-wrap: nowrap;
    gap: 3px;
    background: var(--s2);
    border: 1px solid var(--border);
    border-radius: var(--r);
    padding: 4px 6px;
    min-width: 80px;
    max-width: 320px;
    overflow-x: auto;
    scrollbar-width: none;
    transition: border-color 0.15s;
  }
  .ids-chips:focus-within { border-color: var(--indigo); }
  .ids-chips--disabled { opacity: 0.5; pointer-events: none; }

  .id-chip {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    background: var(--s3);
    border-radius: 4px;
    padding: 1px 6px;
    font-family: 'JetBrains Mono', monospace;
    font-size: 12px;
    color: var(--text);
    white-space: nowrap;
    flex-shrink: 0;
  }

  .chip-remove {
    background: none;
    border: none;
    color: var(--muted);
    cursor: pointer;
    padding: 0;
    font-size: 13px;
    line-height: 1;
    display: flex;
    align-items: center;
    transition: color 0.1s;
  }
  .chip-remove:hover { color: var(--rose); }

  .ids-add-input {
    background: none;
    border: none;
    outline: none;
    color: var(--text);
    font-family: 'JetBrains Mono', monospace;
    font-size: 12px;
    width: 44px;
    min-width: 20px;
    padding: 1px 2px;
    flex-shrink: 0;
  }
  .ids-add-input::placeholder { color: var(--s4); }

  .conn-btn {
    padding: 6px 18px;
    border-radius: var(--r);
    border: none;
    font-family: inherit;
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
    transition: opacity 0.15s, transform 0.1s;
    margin-left: auto;
  }

  .conn-btn:hover   { opacity: 0.85; transform: translateY(-1px); }
  .conn-btn:active  { transform: translateY(0); }
  .conn-btn-connect    { background: var(--indigo); color: #fff; }
  .conn-btn-disconnect { background: var(--rose); color: #fff; }

  .icon-btn {
    background: none;
    border: 1px solid var(--border);
    border-radius: 6px;
    color: var(--muted);
    cursor: pointer;
    font-size: 13px;
    padding: 3px 8px;
    transition: color 0.15s, border-color 0.15s;
    line-height: 1.6;
  }

  .icon-btn:hover { color: var(--text); border-color: var(--s4); }

  /* ── scrollbars ── */
  :global(::-webkit-scrollbar)       { width: 6px; height: 6px; }
  :global(::-webkit-scrollbar-track) { background: transparent; }
  :global(::-webkit-scrollbar-thumb) { background: var(--s4); border-radius: 3px; }
  :global(::-webkit-scrollbar-thumb:hover) { background: var(--muted); }
</style>
