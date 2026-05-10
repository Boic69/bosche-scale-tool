<script lang="ts">
  import { invoke } from '@tauri-apps/api/core';
  import { onDestroy } from 'svelte';

  // ── types ──────────────────────────────────────────────────────────────────

  interface Scale {
    id: number;
    rawValue: number;
    lastSeenMs: number;
  }

  interface TempScale {
    tempId: number;
    baseline: number | null;
    finalId: number | null;
    calibrated: boolean;
    detecting: boolean;
    detectStartMs: number | null;
  }

  type Phase = 'setup' | 'assigning' | 'zeroing' | 'calibrating' | 'done';

  interface Props {
    scales: Scale[];
    port: string;
    onClose: () => void;
  }

  const { scales, port, onClose }: Props = $props();

  // ── constants ────────────────────────────────────────────────────────────

  const TEMP_BASE = 100;
  const STABILIZE_MS = 1500;
  const LIVE_MS = 2500;

  // ── wizard state ─────────────────────────────────────────────────────────

  let phase = $state<Phase>('setup');

  // setup fields
  let fromPreset = $state<number | 'custom'>(1);
  let toPreset   = $state<number | 'custom'>(10);
  let fromCustom = $state(1);
  let toCustom   = $state(10);
  let knownWeight = $state(1000);
  let defaultId = $state(1);

  const FROM_PRESETS = [1, 6, 11, 16, 21, 31, 41, 51];
  const TO_PRESETS   = [5, 10, 15, 20, 25, 30, 40, 50, 60];

  let finalIdStart = $derived(fromPreset === 'custom' ? fromCustom : (fromPreset as number));
  let finalIdEnd   = $derived(toPreset   === 'custom' ? toCustom   : (toPreset   as number));
  let scaleCount   = $derived(Math.max(1, finalIdEnd - finalIdStart + 1));
  let rangeValid   = $derived(finalIdStart >= 1 && finalIdEnd >= finalIdStart && finalIdEnd <= 199);

  // assignment state
  let tempScales = $state<TempScale[]>([]);
  let assignGuard = $state(false);

  // calibration state
  let detectInterval: ReturnType<typeof setInterval> | null = null;
  let nextFinalId = $state(1);
  let isDetecting = $state(false);

  // timestamp of the last successful assignment — used to ignore stale lastSeenMs
  let lastAssignedMs = $state(0);

  // error
  let errMsg = $state('');

  // ── derived ────────────────────────────────────────────────────────────

  let progressPct = $derived.by((): number => {
    if (phase === 'setup') return 0;
    if (phase === 'assigning') {
      return tempScales.length === 0
        ? 5
        : Math.round((tempScales.length / scaleCount) * 45);
    }
    if (phase === 'zeroing') return 50;
    if (phase === 'calibrating') {
      const done = tempScales.filter(ts => ts.calibrated).length;
      return 50 + Math.round((done / scaleCount) * 50);
    }
    if (phase === 'done') return 100;
    return 0;
  });

  let calibratedCount = $derived(tempScales.filter(ts => ts.calibrated).length);

  let instructionText = $derived.by((): string => {
    if (phase === 'assigning') {
      if (tempScales.length === 0) return 'Connect the first scale';
      if (tempScales.length < scaleCount) return `Disconnect it, connect scale ${tempScales.length + 1}`;
      return `All ${scaleCount} scales assigned`;
    }
    if (phase === 'zeroing') return 'Zeroing scales…';
    if (phase === 'calibrating') {
      const uncal = tempScales.filter(ts => !ts.calibrated && ts.finalId === null);
      const anyConnected = uncal.some(ts => isConnected(ts));
      if (uncal.length > 0 && !anyConnected) return 'Reconnect a scale to continue';
      return `Place ${knownWeight}g on any scale`;
    }
    if (phase === 'done') return `All ${scaleCount} scales commissioned`;
    return '';
  });

  let stepPip1Class = $derived.by((): string => {
    if (phase === 'setup' || phase === 'assigning') return 'active';
    return 'done';
  });

  let stepPip2Class = $derived.by((): string => {
    if (phase === 'calibrating') return 'active';
    if (phase === 'done') return 'done';
    return '';
  });

  let beamRotation = $derived(isDetecting ? -3 : 0);

  // ── assignment detection effect ─────────────────────────────────────────

  $effect(() => {
    if (phase !== 'assigning') return;
    if (assignGuard) return;
    if (tempScales.length >= scaleCount) return;

    // Track scales as a reactive dependency
    const liveScale = scales.find(
      s => s.id === defaultId && Date.now() - s.lastSeenMs < 2000
    );

    if (!liveScale) return;

    // Require the scale to have been seen after the last assignment.
    // This ensures the user physically disconnected and reconnected a new scale
    // rather than the effect firing again on a stale lastSeenMs from the just-renamed unit.
    if (liveScale.lastSeenMs <= lastAssignedMs) return;

    // Guard: the next temp slot should not already exist
    const nextTempId = TEMP_BASE + tempScales.length;
    if (tempScales.some(ts => ts.tempId === nextTempId)) return;

    assignGuard = true;
    lastAssignedMs = Date.now();
    assignScale(defaultId, nextTempId).finally(() => {
      assignGuard = false;
    });
  });

  // ── actions ────────────────────────────────────────────────────────────

  async function startWizard(): Promise<void> {
    errMsg = '';
    if (!port) {
      errMsg = 'Not connected — connect to a COM port first';
      return;
    }
    try {
      await invoke('update_scale_ids', { ids: [defaultId] });
      phase = 'assigning';
    } catch (e: unknown) {
      errMsg = String(e);
    }
  }

  async function assignScale(oldAddr: number, newTempId: number): Promise<void> {
    try {
      await invoke('set_address', { oldAddr, newAddr: newTempId });
      const newEntry: TempScale = {
        tempId: newTempId,
        baseline: null,
        finalId: null,
        calibrated: false,
        detecting: false,
        detectStartMs: null,
      };
      tempScales = [...tempScales, newEntry];
      const allIds = [defaultId, ...tempScales.map(ts => ts.tempId)];
      await invoke('update_scale_ids', { ids: allIds });
    } catch (e: unknown) {
      errMsg = String(e);
    }
  }

  async function beginCalibration(): Promise<void> {
    nextFinalId = finalIdStart;
    phase = 'zeroing';
    errMsg = '';

    // Send cal_zero only to connected temp scales (each queues 7 commands internally)
    let sent = 0;
    for (let i = 0; i < tempScales.length; i++) {
      const live = scales.find(s => s.id === tempScales[i].tempId);
      if (!live || Date.now() - live.lastSeenMs >= LIVE_MS) continue;
      try {
        await invoke('send_cal_zero', { id: tempScales[i].tempId });
        sent++;
      } catch {
        // continue on error
      }
      if (i < tempScales.length - 1) await delay(100);
    }

    // Each cal_zero queues 7 serial commands (~80ms each) — wait for all to drain then settle
    await delay(sent * 600 + 2000);

    // Record baselines from current scale readings
    tempScales = tempScales.map(ts => {
      const live = scales.find(s => s.id === ts.tempId);
      return { ...ts, baseline: live ? live.rawValue : 0 };
    });

    phase = 'calibrating';
    startDetectInterval();
  }

  function startDetectInterval(): void {
    if (detectInterval !== null) clearInterval(detectInterval);
    detectInterval = setInterval(runDetection, 200);
  }

  function runDetection(): void {
    if (phase !== 'calibrating') return;

    // Skip if any scale is currently being processed (finalId set, not yet calibrated)
    const processing = tempScales.find(ts => ts.finalId !== null && !ts.calibrated);
    if (processing) return;

    const now = Date.now();
    let anyDetecting = false;

    for (let i = 0; i < tempScales.length; i++) {
      const ts = tempScales[i];
      if (ts.calibrated) continue;
      if (ts.finalId !== null) continue; // processing

      const live = scales.find(s => s.id === ts.tempId);
      if (!live || ts.baseline === null) continue;

      const delta = live.rawValue - ts.baseline;
      const detectThreshold = knownWeight * 0.5;

      if (delta > detectThreshold) {
        anyDetecting = true;
        if (ts.detectStartMs === null) {
          // Start timing detection
          tempScales = tempScales.map((t, idx) =>
            idx === i ? { ...t, detecting: true, detectStartMs: now } : t
          );
        } else if (now - ts.detectStartMs >= STABILIZE_MS) {
          // Stable long enough — calibrate this scale
          doCalibrate(ts, i);
          return; // Only one at a time
        }
        // else: still within stabilize window, keep waiting
      } else {
        // Delta dropped — clear detection state
        if (ts.detectStartMs !== null) {
          tempScales = tempScales.map((t, idx) =>
            idx === i ? { ...t, detecting: false, detectStartMs: null } : t
          );
        }
      }
    }

    isDetecting = anyDetecting;

    // Check if all calibrated
    if (tempScales.length > 0 && tempScales.every(ts => ts.calibrated)) {
      if (detectInterval !== null) {
        clearInterval(detectInterval);
        detectInterval = null;
      }
      phase = 'done';
    }
  }

  async function doCalibrate(ts: TempScale, idx: number): Promise<void> {
    const finalId = nextFinalId;
    nextFinalId = nextFinalId + 1;

    // Mark as processing immediately
    tempScales = tempScales.map((t, i) =>
      i === idx ? { ...t, finalId, detecting: false, detectStartMs: null } : t
    );
    isDetecting = false;

    try {
      await invoke('set_load', { id: ts.tempId, value: Math.round(knownWeight) });
      await delay(200);
      await invoke('set_address', { oldAddr: ts.tempId, newAddr: finalId });

      // Build remaining poll IDs: uncalibrated temps + newly assigned finalId
      const remaining = tempScales
        .filter(t => t.finalId === null)
        .map(t => t.tempId);
      await invoke('update_scale_ids', { ids: [...remaining, finalId] });

      // Mark as calibrated
      tempScales = tempScales.map((t, i) =>
        i === idx ? { ...t, calibrated: true } : t
      );
    } catch (e: unknown) {
      errMsg = String(e);
      // Clear processing state on error so it can retry
      tempScales = tempScales.map((t, i) =>
        i === idx ? { ...t, finalId: null } : t
      );
    }
  }

  function delay(ms: number): Promise<void> {
    return new Promise(resolve => setTimeout(resolve, ms));
  }

  // ── cleanup ────────────────────────────────────────────────────────────

  onDestroy(() => {
    if (detectInterval !== null) {
      clearInterval(detectInterval);
      detectInterval = null;
    }
  });

  // ── dot helpers ────────────────────────────────────────────────────────

  function isConnected(ts: TempScale): boolean {
    const live = scales.find(s => s.id === ts.tempId);
    return live !== undefined && Date.now() - live.lastSeenMs < LIVE_MS;
  }

  function dotClass(ts: TempScale): string {
    if (ts.calibrated) return 'sdot calibrated';
    if (ts.finalId !== null) return 'sdot processing';
    if (ts.detecting) return 'sdot detecting';
    if (!isConnected(ts)) return 'sdot offline';
    return 'sdot';
  }

  function dotLblClass(ts: TempScale): string {
    if (ts.calibrated) return 'dot-lbl calibrated';
    if (ts.detecting) return 'dot-lbl detecting';
    if (!isConnected(ts)) return 'dot-lbl offline';
    return 'dot-lbl';
  }

  function dotStatusText(ts: TempScale): string {
    if (ts.calibrated) return 'cal ✓';
    if (ts.finalId !== null) return 'cal…';
    if (ts.detecting) return 'detecting…';
    if (!isConnected(ts)) return 'offline';
    return 'waiting';
  }

  function dotIdText(ts: TempScale): string {
    return ts.finalId !== null ? String(ts.finalId) : `tmp${ts.tempId}`;
  }

  function assignDotClass(idx: number): string {
    return idx < tempScales.length ? 'sdot calibrated' : 'sdot';
  }

  function assignLblClass(idx: number): string {
    return idx < tempScales.length ? 'dot-lbl calibrated' : 'dot-lbl';
  }
</script>

<!-- ── Full-screen overlay ─────────────────────────────────────────────── -->
<div class="wizard-overlay">
  <div class="vignette"></div>

  <!-- ═══ SETUP PHASE: centered card ═══ -->
  {#if phase === 'setup'}
    <div class="setup-card">
      <div class="setup-title">Commission Scales</div>
      <div class="setup-subtitle">Configure and assign all scales before calibrating.</div>

      <div class="setup-form">

        <!-- Final ID range -->
        <div class="setup-group">
          <div class="setup-label" role="group" aria-label="Final ID range">Final ID range</div>
          <div class="range-row">
            <div class="range-col">
              <span class="range-sub-label">From</span>
              <select class="cal-select" bind:value={fromPreset}>
                {#each FROM_PRESETS as v}
                  <option value={v}>{v}</option>
                {/each}
                <option value="custom">Custom…</option>
              </select>
              {#if fromPreset === 'custom'}
                <input class="cal-input range-custom" type="number" min="1" max="199"
                  bind:value={fromCustom} placeholder="1" />
              {/if}
            </div>

            <span class="range-dash">—</span>

            <div class="range-col">
              <span class="range-sub-label">To</span>
              <select class="cal-select" bind:value={toPreset}>
                {#each TO_PRESETS as v}
                  <option value={v}>{v}</option>
                {/each}
                <option value="custom">Custom…</option>
              </select>
              {#if toPreset === 'custom'}
                <input class="cal-input range-custom" type="number" min="1" max="199"
                  bind:value={toCustom} placeholder="10" />
              {/if}
            </div>
          </div>

          {#if rangeValid}
            <div class="range-badge">
              <span class="range-count">{scaleCount}</span>
              scale{scaleCount === 1 ? '' : 's'} &nbsp;·&nbsp;
              IDs {finalIdStart}–{finalIdEnd}
            </div>
          {:else}
            <div class="range-badge range-badge--error">
              {finalIdStart > finalIdEnd ? '"From" must be less than "To"' : 'IDs must be between 1 and 199'}
            </div>
          {/if}
        </div>

        <div class="setup-group">
          <label class="setup-label" for="wiz-weight">Calibration weight (grams)</label>
          <input
            id="wiz-weight"
            class="cal-input"
            type="number"
            min="1"
            step="1"
            bind:value={knownWeight}
          />
        </div>

        <div class="setup-group">
          <label class="setup-label" for="wiz-id">Factory default ID</label>
          <input
            id="wiz-id"
            class="cal-input"
            type="number"
            min="0"
            max="199"
            bind:value={defaultId}
          />
        </div>
      </div>

      {#if errMsg}
        <div class="setup-error">{errMsg}</div>
      {/if}

      <button class="start-btn" onclick={startWizard} disabled={!rangeValid}>Start &#8594;</button>
      <button class="setup-abort" onclick={onClose}>Cancel</button>
    </div>

  {:else}
    <!-- ═══ RITUAL PHASES: assigning / zeroing / calibrating / done ═══ -->

    <!-- Step indicator -->
    <div class="step-indicator">
      <div class="step-pips">
        <div class="step-pip {stepPip1Class}"></div>
        <div class="step-pip {stepPip2Class}"></div>
      </div>
      <span class="step-sep">&middot;</span>
      {#if phase === 'assigning' || phase === 'zeroing'}
        Step 1 of 2 &mdash; Assignment
      {:else if phase === 'calibrating'}
        Step 2 of 2 &mdash; Calibration
      {:else}
        Complete
      {/if}
    </div>

    <!-- Center stack -->
    <div class="center-stack">

      <!-- ── Icon area ── -->
      {#if phase === 'done'}
        <!-- Big emerald checkmark -->
        <div class="done-check">&#10003;</div>

      {:else if phase === 'assigning' || phase === 'zeroing'}
        <!-- Plug / socket SVG -->
        <div class="scale-area">
          <svg class="scale-svg" width="210" height="168" viewBox="0 0 210 168" fill="none" xmlns="http://www.w3.org/2000/svg">
            <!-- Plug body -->
            <rect x="80" y="60" width="50" height="35" rx="6"
              fill="#18181C" stroke="#3F3F46" stroke-width="1.5"/>
            <!-- Prongs -->
            <line x1="93" y1="60" x2="93" y2="47"
              stroke="#3F3F46" stroke-width="2.5" stroke-linecap="round"/>
            <line x1="117" y1="60" x2="117" y2="47"
              stroke="#3F3F46" stroke-width="2.5" stroke-linecap="round"/>
            <!-- Cable -->
            <line x1="105" y1="95" x2="105" y2="118"
              stroke="#3F3F46" stroke-width="2" stroke-linecap="round"/>
            <!-- Socket body -->
            <rect x="72" y="110" width="66" height="45" rx="8"
              fill="#111115" stroke="#3F3F46" stroke-width="1.5"/>
            <!-- Socket holes -->
            <rect x="87" y="120" width="8" height="14" rx="2"
              fill="#09090B" stroke="#3F3F46" stroke-width="1"/>
            <rect x="115" y="120" width="8" height="14" rx="2"
              fill="#09090B" stroke="#3F3F46" stroke-width="1"/>
            <!-- Base line -->
            <line x1="78" y1="163" x2="132" y2="163"
              stroke="#3F3F46" stroke-width="1.5" stroke-linecap="round"/>
          </svg>
        </div>

      {:else if phase === 'calibrating'}
        <!-- Balance scale SVG -->
        <div class="scale-area">
          {#if isDetecting}
            <div class="scale-glow"></div>
          {/if}

          <svg class="scale-svg" width="210" height="168" viewBox="0 0 210 168" fill="none" xmlns="http://www.w3.org/2000/svg">
            <defs>
              <filter id="wiz-af" x="-50%" y="-50%" width="200%" height="200%">
                <feGaussianBlur stdDeviation="3" result="b"/>
                <feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge>
              </filter>
            </defs>

            <!-- Beam group — tilts on detection -->
            <g
              style="transform-origin: 105px 64px; transform: rotate({beamRotation}deg); transition: transform 0.8s ease;"
            >
              <line x1="32" y1="60" x2="178" y2="60"
                stroke="#3F3F46" stroke-width="2" stroke-linecap="round"/>
              <line x1="32" y1="55" x2="32" y2="68"
                stroke="#3F3F46" stroke-width="1.5" stroke-linecap="round"/>
              <line x1="178" y1="55" x2="178" y2="68"
                stroke="#3F3F46" stroke-width="1.5" stroke-linecap="round"/>

              {#if isDetecting}
                <rect x="18" y="43" width="30" height="15" rx="2"
                  fill="rgba(251,191,36,0.11)" stroke="rgba(251,191,36,0.5)" stroke-width="1.5"
                  filter="url(#wiz-af)"/>
                <text x="33" y="54" text-anchor="middle"
                  fill="rgba(251,191,36,0.75)" font-size="6.5" font-family="JetBrains Mono" font-weight="600"
                >{knownWeight}g</text>
              {/if}
            </g>

            <!-- Pivot -->
            <circle cx="105" cy="64" r="4"
              fill="#27272A" stroke="#3F3F46" stroke-width="1.5"/>
            <!-- Stem -->
            <line x1="105" y1="64" x2="105" y2="122"
              stroke="#3F3F46" stroke-width="2" stroke-linecap="round"/>
            <!-- Base struts -->
            <line x1="105" y1="122" x2="72" y2="138"
              stroke="#3F3F46" stroke-width="1.5" stroke-linecap="round"/>
            <line x1="105" y1="122" x2="138" y2="138"
              stroke="#3F3F46" stroke-width="1.5" stroke-linecap="round"/>
            <!-- Base horizontal -->
            <line x1="58" y1="138" x2="152" y2="138"
              stroke="#3F3F46" stroke-width="1.5" stroke-linecap="round"/>
            <!-- Feet -->
            <line x1="58"  y1="135" x2="58"  y2="142"
              stroke="#3F3F46" stroke-width="1.5" stroke-linecap="round"/>
            <line x1="152" y1="135" x2="152" y2="142"
              stroke="#3F3F46" stroke-width="1.5" stroke-linecap="round"/>
            <!-- Floor shadow -->
            <line x1="72" y1="148" x2="138" y2="148"
              stroke="rgba(251,191,36,0.12)" stroke-width="1"/>
          </svg>
        </div>
      {/if}

      <!-- Instruction text -->
      <div class="instruction">{instructionText}</div>

      <!-- ── Dots row ── -->
      {#if phase === 'assigning' || phase === 'zeroing'}
        <div class="dots-row">
          {#each { length: scaleCount } as _, idx}
            <div class="dot-item">
              <div class="{assignDotClass(idx)}"></div>
              <div class="{assignLblClass(idx)}">
                {idx < tempScales.length ? `tmp${TEMP_BASE + idx}` : '—'}<br>
                {idx < tempScales.length ? 'assigned' : 'waiting'}
              </div>
            </div>
          {/each}
        </div>

      {:else if phase === 'calibrating' || phase === 'done'}
        <div class="dots-row">
          {#each tempScales as ts, idx (ts.tempId)}
            <div class="dot-item">
              <div class="{dotClass(ts)}"></div>
              <div class="{dotLblClass(ts)}">
                {dotIdText(ts)}<br>{dotStatusText(ts)}
              </div>
            </div>
          {/each}
        </div>

        {#if phase === 'calibrating'}
          <div class="scan-caption">
            {#if isDetecting}
              <span class="hi">{tempScales.find(ts => ts.detecting)?.tempId ?? ''}</span>
              &mdash; weight detected, setting load&hellip;
            {:else}
              Waiting for weight placement&hellip;
            {/if}
          </div>
        {/if}
      {/if}

      <!-- Begin Calibration button -->
      {#if phase === 'assigning' && tempScales.length >= scaleCount}
        <button class="begin-btn" onclick={beginCalibration}>Begin Calibration &#8594;</button>
      {/if}

      <!-- Done: Close button -->
      {#if phase === 'done'}
        <button class="begin-btn" onclick={onClose}>Close</button>
      {/if}

    </div>

    <!-- Error banner -->
    {#if errMsg}
      <div class="err-banner">{errMsg}</div>
    {/if}

    <!-- Progress bar -->
    <div class="progress-bar-wrap">
      <div class="progress-track">
        <div class="progress-fill" style="width: {progressPct}%;"></div>
      </div>
    </div>

    <!-- Bottom corners -->
    <div class="corner-bl">{scaleCount} scales total</div>
    <div class="corner-br">
      <span class="n">{calibratedCount}</span> / {scaleCount} calibrated
    </div>

    <!-- Abort -->
    <button class="abort-link" onclick={onClose}>Abort</button>
  {/if}
</div>

<style>
  /* ── overlay ─────────────────────────────────────────────────────── */
  .wizard-overlay {
    position: fixed;
    inset: 0;
    z-index: 100;
    background: #09090B;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    overflow: hidden;
    font-family: 'Plus Jakarta Sans', sans-serif;
  }

  .vignette {
    position: fixed;
    inset: 0;
    background: radial-gradient(ellipse 85% 85% at 50% 50%, transparent 35%, rgba(0,0,0,0.55) 100%);
    pointer-events: none;
    z-index: 0;
  }

  /* ── step indicator ─────────────────────────────────────────────── */
  .step-indicator {
    position: fixed;
    top: 30px;
    left: 50%;
    transform: translateX(-50%);
    display: flex;
    align-items: center;
    gap: 10px;
    font-size: 10px;
    font-weight: 700;
    letter-spacing: 0.18em;
    text-transform: uppercase;
    color: #71717A;
    z-index: 10;
    white-space: nowrap;
  }

  .step-pips {
    display: flex;
    gap: 5px;
    align-items: center;
  }

  .step-pip {
    width: 22px;
    height: 2px;
    border-radius: 1px;
    background: #3F3F46;
  }

  .step-pip.done   { background: rgba(52,211,153,0.45); }
  .step-pip.active { background: #818CF8; }

  .step-sep { color: #3F3F46; margin: 0 2px; }

  /* ── center stack ───────────────────────────────────────────────── */
  .center-stack {
    position: relative;
    z-index: 5;
    display: flex;
    flex-direction: column;
    align-items: center;
    text-align: center;
    width: 100%;
    max-width: 560px;
    padding: 0 20px;
  }

  /* ── scale area ─────────────────────────────────────────────────── */
  .scale-area {
    position: relative;
    width: 210px;
    height: 168px;
    margin-bottom: 32px;
    display: flex;
    align-items: center;
    justify-content: center;
  }

  .scale-glow {
    position: absolute;
    bottom: 18px;
    left: 50%;
    transform: translateX(-50%);
    width: 130px;
    height: 22px;
    background: radial-gradient(ellipse 100% 100%, rgba(251,191,36,0.6) 0%, transparent 70%);
    filter: blur(10px);
    animation: glow-breathe 1.5s ease-in-out infinite;
    pointer-events: none;
  }

  @keyframes glow-breathe {
    0%, 100% { opacity: 0.65; width: 120px; }
    50%       { opacity: 1.0;  width: 145px; }
  }

  .scale-svg {
    position: relative;
    z-index: 1;
    overflow: visible;
  }

  /* ── done checkmark ─────────────────────────────────────────────── */
  .done-check {
    font-size: 72px;
    color: #34D399;
    margin-bottom: 24px;
    text-shadow: 0 0 40px rgba(52,211,153,0.5);
    line-height: 1;
  }

  /* ── instruction ────────────────────────────────────────────────── */
  .instruction {
    font-size: 28px;
    font-weight: 700;
    color: #E4E4E7;
    letter-spacing: -0.015em;
    line-height: 1.2;
    margin-bottom: 42px;
  }

  /* ── dots row ───────────────────────────────────────────────────── */
  .dots-row {
    display: flex;
    align-items: flex-start;
    gap: 20px;
    margin-bottom: 10px;
    flex-wrap: wrap;
    justify-content: center;
  }

  .dot-item {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 8px;
  }

  .sdot {
    width: 10px;
    height: 10px;
    border-radius: 50%;
    background: #3F3F46;
    transition: background 0.3s, box-shadow 0.3s;
  }

  .sdot.calibrated {
    background: #34D399;
    box-shadow: 0 0 7px rgba(52,211,153,0.5);
  }

  .sdot.detecting {
    background: #FBBF24;
    box-shadow: 0 0 12px rgba(251,191,36,0.65);
    animation: detect-pulse 1.1s ease-in-out infinite;
  }

  .sdot.processing {
    background: #818CF8;
    box-shadow: 0 0 12px rgba(129,140,248,0.65);
    animation: process-pulse 1.2s ease-in-out infinite;
  }

  .sdot.offline {
    background: #3F3F46;
    opacity: 0.4;
  }

  @keyframes detect-pulse {
    0%, 100% {
      transform: scale(1);
      box-shadow: 0 0 10px rgba(251,191,36,0.55);
    }
    50% {
      transform: scale(1.3);
      box-shadow: 0 0 22px rgba(251,191,36,0.85), 0 0 40px rgba(251,191,36,0.2);
    }
  }

  @keyframes process-pulse {
    0%, 100% { opacity: 1; }
    50%       { opacity: 0.5; }
  }

  .dot-lbl {
    font-family: 'JetBrains Mono', monospace;
    font-size: 9px;
    color: #71717A;
    text-align: center;
    line-height: 1.4;
  }

  .dot-lbl.detecting  { color: #FBBF24; font-weight: 600; }
  .dot-lbl.calibrated { color: rgba(52,211,153,0.55); }
  .dot-lbl.offline    { color: #52525B; opacity: 0.6; }

  /* ── scan caption ───────────────────────────────────────────────── */
  .scan-caption {
    font-family: 'JetBrains Mono', monospace;
    font-size: 11px;
    color: #71717A;
    letter-spacing: 0.04em;
    margin-top: 2px;
  }

  .scan-caption .hi { color: #FBBF24; font-weight: 600; }

  /* ── begin / close button ───────────────────────────────────────── */
  .begin-btn {
    margin-top: 32px;
    padding: 12px 28px;
    border-radius: 8px;
    border: none;
    background: #818CF8;
    color: #fff;
    font-family: 'Plus Jakarta Sans', sans-serif;
    font-size: 14px;
    font-weight: 700;
    cursor: pointer;
    transition: opacity 0.15s, transform 0.1s;
  }

  .begin-btn:hover  { opacity: 0.85; transform: translateY(-1px); }
  .begin-btn:active { transform: translateY(0); }

  /* ── error banner ───────────────────────────────────────────────── */
  .err-banner {
    position: fixed;
    bottom: 36px;
    left: 50%;
    transform: translateX(-50%);
    background: rgba(251,113,133,0.12);
    border: 1px solid rgba(251,113,133,0.4);
    border-radius: 8px;
    color: #FB7185;
    font-size: 12px;
    padding: 8px 16px;
    z-index: 15;
    white-space: nowrap;
    max-width: 480px;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  /* ── progress bar ───────────────────────────────────────────────── */
  .progress-bar-wrap {
    position: fixed;
    bottom: 0;
    left: 0;
    right: 0;
    z-index: 10;
  }

  .progress-track {
    width: 100%;
    height: 2px;
    background: #27272A;
    overflow: hidden;
  }

  .progress-fill {
    height: 100%;
    background: #818CF8;
    transition: width 0.6s ease;
  }

  /* ── bottom corners ─────────────────────────────────────────────── */
  .corner-bl {
    position: fixed;
    bottom: 12px;
    left: 22px;
    font-size: 10px;
    color: #71717A;
    z-index: 10;
    font-family: 'JetBrains Mono', monospace;
    opacity: 0.7;
  }

  .corner-br {
    position: fixed;
    bottom: 12px;
    right: 22px;
    font-size: 10px;
    color: #71717A;
    z-index: 10;
    font-family: 'JetBrains Mono', monospace;
    opacity: 0.7;
  }

  .corner-br .n { color: #E4E4E7; font-weight: 600; }

  /* ── abort link ─────────────────────────────────────────────────── */
  .abort-link {
    position: fixed;
    bottom: 11px;
    left: 50%;
    transform: translateX(-50%);
    font-size: 11px;
    color: #71717A;
    z-index: 10;
    cursor: pointer;
    background: none;
    border: none;
    font-family: 'Plus Jakarta Sans', sans-serif;
    opacity: 0.45;
    transition: opacity 0.15s, color 0.15s;
    letter-spacing: 0.02em;
    padding: 0;
  }

  .abort-link:hover { opacity: 1; color: #FB7185; }

  /* ── setup card ─────────────────────────────────────────────────── */
  .setup-card {
    position: relative;
    z-index: 5;
    background: #111115;
    border: 1px solid #27272A;
    border-radius: 12px;
    padding: 40px;
    max-width: 420px;
    width: 100%;
    display: flex;
    flex-direction: column;
    align-items: stretch;
  }

  .setup-title {
    font-size: 20px;
    font-weight: 700;
    color: #E4E4E7;
    letter-spacing: -0.015em;
    margin-bottom: 6px;
  }

  .setup-subtitle {
    font-size: 13px;
    color: #71717A;
    margin-bottom: 28px;
    line-height: 1.5;
  }

  .setup-form {
    display: flex;
    flex-direction: column;
    gap: 16px;
    margin-bottom: 24px;
  }

  .setup-group {
    display: flex;
    flex-direction: column;
    gap: 5px;
  }

  .setup-label {
    font-size: 11px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: #71717A;
  }

  .cal-input {
    background: #18181C;
    border: 1px solid #27272A;
    border-radius: 8px;
    color: #E4E4E7;
    font-family: 'JetBrains Mono', monospace;
    font-size: 13px;
    padding: 8px 10px;
    outline: none;
    transition: border-color 0.15s;
    width: 100%;
  }

  .cal-input:focus { border-color: #818CF8; }

  .setup-error {
    background: rgba(251,113,133,0.12);
    border: 1px solid rgba(251,113,133,0.4);
    border-radius: 8px;
    color: #FB7185;
    font-size: 12px;
    padding: 8px 12px;
    margin-bottom: 16px;
  }

  .start-btn {
    padding: 12px;
    border-radius: 8px;
    border: none;
    background: #818CF8;
    color: #fff;
    font-family: 'Plus Jakarta Sans', sans-serif;
    font-size: 14px;
    font-weight: 700;
    cursor: pointer;
    transition: opacity 0.15s, transform 0.1s;
    margin-bottom: 12px;
  }

  .start-btn:hover  { opacity: 0.85; transform: translateY(-1px); }
  .start-btn:active { transform: translateY(0); }

  .setup-abort {
    background: none;
    border: none;
    color: #71717A;
    font-family: 'Plus Jakarta Sans', sans-serif;
    font-size: 12px;
    cursor: pointer;
    opacity: 0.6;
    transition: opacity 0.15s, color 0.15s;
    padding: 4px;
    align-self: center;
  }

  .setup-abort:hover { opacity: 1; color: #FB7185; }

  /* ── range picker ───────────────────────────────────────────────── */
  .range-row {
    display: flex;
    align-items: flex-start;
    gap: 10px;
  }

  .range-col {
    display: flex;
    flex-direction: column;
    gap: 4px;
    flex: 1;
  }

  .range-sub-label {
    font-size: 10px;
    color: #52525B;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    font-weight: 600;
  }

  .range-dash {
    align-self: center;
    margin-top: 18px;
    color: #3F3F46;
    font-size: 14px;
  }

  .cal-select {
    background: #18181C;
    border: 1px solid #27272A;
    border-radius: 8px;
    color: #E4E4E7;
    font-family: 'JetBrains Mono', monospace;
    font-size: 13px;
    padding: 8px 10px;
    outline: none;
    transition: border-color 0.15s;
    width: 100%;
    cursor: pointer;
    appearance: none;
    background-image: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='10' height='6' fill='none'%3E%3Cpath d='M1 1l4 4 4-4' stroke='%2371717A' stroke-width='1.5' stroke-linecap='round' stroke-linejoin='round'/%3E%3C/svg%3E");
    background-repeat: no-repeat;
    background-position: right 10px center;
    padding-right: 28px;
  }

  .cal-select:focus { border-color: #818CF8; }

  .cal-select option {
    background: #18181C;
    color: #E4E4E7;
  }

  .range-custom {
    margin-top: 2px;
  }

  .range-badge {
    margin-top: 8px;
    display: inline-flex;
    align-items: center;
    gap: 4px;
    background: rgba(129,140,248,0.08);
    border: 1px solid rgba(129,140,248,0.2);
    border-radius: 6px;
    padding: 5px 10px;
    font-size: 11px;
    color: #A1A1AA;
    font-family: 'JetBrains Mono', monospace;
  }

  .range-badge--error {
    background: rgba(251,113,133,0.08);
    border-color: rgba(251,113,133,0.25);
    color: #FB7185;
  }

  .range-count {
    color: #818CF8;
    font-weight: 700;
  }

  .start-btn:disabled {
    opacity: 0.35;
    cursor: not-allowed;
    transform: none;
  }
</style>
