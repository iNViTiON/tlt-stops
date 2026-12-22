// Which direction of a line serves a stop, and where to board to go back.
// The matching happens in the Worker; this only asks and remembers.

export interface LineRef {
  type: string;
  route: string;
}

export interface ReverseStop {
  direction: string;
  stop: string;
}

export interface LineReverse extends LineRef {
  direction: string | null;
  reverse: ReverseStop | null;
}

const TTL_MS = 3_600_000;

// Keyed by type, line, direction and stop. Holds the promise so that callers
// arriving while a request is in flight share it.
const cache = new Map<string, { at: number; value: Promise<LineReverse> }>();

function cacheKey(stopId: string, line: LineRef, direction: string): string {
  return JSON.stringify([line.type, line.route, direction, stopId]);
}

async function request(stopId: string, lines: LineRef[], direction: string): Promise<LineReverse[]> {
  const params = new URLSearchParams({
    stop: stopId,
    lines: lines.map(line => `${line.type}-${line.route}`).join(',')
  });
  if (direction) params.set('direction', direction);
  const response = await fetch(`/api/reverse?${params}`);
  if (!response.ok) throw new Error(`reverse lookup failed: ${response.status}`);
  return (await response.json()).lines;
}

/** One answer per line, in order. Leave `direction` empty if it is not known. */
export function lookupLines(stopId: string, lines: LineRef[], direction = ''): Promise<LineReverse[]> {
  const now = Date.now();
  const missing = lines.filter(line => {
    const hit = cache.get(cacheKey(stopId, line, direction));
    return !hit || now - hit.at > TTL_MS;
  });

  if (missing.length > 0) {
    const batch = request(stopId, missing, direction);
    missing.forEach((line, index) => {
      const key = cacheKey(stopId, line, direction);
      const value = batch.then(answers => {
        const answer = answers[index];
        // Also answers the same question asked with the direction known.
        if (!direction && answer.direction) {
          cache.set(cacheKey(stopId, line, answer.direction), { at: now, value: Promise.resolve(answer) });
        }
        return answer;
      });
      cache.set(key, { at: now, value });
      // A failure is not remembered, so the next call tries again.
      value.catch(() => cache.delete(key));
    });
  }

  return Promise.all(lines.map(line => cache.get(cacheKey(stopId, line, direction))!.value));
}

export function browseUrl(line: LineRef, direction: string, stopId: string): string {
  const params = new URLSearchParams({ type: line.type, route: line.route, direction, stop: stopId });
  return `/browse?${params}`;
}
