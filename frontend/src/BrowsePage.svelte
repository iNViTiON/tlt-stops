<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import { calculateNextUpdateDelay } from './lib/polling';
  import StopCard from './StopCard.svelte';
  import type { StopArrival, FavoriteStop, RawStopArrival } from './lib/types';
  import { isHiddenRoute, toggleHidden } from './lib/hiddenRoutes';
  import { lookupLines, type LineRef, type LineReverse } from './lib/reverse';

  let types = $state<string[]>([]);
  let routes = $state<string[]>([]);
  let directions = $state<string[]>([]);
  let stops = $state<Array<[string, string]>>([]); // [id, name]

  let selectedType = $state('');
  let selectedRoute = $state('');
  let selectedDirection = $state('');
  let selectedStopId = $state('');

  let stopData = $state<StopArrival | null>(null);
  let loading = $state(false);
  let hiddenRoutes = $state(loadHiddenRoutes());
  let favorites = $state<FavoriteStop[]>(loadFavorites());
  let nextUpdateTime = $state<number | null>(null);

  // The reverse stop of the selection named by `key`.
  let answer = $state<{ key: string; value: LineReverse | 'failed' } | null>(null);
  const selectionKey = $derived(
    selectedType && selectedRoute && selectedDirection && selectedStopId
      ? JSON.stringify([selectedType, selectedRoute, selectedDirection, selectedStopId])
      : ''
  );
  // undefined while the lookup for the current selection is still running.
  const lookup = $derived(answer?.key === selectionKey ? answer.value : undefined);
  const reverseStop = $derived(lookup && lookup !== 'failed' ? lookup.reverse : null);

  $effect(() => {
    const key = selectionKey;
    stopData; // a failed lookup is retried on the next refresh
    if (!key) return;
    const line = { type: selectedType, route: selectedRoute };
    lookupLines(selectedStopId, [line], selectedDirection).then(
      ([value]) => { if (key === selectionKey) answer = { key, value }; },
      () => { if (key === selectionKey) answer = { key, value: 'failed' }; }
    );
  });

  async function showReverse() {
    const target = reverseStop;
    // Not before the stop list is in: a late one would replace the flipped list.
    if (!target || !stops.length) return;
    const key = selectionKey;
    const nextStops = await requestStops(selectedType, selectedRoute, target.direction);
    if (!nextStops || key !== selectionKey) return;
    stops = nextStops;
    selectedDirection = target.direction;
    selectedStopId = target.stop;
    stopData = null;
    nextUpdateTime = null;
    updateURL();
    await fetchStopData(true);
  }

  let notice = $state('');
  $effect(() => {
    selectionKey; // a message about one selection does not outlive it
    notice = '';
  });

  // Same stop, the tapped line. The page stays mounted, so switch in place.
  async function openLine(line: LineRef) {
    if (!stops.length || (line.type === selectedType && line.route === selectedRoute)) return;
    const key = selectionKey;
    notice = '';
    try {
      const [{ direction }] = await lookupLines(selectedStopId, [line]);
      if (key !== selectionKey) return;
      if (!direction) {
        notice = "Can't find this line's route";
        return;
      }
      const base = `${API_BASE}/types/${line.type}/routes`;
      const [nextRoutes, nextDirections, nextStops] = await Promise.all([
        getJson<string[]>(base),
        getJson<string[]>(`${base}/${line.route}/directions`),
        requestStops(line.type, line.route, direction)
      ]);
      if (key !== selectionKey) return;
      if (!nextRoutes || !nextDirections || !nextStops) throw new Error('line lists failed');
      routes = nextRoutes;
      directions = nextDirections;
      stops = nextStops;
      selectedType = line.type;
      selectedRoute = line.route;
      selectedDirection = direction;
      updateURL();
    } catch {
      if (key === selectionKey) notice = "Couldn't open this line, try again";
    }
  }

  const API_BASE = '/api';

  function getFirstArrivalTime(stop: StopArrival, stopId: string): number | null {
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
    return minTime === Number.MAX_SAFE_INTEGER ? null : minTime;
  }

  function loadFavorites(): FavoriteStop[] {
    const stored = localStorage.getItem('favoriteStops');
    return stored ? JSON.parse(stored) : [];
  }

  function loadHiddenRoutes(): { [stopId: string]: string[] } {
    const stored = localStorage.getItem('hiddenRoutes');
    return stored ? JSON.parse(stored) : {};
  }

  function isFavorite(stopId: string): boolean {
    if (!stopId) return false;
    const id = String(stopId).trim();
    return favorites.some(f => String(f.id).trim() === id);
  }

  function toggleFavorite(stop: StopArrival) {
    const id = String(stop.id || selectedStopId || '').trim();
    if (!id) return;
    const existing = favorites.find(f => String(f.id).trim() === id);
    if (existing) {
      // remove favorite
      favorites = favorites.filter(f => String(f.id).trim() !== id);
      localStorage.setItem('favoriteStops', JSON.stringify(favorites));
      // remove any hiddenRoutes entry for this stop
      const hidden = JSON.parse(localStorage.getItem('hiddenRoutes') || '{}');
      if (hidden[id]) {
        delete hidden[id];
        localStorage.setItem('hiddenRoutes', JSON.stringify(hidden));
        // update reactive hiddenRoutes
        hiddenRoutes = hidden;
      }
    } else {
      // add, but limit to 5 favorites
      if (favorites.length >= 5) {
        alert('You can only have up to 5 favorite stops.');
        return;
      }
      favorites = [...favorites, { id, name: stop.name }];
      localStorage.setItem('favoriteStops', JSON.stringify(favorites));
      // initialize hidden routes for this stop if missing
      const hidden = JSON.parse(localStorage.getItem('hiddenRoutes') || '{}');
      if (!hidden[id]) {
        hidden[id] = [];
        localStorage.setItem('hiddenRoutes', JSON.stringify(hidden));
        hiddenRoutes = hidden;
      }
      window.dispatchEvent(new PopStateEvent('popstate'));
    }
  }

  function toggleHiddenRoute(stopId: string, key: string) {
    hiddenRoutes[stopId] = toggleHidden(hiddenRoutes[stopId] || [], key);
    localStorage.setItem('hiddenRoutes', JSON.stringify(hiddenRoutes));
  }

  async function fetchTypes() {
    const response = await fetch(`${API_BASE}/types`);
    if (response.ok) {
      types = await response.json();
      // mark as loaded
    }
  }

  async function fetchRoutesFor(type: string) {
    const response = await fetch(`${API_BASE}/types/${type}/routes`);
    if (response.ok) {
      routes = await response.json();
    }
  }

  async function fetchDirectionsFor(type: string, route: string) {
    const response = await fetch(`${API_BASE}/types/${type}/routes/${route}/directions`);
    if (response.ok) {
      directions = await response.json();
    }
  }

  async function getJson<T>(url: string): Promise<T | null> {
    const response = await fetch(url);
    return response.ok ? response.json() : null;
  }

  function requestStops(type: string, route: string, direction: string) {
    return getJson<Array<[string, string]>>(`${API_BASE}/types/${type}/routes/${route}/directions/${encodeURIComponent(direction)}/stops`);
  }

  async function fetchStopsFor(type: string, route: string, direction: string) {
    stops = (await requestStops(type, route, direction)) ?? stops;
  }

  async function fetchStopData(showLoading: boolean = true) {
    const stopId = selectedStopId;
    if (!stopId) return;
    console.log('selectedStopId:', stopId);
    if (showLoading) loading = true;
    try {
      const response = await fetch(`${API_BASE}/arrivals?stops=${stopId}`);
      if (stopId !== selectedStopId) return;
      if (response.ok) {
        const data: { stops: (RawStopArrival | null)[] } = await response.json();
        if (stopId !== selectedStopId) return;
        console.log('API response data:', data);
        const rawStop = data.stops[0];
        if (rawStop && rawStop.arrivals) {
          // API sends epoch milliseconds — usable as-is, no parsing pass.
          stopData = {
            id: selectedStopId,
            name: rawStop.name || '',
            arrivals: rawStop.arrivals
          };
          // Calculate next update time
          const firstArrival = getFirstArrivalTime(stopData, selectedStopId);
          if (firstArrival !== null) {
            const minutesUntilArrival = Math.floor((firstArrival - Date.now()) / 60000);
            const delay = calculateNextUpdateDelay(minutesUntilArrival);
            nextUpdateTime = Date.now() + delay;
          } else {
            nextUpdateTime = Date.now() + 60000; // 1 min
          }
        } else {
          stopData = null;
        }
        console.log('Selected stopData:', stopData);
      } else {
        console.error('Failed to fetch arrivals:', response.status, response.statusText);
        stopData = null;
      }
    } catch (error) {
      console.error('Error fetching arrivals:', error);
      stopData = null;
    }
    if (showLoading) loading = false;
  }

  function updateURL() {
    // A slow restore must not rewrite the address after the rider has left.
    if (!window.location.pathname.startsWith('/browse')) return;
    const params = new URLSearchParams();
    if (selectedType) params.set('type', selectedType);
    if (selectedRoute) params.set('route', selectedRoute);
    if (selectedDirection) params.set('direction', selectedDirection);
    if (selectedStopId) params.set('stop', selectedStopId);
    const newURL = `/browse?${params.toString()}`;
    history.replaceState({}, '', newURL);
  }

  function parseURL() {
    const params = new URLSearchParams(window.location.search);
    selectedType = params.get('type') || '';
    selectedRoute = params.get('route') || '';
    selectedDirection = params.get('direction') || '';
    selectedStopId = params.get('stop') || '';
  }

  // Remove reactive blocks for clearing, handle in onchange

  onMount(async () => {
    // Initial load sequence: fetch options and validate any values from the URL
    // parse raw URL params first
    const params = new URLSearchParams(window.location.search);
    const urlType = params.get('type') || '';
    const urlRoute = params.get('route') || '';
    const urlDirection = params.get('direction') || '';
    const urlStop = params.get('stop') || '';

    // Set selectedStopId early if stop in URL, to show arrivals immediately when loaded
    if (urlStop) {
      selectedStopId = urlStop;
    }

    // Start arrivals fetch concurrently if stop is in URL
    const arrivalsPromise = urlStop ? fetchStopData(false) : Promise.resolve();

    // Sequential choices restoration
    await fetchTypes();
    if (urlType && types.includes(urlType)) {
      selectedType = urlType;
      await fetchRoutesFor(urlType);
      if (urlRoute && routes.includes(urlRoute)) {
        selectedRoute = urlRoute;
        await fetchDirectionsFor(urlType, urlRoute);
        if (urlDirection && directions.includes(urlDirection)) {
          selectedDirection = urlDirection;
          await fetchStopsFor(urlType, urlRoute, urlDirection);
          if (urlStop) {
            const stopIds = stops.map(s => s[0]);
            if (stopIds.includes(urlStop)) {
              // selectedStopId already set, ensure arrivals are loaded
              await arrivalsPromise;
            } else {
              // invalid stop in URL; clear it
              selectedStopId = '';
            }
          }
        } else {
          // invalid direction in URL; clear downstream
          selectedDirection = '';
          selectedStopId = '';
        }
      } else {
        // invalid route in URL; clear downstream
        selectedRoute = '';
        selectedDirection = '';
        selectedStopId = '';
      }
    } else {
      // invalid or missing type: clear all URL-driven selections
      selectedType = '';
      selectedRoute = '';
      selectedDirection = '';
      selectedStopId = '';
    }

    // If arrivals were fetched but stop is invalid, clear stopData
    if (urlStop && !selectedStopId) {
      stopData = null;
    }

    // After validation, ensure the URL reflects only valid selections
    updateURL();
  });

  let interval: number | undefined;

  onMount(() => {
    interval = setInterval(() => {
      if (selectedStopId && nextUpdateTime && Date.now() >= nextUpdateTime) {
        fetchStopData(false);
      }
    }, 5000);
  });

  onDestroy(() => {
    if (interval) clearInterval(interval);
  });

  onDestroy(() => {
    if (interval) clearInterval(interval);
  });
</script>

<div class="browse">
  <div class="selectors">
    <label>
      Transport Type:
      <select bind:value={selectedType} onchange={async () => { routes = []; selectedRoute = ''; selectedDirection = ''; selectedStopId = ''; stopData = null; nextUpdateTime = null; await fetchRoutesFor(selectedType); updateURL(); }}>
        <option value="">Select type</option>
        {#each types as type}
          <option value={type}>{type}</option>
        {/each}
      </select>
    </label>

    <label>
      Route:
      <select bind:value={selectedRoute} onchange={async () => { directions = []; selectedDirection = ''; selectedStopId = ''; stopData = null; nextUpdateTime = null; await fetchDirectionsFor(selectedType, selectedRoute); updateURL(); }} disabled={!selectedType}>
        <option value="">Select route</option>
        {#each routes as route}
          <option value={route}>{route}</option>
        {/each}
      </select>
    </label>

    <label>
      Direction:
            <select bind:value={selectedDirection} onchange={async () => { stops = []; selectedStopId = ''; stopData = null; nextUpdateTime = null; await fetchStopsFor(selectedType, selectedRoute, selectedDirection); updateURL(); }} disabled={!selectedRoute}>
        <option value="">Select direction</option>
        {#each directions as direction}
          <option value={direction}>{direction}</option>
        {/each}
      </select>
    </label>

    <label>
      Stop:
      <select bind:value={selectedStopId} onchange={async () => { stopData = null; nextUpdateTime = null; await fetchStopData(true); updateURL(); }} disabled={!selectedDirection}>
        <option value="">Select stop</option>
        {#each stops as [id, name]}
          <option value={id}>{name}</option>
        {/each}
      </select>
    </label>
  </div>

  {#if selectedStopId}
    {#if loading}
      <p>Loading arrivals...</p>
    {:else if stopData}
      <div class="result">
        <div class="actions">
          <button class="favorite-btn" onclick={() => stopData && toggleFavorite(stopData)}>
            {isFavorite(selectedStopId) ? '★' : '☆'} {isFavorite(selectedStopId) ? 'Favorited' : 'Add to Favorites'}
          </button>
          <button class="reverse-btn" aria-label="Show reverse direction" disabled={!reverseStop || !stops.length} onclick={showReverse}>
            🔄
          </button>
        </div>
        {#if lookup && !reverseStop}
          <p class="reverse-note">
            {lookup === 'failed'
              ? "Couldn't check for a reverse stop."
              : "Can't find a matched reverse stop for this line"}
          </p>
        {/if}
        <StopCard 
          stop={stopData} 
          hiddenRoutes={hiddenRoutes[selectedStopId] || []}
          selectedRoute={selectedRoute}
          selectedType={selectedType}
          browsing={true}
          {notice}
          on:openLine={(e) => openLine(e.detail)}
          on:toggleHidden={(e) => toggleHiddenRoute(selectedStopId, e.detail)}
        />
      </div>
    {/if}
  {/if}
</div>

<style>
  .browse {
    padding: 1rem;
    padding-bottom: 5rem;
  }

  .selectors {
    display: flex;
    flex-direction: column;
    gap: 1rem;
  }

  select {
    width: 100%;
    padding: 0.5rem;
    font-size: 1rem;
  }

  .result {
    margin-top: 2rem;
  }

  .actions {
    display: flex;
    justify-content: space-between;
    margin-bottom: 1rem;
  }

  .favorite-btn, .reverse-btn {
    padding: 0.5rem 1rem;
    font-size: 1rem;
  }

  .reverse-btn:disabled {
    opacity: 0.4;
  }

  .reverse-note {
    margin: 0 0 1rem;
    text-align: right;
    font-size: 0.9rem;
  }
</style>