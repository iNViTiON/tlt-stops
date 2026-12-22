// Hidden-route preferences live in localStorage, one list per stop.
//
// Entries are keyed "type-route" so a stop served by both bus 1 and tram 1 can
// hide one without the other. Entries written before per-type rows existed are
// bare route numbers; those still hide every type sharing the number, and are
// dropped the first time that route is toggled.

import type { StopArrival } from './types';

export function hiddenKey(type: string, route: string): string {
  return `${type}-${route}`;
}

function legacyKey(key: string): string {
  return key.slice(key.indexOf('-') + 1);
}

export function isHiddenRoute(hidden: string[], type: string, route: string): boolean {
  return hidden.includes(hiddenKey(type, route)) || hidden.includes(route);
}

// "2" < "10" < "T1": digits compare as numbers, so T2 comes before T10.
const naturalCompare = new Intl.Collator('en', { numeric: true }).compare;

/** The order of rows on a stop card. */
export function compareLines(a: { type: string; route: string }, b: { type: string; route: string }): number {
  return naturalCompare(a.type, b.type) || naturalCompare(a.route, b.route);
}

/** Lines a stop card shows, top to bottom. */
export function visibleLines(arrivals: StopArrival['arrivals'], hidden: string[]) {
  return Object.entries(arrivals).flatMap(([type, routes]) =>
    Object.keys(routes)
      .filter(route => !isHiddenRoute(hidden, type, route))
      .map(route => ({ type, route }))
  ).sort(compareLines);
}

export function toggleHidden(hidden: string[], key: string): string[] {
  const remaining = hidden.filter(entry => entry !== key && entry !== legacyKey(key));
  return remaining.length === hidden.length ? [...hidden, key] : remaining;
}
