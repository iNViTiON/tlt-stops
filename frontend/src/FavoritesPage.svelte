<script lang="ts">
  import { onMount } from 'svelte';
  import { currentTime } from './lib/stores';
  import type { StopArrival, FavoriteStop, RawStopArrival } from './lib/types';
  import { isHiddenRoute, toggleHidden, visibleLines } from './lib/hiddenRoutes';
  import { browseUrl, lookupLines, type LineRef, type LineReverse } from './lib/reverse';
  import StopCard from './StopCard.svelte';

  let { navigate }: { navigate: (path: string) => void } = $props();

  let stops = $state<StopArrival[]>([]);
  let loading = $state(false);
  let hiddenRoutes = $state(loadHiddenRoutes());
  let nextUpdateTimes = $state<{[stopId: string]: number}>({});
  let notices = $state<{[stopId: string]: string}>({});
  let answers = $state<{[stopId: string]: LineReverse[] | 'failed'}>({});

  const API_BASE = '/api';

  function calculateNextUpdateDelay(firstArrivalMinutes: number): number {
    if (firstArrivalMinutes > 10) return 60_000;
    if (firstArrivalMinutes >= 5) return 30_000;
    if (firstArrivalMinutes >= 3) return 15_000;
    if (firstArrivalMinutes >= 2) return 10_000;
    return 5_000;
  }

  function getFirstArrivalTime(stop: StopArrival, stopId: string): number {
    const hidden = hiddenRoutes[stopId] || [];
    let minTime: number = Number.MAX_SAFE_INTEGER;
    for (const [type, routes] of Object.entries(stop.arrivals)) {
      for (const [route, arrivals] of Object.entries(routes)) {
        if (isHiddenRoute(hidden, type, route)) continue;
        for (const arrival of arrivals) {
          minTime = Math.min(minTime, arrival.time);
        }
      }
    }
    return minTime;
  }

  function loadFavorites(): FavoriteStop[] {
    const stored = localStorage.getItem('favoriteStops');
    return stored ? JSON.parse(stored) : [];
  }

  function loadHiddenRoutes(): { [stopId: string]: string[] } {
    const stored = localStorage.getItem('hiddenRoutes');
    return stored ? JSON.parse(stored) : {};
  }

  async function fetchArrivals(favorites: FavoriteStop[]): Promise<StopArrival[]> {
    if (favorites.length === 0) return [];

    const chunks: FavoriteStop[][] = [];
    for (let i = 0; i < favorites.length; i += 5) {
      chunks.push(favorites.slice(i, i + 5));
    }

    const results: StopArrival[] = [];
    const now = Date.now();
    for (const chunk of chunks) {
      const ids = chunk.map(f => f.id);
      const response = await fetch(`${API_BASE}/arrivals?stops=${ids.join(',')}`);
      if (response.ok) {
        const data: { stops: (RawStopArrival | null)[] } = await response.json();
        for (let i = 0; i < data.stops.length; i++) {
          const rawStop = data.stops[i];
          if (rawStop && rawStop.arrivals) {
            // API sends epoch milliseconds — usable as-is, no parsing pass.
            const stopData: StopArrival = {
              id: chunk[i].id,
              name: chunk[i].name,
              arrivals: rawStop.arrivals
            };
            results.push(stopData);
            
            // Calculate next update time based on first visible arrival
            const firstArrival = getFirstArrivalTime(stopData, chunk[i].id);
            if (firstArrival !== null) {
              const minutesUntilArrival = Math.floor((firstArrival - now) / 60000);
              const delay = calculateNextUpdateDelay(minutesUntilArrival);
              nextUpdateTimes[chunk[i].id] = now + delay;
            } else {
              // No arrivals, check again in 60 seconds
              nextUpdateTimes[chunk[i].id] = now + 60000;
            }
          }
        }
      }
    }
    return results;
  }

  async function refreshData(isInitial = false) {
    if (isInitial) {
      loading = true;
      const favorites = loadFavorites();
      stops = await fetchArrivals(favorites);
      loading = false;
    } else {
      // Smart update: only fetch stops that need updating
      const favorites = loadFavorites();
      const now = Date.now();
      const stopsToUpdate = favorites.filter(f => !nextUpdateTimes[f.id] || nextUpdateTimes[f.id] <= now);
      
      if (stopsToUpdate.length > 0) {
        const updatedStops = await fetchArrivals(stopsToUpdate);
        
        // Merge updated stops with existing ones
        const stopMap = new Map(stops.map(s => [s.id, s]));
        updatedStops.forEach(s => stopMap.set(s.id, s));
        stops = Array.from(stopMap.values());
      }
    }
  }

  onMount(() => {
    refreshData(true);
    const interval = setInterval(() => refreshData(false), 5000); // Check every 5 seconds
    return () => clearInterval(interval);
  });

  function removeFavorite(stopId: string) {
    const favorites = loadFavorites().filter(f => f.id !== stopId);
    localStorage.setItem('favoriteStops', JSON.stringify(favorites));
    // Remove any hidden routes saved for this stop
    const hidden = loadHiddenRoutes();
    if (hidden[stopId]) {
      delete hidden[stopId];
      localStorage.setItem('hiddenRoutes', JSON.stringify(hidden));
      hiddenRoutes = hidden;
    }
    // Remove from displayed stops and next update map
    stops = stops.filter(s => s.id !== stopId);
    if (nextUpdateTimes[stopId]) {
      delete nextUpdateTimes[stopId];
    }
  }

  function notify(stopId: string, text: string) {
    notices[stopId] = text;
    setTimeout(() => {
      if (notices[stopId] === text) notices[stopId] = '';
    }, 3000);
  }

  async function openLine(stopId: string, line: LineRef) {
    try {
      const [answer] = await lookupLines(stopId, [line]);
      // The rider may have left this page while we were asking.
      if (window.location.pathname !== '/') return;
      if (answer.direction) navigate(browseUrl(line, answer.direction, stopId));
      else notify(stopId, "Can't find this line's route");
    } catch {
      notify(stopId, "Couldn't open this line, try again");
    }
  }

  // Runs after arrivals render. Repeats cost nothing, answers are cached.
  $effect(() => {
    for (const { id, arrivals } of stops) {
      const lines = visibleLines(arrivals, hiddenRoutes[id] || []);
      if (lines.length === 0) continue;
      lookupLines(id, lines).then(
        value => { answers[id] = value; },
        () => { answers[id] = 'failed'; }
      );
    }
  });

  /** Where the card's reverse button leads, or why it leads nowhere. */
  function reverseTarget(stop: StopArrival): { url: string } | { blocked: string } {
    const lines = visibleLines(stop.arrivals, hiddenRoutes[stop.id] || []);
    if (lines.length === 0) return { blocked: "No arrivals shown, so there's no line to reverse" };
    const known = answers[stop.id];
    if (known === 'failed') return { blocked: "Couldn't check for a reverse stop" };
    // Top to bottom: a line still unanswered holds back the ones below it.
    for (const line of lines) {
      const answer = known?.find(a => a.type === line.type && a.route === line.route);
      if (!answer) return { blocked: 'Still looking for a reverse stop' };
      if (answer.reverse) return { url: browseUrl(line, answer.reverse.direction, answer.reverse.stop) };
    }
    return { blocked: "Can't find a matched reverse stop for any line here" };
  }

  function showReverse(stop: StopArrival) {
    const target = reverseTarget(stop);
    if ('url' in target) navigate(target.url);
    else notify(stop.id, target.blocked);
  }

  function toggleHiddenRoute(stopId: string, key: string) {
    hiddenRoutes[stopId] = toggleHidden(hiddenRoutes[stopId] || [], key);
    localStorage.setItem('hiddenRoutes', JSON.stringify(hiddenRoutes));
    // No need for force update, reactive state will handle it
  }
</script>

<div class="favorites">
  {#if loading}
    <p>Loading...</p>
  {:else if stops.length === 0}
    <p>No favorite stops yet. Add some from the Browse tab!</p>
  {:else}
    {#each stops as stop}
      {#if stop}
        <StopCard
          {stop}
          hiddenRoutes={hiddenRoutes[stop.id] || []}
          notice={notices[stop.id] || ''}
          reverseBlocked={'blocked' in reverseTarget(stop)}
          on:reverse={() => showReverse(stop)}
          on:openLine={(e) => openLine(stop.id, e.detail)}
          on:remove={() => removeFavorite(stop.id)}
          on:toggleHidden={(e) => toggleHiddenRoute(stop.id, e.detail)}
        />
      {:else}
        <div class="stop-card">
          <p>No arrival information available for this stop.</p>
        </div>
      {/if}
    {/each}
  {/if}
</div>

<style>
  .favorites {
    padding: 1rem;
    padding-bottom: 5rem; /* space for nav */
  }
</style>