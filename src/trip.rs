//! Trip page logic: find the timetable trip a tapped departure belongs to, then
//! merge the SIRI feed into it stop by stop.
//!
//! SIRI carries no vehicle id, but its `scheduled` column equals the timetable
//! minute (±60 s), so route + stop + scheduled time identifies the trip. That
//! identity is re-derived from the request on every poll — it must not depend
//! on the tapped stop still being in the feed, which stops being true once the
//! vehicle has passed it.

use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Timelike};
use chrono_tz::Europe::Tallinn;
use serde::Serialize;
use utoipa::ToSchema;

use crate::models::Arrival;
use crate::timetable::{Decoded, TimetableIndex, Variant, base_number};

/// Days from 0001-01-01 (CE) to 1970-01-01.
const UNIX_EPOCH_DAYS_FROM_CE: i32 = 719_163;
/// How far a timetable minute may sit from SIRI's scheduled seconds.
const MATCH_TOLERANCE_MS: i64 = 90_000;

pub struct LocalTime {
    /// Days since 1970-01-01 of the Tallinn local date.
    pub day: u32,
    pub secs: i64,
}

pub fn local_time(epoch_ms: i64) -> Option<LocalTime> {
    let local = DateTime::from_timestamp_millis(epoch_ms)?.with_timezone(&Tallinn);
    Some(LocalTime {
        day: u32::try_from(local.date_naive().num_days_from_ce() - UNIX_EPOCH_DAYS_FROM_CE)
            .ok()?,
        secs: local.time().num_seconds_from_midnight() as i64,
    })
}

/// Epoch milliseconds of local midnight starting service day `day`.
pub fn service_midnight_ms(day: u32) -> Option<i64> {
    let date = NaiveDate::from_num_days_from_ce_opt(day as i32 + UNIX_EPOCH_DAYS_FROM_CE)?;
    Some(
        Tallinn
            .from_local_datetime(&date.and_hms_opt(0, 0, 0)?)
            .earliest()?
            .timestamp_millis(),
    )
}

pub struct Resolved<'a> {
    pub variant: &'a Variant,
    pub decoded: Decoded,
    pub trip: usize,
    pub stop_index: usize,
    pub service_day: u32,
}

impl Resolved<'_> {
    /// Timetable instant (epoch ms) at every stop of the trip.
    pub fn timetable_ms(&self) -> Option<Vec<i64>> {
        let midnight = service_midnight_ms(self.service_day)?;
        (0..self.variant.stops.len())
            .map(|stop| {
                self.decoded
                    .time(stop, self.trip)
                    .map(|minutes| midnight + minutes as i64 * 60_000)
            })
            .collect()
    }
}

/// Finds the trip that departs `stop_id` at `at_ms` (the scheduled instant the
/// tapped arrival carried). Candidates that run on their service day win; if
/// none does, the closest non-running match is used rather than failing, so a
/// calendar quirk degrades to timetable data instead of a 404.
pub fn resolve<'a>(
    index: &'a TimetableIndex,
    stop_id: &str,
    route_type: &str,
    route: &str,
    at_ms: i64,
    dir: Option<&str>,
) -> Option<Resolved<'a>> {
    let at = local_time(at_ms)?;
    let number = base_number(route);
    // After-midnight trips are stored on the previous service day, past 24:00.
    let days = [
        (at.day, at.secs),
        (at.day.checked_sub(1)?, at.secs + 86_400),
    ];

    // (runs on its day, distance from the tapped instant, variant, trip, stop, day)
    let mut best: Option<(bool, i64, &'a Variant, usize, usize, u32)> = None;
    for variant in &index.variants {
        if variant.route_type != route_type
            || !variant.number.eq_ignore_ascii_case(number)
            || dir.is_some_and(|dir| dir != variant.dir)
        {
            continue;
        }
        let positions: Vec<usize> = variant
            .stops
            .iter()
            .enumerate()
            .filter(|(_, id)| id.as_str() == stop_id)
            .map(|(position, _)| position)
            .collect();
        if positions.is_empty() {
            continue;
        }
        let Some(decoded) = index.decode(variant) else {
            continue;
        };
        for &(day, target_secs) in &days {
            let weekday = index.service_weekday(variant, day);
            for &position in &positions {
                for trip in 0..decoded.trips {
                    let Some(minutes) = decoded.time(position, trip) else {
                        continue;
                    };
                    let diff = (minutes as i64 * 60 - target_secs).abs() * 1000;
                    if diff > MATCH_TOLERANCE_MS {
                        continue;
                    }
                    let runs = weekday.is_some_and(|weekday| decoded.runs_on(trip, day, weekday));
                    if best.is_none_or(|(best_runs, best_diff, ..)| {
                        (runs, -diff) > (best_runs, -best_diff)
                    }) {
                        best = Some((runs, diff, variant, trip, position, day));
                    }
                }
            }
        }
    }
    let (_, _, variant, trip, stop_index, service_day) = best?;
    Some(Resolved {
        variant,
        decoded: index.decode(variant)?,
        trip,
        stop_index,
        service_day,
    })
}

/// `Maneeži` vs `Maneezi`, `Väike-Õismäe` vs `Vaike-Oismae`: compare as plain
/// lowercase ASCII letters and digits.
pub fn fold(text: &str) -> String {
    text.chars()
        .filter_map(|c| {
            let c = match c.to_lowercase().next()? {
                'õ' | 'ö' | 'ó' => 'o',
                'ä' | 'á' => 'a',
                'ü' | 'ú' => 'u',
                'š' => 's',
                'ž' => 'z',
                other => other,
            };
            c.is_ascii_alphanumeric().then_some(c)
        })
        .collect()
}

fn destination_matches(variant_name: &str, siri_destination: &str) -> bool {
    let last = fold(variant_name.rsplit(" - ").next().unwrap_or(variant_name));
    let siri = fold(siri_destination);
    siri.is_empty() || last.starts_with(&siri) || siri.starts_with(&last)
}

#[derive(Clone, Copy)]
pub struct Row {
    pub expected: i64,
    pub scheduled: i64,
}

/// The SIRI arrival at one trip stop that belongs to this trip: same route,
/// heading to this variant's destination, scheduled within tolerance of the
/// timetable instant, and the closest one.
///
/// The destination must match, not merely win ties: at a loop terminus both
/// directions share a stop, so the opposite direction's departure a minute
/// later is within tolerance and would otherwise be paired with this trip.
pub fn pair_row<'a>(
    arrivals: impl Iterator<Item = &'a Arrival>,
    variant_name: &str,
    timetable_ms: i64,
) -> Option<Row> {
    arrivals
        .filter(|a| {
            (a.scheduled - timetable_ms).abs() <= MATCH_TOLERANCE_MS
                && destination_matches(variant_name, &a.destination)
        })
        .min_by_key(|a| (a.scheduled - timetable_ms).abs())
        .map(|a| Row {
            expected: a.time,
            scheduled: a.scheduled,
        })
}

#[derive(Serialize, ToSchema, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum StopKind {
    /// Prediction straight from the SIRI feed.
    Live,
    /// Timetable time plus the closest earlier live delay.
    Est,
    /// The vehicle has already left this stop.
    Passed,
}

#[derive(Serialize, ToSchema, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    /// At least one stop has a live prediction.
    Running,
    /// No live prediction, but the origin row is present: not departed yet.
    NotDeparted,
    /// No rows at all: the vehicle is past its last SIRI row (usually just
    /// before the terminus) or the feed hiccuped. The client keeps state.
    BeyondFeed,
}

#[derive(Serialize, ToSchema, Clone, Debug, PartialEq, Eq)]
pub struct Classified {
    pub kind: StopKind,
    /// Epoch ms: prediction for live/est stops, the timetable for passed ones.
    pub time: i64,
    /// Seconds late (negative = early). `None` when nothing is known.
    pub delay: Option<i64>,
}

/// Merges SIRI rows into the timetable.
///
/// A row with `expected == scheduled` is the feed echoing the timetable, not a
/// prediction: not-yet-departed trips read exactly 0 s at every stop, running
/// trips never do. Treating echoes as live would show a trip that has not left
/// the depot as live with a +0:00 delay. The origin's canned +10 s is likewise
/// ignored unless something downstream is live too.
pub fn classify(timetable_ms: &[i64], rows: &[Option<Row>]) -> (Phase, Vec<Classified>) {
    let mut live: Vec<bool> = rows
        .iter()
        .map(|row| row.is_some_and(|r| r.expected != r.scheduled))
        .collect();
    if live.first() == Some(&true) && !live.iter().skip(1).any(|&l| l) {
        live[0] = false;
    }

    let Some(first_live) = live.iter().position(|&l| l) else {
        let phase = if rows.first().is_some_and(Option::is_some) {
            Phase::NotDeparted
        } else {
            Phase::BeyondFeed
        };
        let stops = timetable_ms
            .iter()
            .map(|&time| Classified {
                kind: StopKind::Est,
                time,
                delay: None,
            })
            .collect();
        return (phase, stops);
    };

    let mut delay = 0i64;
    let stops = timetable_ms
        .iter()
        .enumerate()
        .map(|(i, &timetable)| {
            if i < first_live {
                return Classified {
                    kind: StopKind::Passed,
                    time: timetable,
                    delay: None,
                };
            }
            match rows[i].filter(|_| live[i]) {
                Some(row) => {
                    delay = (row.expected - row.scheduled) / 1000;
                    Classified {
                        kind: StopKind::Live,
                        time: row.expected,
                        delay: Some(delay),
                    }
                }
                None => Classified {
                    kind: StopKind::Est,
                    time: timetable + delay * 1000,
                    delay: Some(delay),
                },
            }
        })
        .collect();
    (Phase::Running, stops)
}

#[derive(Serialize, ToSchema)]
pub struct TripStop {
    pub id: String,
    pub name: String,
    /// Timetable instant, epoch ms.
    pub timetable: i64,
    #[serde(flatten)]
    pub state: Classified,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TripResponse {
    pub r#type: String,
    /// Route number as the timetable spells it, e.g. `7 (05.11)`, so it can be
    /// handed straight to the browse page.
    pub route: String,
    /// Route variant code (`a-b`); send it back as `dir` to pin the variant.
    pub dir: String,
    pub name: String,
    /// Index into `stops` of the stop the tapped departure was at.
    pub stop_index: usize,
    pub phase: Phase,
    pub stops: Vec<TripStop>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timetable_fixtures::*;
    use std::rc::Rc;

    fn index_of(text: String) -> TimetableIndex {
        TimetableIndex::build(Rc::new(
            format!("RouteNum;Authority;City;Transport;Operator;ValidityPeriods;SpecialDates;RouteTag;RouteType;Commercial;RouteName;Weekdays;Streets;RouteStops\n{text}\n")
                .into_bytes(),
        ))
    }

    fn tram_index() -> TimetableIndex {
        let header = T3_HEADER.replacen("T3;;;;;;;;", "T3;Tallinna TA;c;tram;Op;;;;", 1);
        index_of(format!("{header}\n{T3_LINE}"))
    }

    const WEDNESDAY: u32 = 20761; // 2026-11-04

    fn at(day: u32, minutes: i64) -> i64 {
        service_midnight_ms(day).unwrap() + minutes * 60_000
    }

    #[test]
    fn local_time_round_trips_service_midnight() {
        let midnight = service_midnight_ms(WEDNESDAY).unwrap();
        let local = local_time(midnight).unwrap();
        assert_eq!((local.day, local.secs), (WEDNESDAY, 0));
        let local = local_time(midnight + 7 * 3_600_000 + 34 * 60_000).unwrap();
        assert_eq!((local.day, local.secs), (WEDNESDAY, 7 * 3600 + 34 * 60));
    }

    #[test]
    fn resolves_the_tram_trip_from_its_scheduled_time_at_one_stop() {
        let index = tram_index();
        // Vineeri (11302-1) 07:34 is the 07:28 trip from Tondi.
        let resolved = resolve(
            &index,
            "11302-1",
            "tram",
            "T3",
            at(WEDNESDAY, 7 * 60 + 34),
            None,
        )
        .unwrap();
        assert_eq!(resolved.stop_index, 3);
        assert_eq!(resolved.service_day, WEDNESDAY);
        assert_eq!(resolved.decoded.time(0, resolved.trip), Some(448));
        let timetable = resolved.timetable_ms().unwrap();
        assert_eq!(timetable.len(), 11);
        assert_eq!(timetable[0], at(WEDNESDAY, 448));
        assert_eq!(timetable[10], at(WEDNESDAY, 469)); // Kadriorg, the terminus
    }

    #[test]
    fn tolerates_the_half_minute_siri_adds() {
        let index = tram_index();
        let resolved = resolve(
            &index,
            "11302-1",
            "tram",
            "t3",
            at(WEDNESDAY, 7 * 60 + 34) + 30_000,
            None,
        )
        .unwrap();
        assert_eq!(resolved.decoded.time(0, resolved.trip), Some(448));
        // 60 s off still matches; two minutes off, or no trip at all, does not
        assert!(resolve(&index, "11302-1", "tram", "T3", at(WEDNESDAY, 7 * 60 + 35), None).is_some());
        assert!(resolve(&index, "11302-1", "tram", "T3", at(WEDNESDAY, 7 * 60 + 36), None).is_none());
        assert!(resolve(&index, "11302-1", "tram", "T3", at(WEDNESDAY, 3 * 60), None).is_none());
    }

    #[test]
    fn wrong_direction_pin_or_type_finds_nothing() {
        let index = tram_index();
        let when = at(WEDNESDAY, 7 * 60 + 34);
        assert!(resolve(&index, "11302-1", "tram", "T3", when, Some("b-a")).is_none());
        assert!(resolve(&index, "11302-1", "bus", "T3", when, None).is_none());
        assert!(resolve(&index, "99999-1", "tram", "T3", when, None).is_none());
    }

    #[test]
    fn non_running_day_degrades_to_the_nearest_timetable_match() {
        let index = tram_index();
        // Sunday at 07:34 still resolves (to a Sunday trip when one exists,
        // otherwise the closest non-running match) instead of a 404.
        let sunday = WEDNESDAY + 4;
        assert!(resolve(&index, "11302-1", "tram", "T3", at(sunday, 7 * 60 + 34), None).is_some());
    }

    #[test]
    fn after_midnight_trips_belong_to_the_previous_service_day() {
        let header = NIGHT_HEADER.replacen(";;;;;;;;b-a", ";Tallinna TA;c;bus;Op;;;;b-a", 1);
        // header starts with 8 ';' because the fixture row has a blank number
        let index = index_of(format!("N1{header}\n{NIGHT_LINE}"));
        let decoded = index.decode(&index.variants[0]).unwrap();
        let (stop, trip, minutes) = (0..decoded.stops)
            .flat_map(|s| (0..decoded.trips).map(move |t| (s, t)))
            .map(|(s, t)| (s, t, decoded.time(s, t).unwrap()))
            .find(|&(_, _, m)| m >= 1440)
            .unwrap();
        // first service day on which that trip runs
        let first = decoded.valid_from[trip].max(WEDNESDAY);
        let day = (first..first + 7)
            .find(|&d| {
                index
                    .service_weekday(&index.variants[0], d)
                    .is_some_and(|w| decoded.runs_on(trip, d, w))
            })
            .unwrap();
        // The tapped arrival is stamped after midnight, on the next local date.
        let tapped = at(day + 1, minutes as i64 - 1440);
        let resolved = resolve(
            &index,
            &index.variants[0].stops[stop],
            "bus",
            "N1",
            tapped,
            None,
        )
        .unwrap();
        assert_eq!(resolved.service_day, day);
        assert_eq!(resolved.trip, trip);
        let timetable = resolved.timetable_ms().unwrap();
        assert_eq!(timetable[stop], tapped);
    }

    #[test]
    fn fold_makes_estonian_spellings_comparable() {
        assert_eq!(fold("Maneeži"), fold("Maneezi"));
        assert_eq!(fold("Väike-Õismäe"), "vaikeoismae");
        assert!(destination_matches("Priisle - Maneeži", "Maneezi"));
        assert!(!destination_matches("Priisle - Maneeži", "Priisle"));
        assert!(destination_matches("Seli - Sõjamäe", ""));
    }

    // Times in seconds relative to an arbitrary base, for readability.
    fn timetable() -> Vec<i64> {
        (0..5).map(|i| 1_000_000 + i * 120_000).collect()
    }

    fn row(i: usize, delay_secs: i64) -> Option<Row> {
        let scheduled = timetable()[i];
        Some(Row {
            expected: scheduled + delay_secs * 1000,
            scheduled,
        })
    }

    #[test]
    fn echo_rows_are_not_live() {
        // not-yet-departed: origin +10 s, everything else echoes the timetable
        let rows = [row(0, 10), row(1, 0), row(2, 0), None, None];
        let (phase, stops) = classify(&timetable(), &rows);
        assert_eq!(phase, Phase::NotDeparted);
        assert!(stops.iter().all(|s| s.kind == StopKind::Est && s.delay.is_none()));
        assert_eq!(stops[2].time, timetable()[2]);
    }

    #[test]
    fn running_trip_marks_leading_stops_passed_and_gaps_estimated() {
        // vehicle between stop 0 and 1: live at 1 (+74 s) and 2 (+72 s),
        // an echo at 3, and nothing at 4 (beyond the SIRI horizon)
        let rows = [None, row(1, 74), row(2, 72), row(3, 0), None];
        let (phase, stops) = classify(&timetable(), &rows);
        assert_eq!(phase, Phase::Running);
        let kinds: Vec<_> = stops.iter().map(|s| s.kind).collect();
        assert_eq!(
            kinds,
            [
                StopKind::Passed,
                StopKind::Live,
                StopKind::Live,
                StopKind::Est,
                StopKind::Est
            ]
        );
        assert_eq!(stops[1].delay, Some(74));
        assert_eq!(stops[1].time, timetable()[1] + 74_000);
        // both estimates reuse the closest earlier live delay
        assert_eq!(stops[3].delay, Some(72));
        assert_eq!(stops[3].time, timetable()[3] + 72_000);
        assert_eq!(stops[4].time, timetable()[4] + 72_000);
    }

    #[test]
    fn a_gap_between_live_stops_uses_the_delay_just_before_it() {
        let rows = [row(0, 60), None, row(2, 20), None, None];
        let (_, stops) = classify(&timetable(), &rows);
        assert_eq!(stops[1].kind, StopKind::Est);
        assert_eq!(stops[1].delay, Some(60));
        assert_eq!(stops[3].delay, Some(20));
    }

    #[test]
    fn early_vehicles_get_negative_delays() {
        let rows = [None, row(1, -45), None, None, None];
        let (_, stops) = classify(&timetable(), &rows);
        assert_eq!(stops[1].delay, Some(-45));
        assert_eq!(stops[2].time, timetable()[2] - 45_000);
    }

    #[test]
    fn origin_row_alone_is_not_a_running_trip() {
        let rows = [row(0, 10), None, None, None, None];
        assert_eq!(classify(&timetable(), &rows).0, Phase::NotDeparted);
        // but the same +10 s origin row with live rows downstream is live
        let rows = [row(0, 10), row(1, 12), None, None, None];
        let (phase, stops) = classify(&timetable(), &rows);
        assert_eq!(phase, Phase::Running);
        assert_eq!(stops[0].kind, StopKind::Live);
    }

    #[test]
    fn no_rows_anywhere_is_beyond_the_feed_not_finished() {
        // vehicle past its last SIRI row, or an upstream glitch mid-trip
        let rows = [None; 5];
        let (phase, stops) = classify(&timetable(), &rows);
        assert_eq!(phase, Phase::BeyondFeed);
        assert!(stops.iter().all(|s| s.kind == StopKind::Est));
    }

    #[test]
    fn pairs_the_closest_row_heading_to_this_destination() {
        let arrival = |scheduled: i64, destination: &str| Arrival {
            time: scheduled + 5_000,
            scheduled,
            low_entry: false,
            destination: Rc::from(destination),
        };
        let wanted = 1_000_000;
        let rows = [
            arrival(wanted + 80_000, "Maneezi"),
            arrival(wanted + 10_000, "Maneezi"),
            arrival(wanted + 600_000, "Maneezi"),
        ];
        let paired = pair_row(rows.iter(), "Priisle - Maneeži", wanted).unwrap();
        assert_eq!(paired.scheduled, wanted + 10_000);
        // nothing within tolerance
        assert!(pair_row(rows.iter(), "Priisle - Maneeži", wanted + 3_600_000).is_none());
    }

    #[test]
    fn the_opposite_direction_at_a_shared_terminus_is_not_this_trip() {
        // b-a ends at Tondi at 20:36; the a-b trip leaving Tondi at 20:35 is
        // within tolerance, but it heads to Kadriorg, not Tondi.
        let leaving = Arrival {
            time: 1_000_000 - 50_000,
            scheduled: 1_000_000 - 60_000,
            low_entry: false,
            destination: Rc::from("Kadriorg"),
        };
        assert!(pair_row([leaving].iter(), "Kadriorg - Tondi", 1_000_000).is_none());
    }
}
