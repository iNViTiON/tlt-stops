<script lang="ts">
  import { onMount, tick } from 'svelte';
  import { currentTime } from './lib/stores';
  import { getIcon } from './lib/icons';
  import { back, go } from './lib/nav';
  import { calculateNextUpdateDelay } from './lib/polling';
  import type { TripResponse, TripStop, TripStopKind } from './lib/types';

  const params = new URLSearchParams(window.location.search);

  type Row = { stop: TripStop; kind: TripStopKind; time: number; delay: number | null };

  let trip = $state<TripResponse | null>(null);
  let error = $state('');

  // Carried across polls so the end of the trip and feed glitches don't flicker:
  // once a stop is passed it stays passed, and when SIRI runs out of rows near
  // the terminus the last known delay keeps being applied to the timetable.
  let maxPassed = -1;
  let lastDelay: number | null = null;
  let seenRunning = $state(false);
  let rows = $state<Row[]>([]);

  const timeFormat = new Intl.DateTimeFormat('en-GB', {
    hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false
  });

  function merge(data: TripResponse): Row[] {
    if (data.phase === 'running') seenRunning = true;
    data.stops.forEach((stop, index) => {
      if (stop.kind === 'passed') maxPassed = Math.max(maxPassed, index);
      if (stop.kind === 'live' && stop.delay !== null) lastDelay = stop.delay;
    });
    return data.stops.map((stop, index): Row => {
      if (index <= maxPassed) return { stop, kind: 'passed', time: stop.timetable, delay: null };
      if (data.phase === 'beyondFeed' && lastDelay !== null) {
        return { stop, kind: 'est', time: stop.timetable + lastDelay * 1000, delay: lastDelay };
      }
      return { stop, kind: stop.kind, time: stop.time, delay: stop.delay };
    });
  }

  // A stop with no live row is passed once its estimate is a minute old, but
  // only after the trip was seen running: before that the timetable can't tell.
  const view = $derived(
    rows.map((row): Row =>
      seenRunning && row.kind === 'est' && row.time + 60_000 < $currentTime
        ? { ...row, kind: 'passed', delay: null }
        : row
    )
  );
  const finished = $derived(view.length > 0 && view[view.length - 1].time + 120_000 < $currentTime);

  // Opens the stop on the browse page, which keys on type, route, direction
  // (the variant name) and stop id.
  function browseHref(stop: TripStop): string {
    const query = new URLSearchParams({
      type: trip!.type,
      route: trip!.route,
      direction: trip!.name,
      stop: stop.id
    });
    return `/browse?${query}`;
  }

  function openStop(event: MouseEvent, href: string) {
    if (event.button || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    go(href);
  }

  function countdown(time: number, now: number): string {
    const diff = Math.floor((time - now) / 1000);
    if (diff <= 0) return 'Now';
    return `${Math.floor(diff / 60)}:${(diff % 60).toString().padStart(2, '0')}`;
  }

  function formatDelay(seconds: number): string {
    const abs = Math.abs(seconds);
    return `${seconds < 0 ? '−' : '+'}${Math.floor(abs / 60)}:${(abs % 60).toString().padStart(2, '0')}`;
  }

  let timer: ReturnType<typeof setTimeout> | undefined;
  let scrolled = false;

  async function load() {
    let nextDelay = 30_000;
    try {
      const response = await fetch(`/api/trip?${params}`);
      if (response.status === 404) {
        error = 'Trip not found.';
        return;
      }
      if (!response.ok) throw new Error(String(response.status));
      const data: TripResponse = await response.json();
      if (!params.has('dir')) {
        // pin the variant so later polls can't flip to another one
        params.set('dir', data.dir);
        history.replaceState(history.state, '', `/trip?${params}`);
      }
      trip = data;
      rows = merge(data);
      error = '';
      const upcoming = rows.find(row => row.kind !== 'passed');
      nextDelay = calculateNextUpdateDelay(
        upcoming ? Math.floor((upcoming.time - Date.now()) / 60000) : 60
      );
      if (!scrolled) {
        scrolled = true;
        tick().then(() => document.querySelector('.tapped')?.scrollIntoView({ block: 'center' }));
      }
    } catch {
      error = 'Could not load the trip. Retrying…';
    }
    if (!finished) timer = setTimeout(load, nextDelay);
  }

  onMount(() => {
    load();
    return () => clearTimeout(timer);
  });
</script>

<div class="trip">
  <div class="trip-header">
    <button onclick={back}>←</button>
    {#if trip}
      <h3>{getIcon(trip.type)} {trip.route} · {trip.name}</h3>
    {/if}
  </div>

  {#if error}
    <p>{error}</p>
  {/if}
  {#if !trip && !error}
    <p>Loading...</p>
  {/if}
  {#if finished}
    <p>Trip finished.</p>
  {/if}

  {#if trip}
    <div class="stops">
      {#each view as row, index}
        {@const href = browseHref(row.stop)}
        <div
          class="stop-row"
          class:passed={row.kind === 'passed'}
          class:tapped={index === trip.stopIndex}
        >
          <span class="mark">{row.kind === 'live' ? '📡' : row.kind === 'passed' ? '✓' : row.delay === null ? '📅' : '📋'}</span>
          <a class="name" {href} onclick={(event) => openStop(event, href)}>{row.stop.name}</a>
          {#if row.kind !== 'passed'}
            <span class="when">
              {countdown(row.time, $currentTime)}<br>{#if row.kind === 'est'}~{timeFormat.format(row.time)}{#if row.delay !== null}<sup>ᵉ</sup>{/if}{:else}{timeFormat.format(row.time)}{/if}
            </span>
          {/if}
          <span class="delay">
            {#if row.delay !== null}{formatDelay(row.delay)}{/if}
          </span>
        </div>
      {/each}
    </div>

    <div class="legend">
      <span>📡 live prediction</span>
      <span>📅 ~12:34:56 timetable only, no live data yet</span>
      <span>📋 ~12:34:56<sup>ᵉ</sup> timetable + last known delay</span>
      <span>✓ passed</span>
    </div>
  {/if}
</div>

<style>
  .trip {
    padding: 1rem;
    padding-bottom: 13rem; /* space for the legend and nav */
  }

  .trip-header {
    display: flex;
    align-items: center;
    gap: 0.75rem;
  }

  .trip-header h3 {
    margin: 0;
  }

  .stop-row {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    padding: 0.4rem 0;
    border-bottom: 1px solid var(--border-color);
  }

  .stop-row.passed {
    opacity: 0.5;
  }

  .stop-row.tapped .name {
    font-weight: bold;
  }

  .mark {
    width: 1.5rem;
    text-align: center;
  }

  .name {
    flex: 1;
    color: inherit;
    text-decoration: none;
  }

  .when, .delay {
    font-family: monospace;
    text-align: right;
  }

  .when {
    min-width: 5.5rem;
  }

  .delay {
    min-width: 3.5rem;
  }

  .legend {
    position: fixed;
    left: 0;
    right: 0;
    /* Nav is 5.5rem plus a border and emoji line-height slack; sized in rem so
       both scale together. */
    bottom: 6rem;
    display: flex;
    flex-wrap: wrap;
    gap: 0.25rem 1rem;
    padding: 0.5rem 1rem;
    font-size: 0.85rem;
    background: var(--card-bg);
    border-top: 1px solid var(--border-color);
  }
</style>
