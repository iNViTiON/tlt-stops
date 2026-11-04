export interface ArrivalEntry {
  time: number; // Unix epoch milliseconds, as sent by the API
  scheduled: number; // timetable instant, epoch ms; identifies the trip for /api/trip
  isLowEntry?: boolean;
}

export interface StopArrival {
  id: string;
  name: string;
  arrivals: {
    [type: string]: {
      [route: string]: ArrivalEntry[];
    };
  };
}

export interface RawStopArrival {
  id?: string;
  name?: string;
  arrivals?: {
    [type: string]: {
      [route: string]: ArrivalEntry[];
    };
  };
}

export interface FavoriteStop {
  id: string;
  name: string;
}

export type TransportType = string; // e.g., "bus", "tram"

export interface RouteInfo {
  type: TransportType;
  number: string;
}

export type TripStopKind = 'live' | 'est' | 'passed';

export interface TripStop {
  id: string;
  name: string;
  timetable: number; // epoch ms
  kind: TripStopKind;
  time: number; // epoch ms: prediction for live/est stops, timetable for passed
  delay: number | null; // seconds late, negative = early
}

export interface TripResponse {
  type: string;
  route: string;
  dir: string;
  name: string;
  stopIndex: number;
  phase: 'running' | 'notDeparted' | 'beyondFeed';
  stops: TripStop[];
}
