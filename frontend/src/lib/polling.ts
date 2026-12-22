/** Refresh delay by minutes until the first upcoming arrival: the sooner it is, the faster we poll. */
export function calculateNextUpdateDelay(firstArrivalMinutes: number): number {
  if (firstArrivalMinutes > 10) return 60_000;
  if (firstArrivalMinutes >= 5) return 30_000;
  if (firstArrivalMinutes >= 3) return 15_000;
  if (firstArrivalMinutes >= 2) return 10_000;
  return 5_000;
}
