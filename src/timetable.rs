//! Timetable decoding for the compressed times lines in `routes.txt`.
//!
//! Every route variant (one header row, `;`-separated) is followed by a single
//! comma-separated times line. The format is the one legacy `planner.js`
//! unpacks in `ti.explodeTimes`; only the numeric (`+/-`) branch is ported,
//! because every Tallinn line uses it. Layout of a line:
//!
//! 1. departure minutes at the first stop, as running deltas, one per trip,
//!    terminated by an empty field
//! 2. `valid_from` day numbers, run-length encoded as `value,count` pairs
//! 3. `valid_to` day numbers, same encoding (`0` = open ended)
//! 4. weekday strings (`12345`, `6`, `7`), same encoding
//! 5. per later stop, `delta,count` pairs: minutes added to the previous
//!    stop's time, starting from a base of 5 that accumulates inside a stop.
//!    A missing count fills the remaining trips and ends that stop.
//!
//! Times are minutes from the service day's midnight and can exceed 1440:
//! after-midnight trips belong to the previous calendar day's service.

use memchr::memchr_iter;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

pub struct Decoded {
    pub trips: usize,
    pub stops: usize,
    /// Stop-major: `times[stop * trips + trip]`, minutes from service midnight.
    pub times: Vec<u16>,
    /// Bit `n` set = runs on ISO weekday `n + 1`.
    pub workdays: Vec<u8>,
    pub valid_from: Vec<u32>,
    pub valid_to: Vec<u32>,
}

impl Decoded {
    pub fn time(&self, stop: usize, trip: usize) -> Option<u16> {
        if stop >= self.stops || trip >= self.trips {
            return None;
        }
        self.times.get(stop * self.trips + trip).copied()
    }

    /// `day` is days since 1970-01-01 (Tallinn local date), `weekday` ISO 1..=7.
    pub fn runs_on(&self, trip: usize, day: u32, weekday: u8) -> bool {
        self.valid_from[trip] <= day
            && (self.valid_to[trip] == 0 || day <= self.valid_to[trip])
            && self.workdays[trip] & (1 << (weekday - 1)) != 0
    }
}

fn num(s: &str) -> i32 {
    s.trim().parse::<i32>().unwrap_or(0)
}

/// Reads `value,count` pairs until a pair has no count, which fills the rest.
/// Leaves `pos` on the field after that terminating empty count.
fn run_length<T: Clone>(
    d: &[&str],
    pos: &mut usize,
    trips: usize,
    parse: impl Fn(&str) -> T,
    default: T,
) -> Vec<T> {
    let mut out: Vec<T> = Vec::with_capacity(trips);
    while *pos < d.len() {
        let value = parse(d[*pos]);
        *pos += 1;
        let count = d.get(*pos).copied().filter(|c| !c.is_empty());
        *pos += 1;
        match count {
            Some(count) => {
                let count = count.parse::<usize>().unwrap_or(0);
                out.extend(std::iter::repeat_n(value, count));
            }
            None => {
                while out.len() < trips {
                    out.push(value.clone());
                }
                break;
            }
        }
    }
    out.resize(trips, default);
    out
}

fn weekday_mask(days: &str) -> u8 {
    days.bytes()
        .filter(|b| (b'1'..=b'7').contains(b))
        .fold(0u8, |mask, b| mask | 1 << (b - b'1'))
}

pub fn decode_times(line: &str, n_stops: usize) -> Option<Decoded> {
    let d: Vec<&str> = line.trim_end().split(',').collect();
    let first = d.first()?;
    if !first.starts_with(|c: char| c.is_ascii_digit() || c == '+' || c == '-') {
        return None; // polyline-encoded variant: not used by Tallinn
    }

    let mut starts: Vec<i32> = Vec::new();
    let mut at = 0i32;
    let mut pos = 0usize;
    while pos < d.len() && !d[pos].is_empty() {
        at += num(d[pos]);
        starts.push(at);
        pos += 1;
    }
    pos += 1; // the empty field closing the block
    let trips = starts.len();

    let valid_from = run_length(&d, &mut pos, trips, |s| num(s).max(0) as u32, 0);
    let valid_to = run_length(&d, &mut pos, trips, |s| num(s).max(0) as u32, 0);
    let workdays = run_length(&d, &mut pos, trips, weekday_mask, 0);

    let mut times = vec![0u16; trips * n_stops];
    let clamp = |m: i32| m.clamp(0, u16::MAX as i32) as u16;
    for (trip, start) in starts.iter().enumerate() {
        if let Some(slot) = times.get_mut(trip) {
            *slot = clamp(*start);
        }
    }

    // Later stops: `inc` accumulates within one stop and resets to 5 after it.
    let (mut out, mut left, mut inc, mut stop) = (trips, trips, 5i32, 1usize);
    while trips > 0 && stop < n_stops && pos < d.len() {
        inc += num(d[pos]) - 5;
        pos += 1;
        let count = d.get(pos).copied().unwrap_or("");
        pos += 1;
        let take = match count.parse::<usize>() {
            Ok(n) if !count.is_empty() && n <= left => n,
            _ => left,
        };
        left -= take;
        for _ in 0..take {
            if out >= times.len() {
                break;
            }
            times[out] = clamp(inc + times[out - trips] as i32);
            out += 1;
        }
        if left == 0 {
            left = trips;
            inc = 5;
            stop += 1;
        }
    }

    Some(Decoded {
        trips,
        stops: n_stops,
        times,
        workdays,
        valid_from,
        valid_to,
    })
}

/// `1,7,2,0` -> `[("1","7"), ("2","0")]`; a trailing odd field is ignored.
fn special_pairs(field: &str) -> Vec<(String, String)> {
    let fields: Vec<&str> = field.split(',').collect();
    fields
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[key, weekday]| (key.to_string(), weekday.to_string()))
        .collect()
}

/// SIRI says `7` where the timetable says `7 (05.11)`.
pub fn base_number(number: &str) -> &str {
    match number.find('(') {
        Some(at) => number[..at].trim(),
        None => number.trim(),
    }
}

pub struct Variant {
    pub route_type: String,
    /// Number as SIRI spells it (`7`), for matching.
    pub number: String,
    /// Number as `routes.txt` spells it (`7 (05.11)`), what the browse page keys on.
    pub raw_number: String,
    pub dir: String,
    pub name: String,
    pub stops: Vec<String>,
    /// `(set key, weekday)` pairs: on days in set `key`, run as `weekday`
    /// (`0` = no service, `*` = unchanged).
    pub special: Vec<(String, String)>,
    times_line: Range<usize>,
}

pub struct TimetableIndex {
    buf: Rc<Vec<u8>>,
    pub variants: Vec<Variant>,
    sets: HashMap<String, HashSet<u32>>,
}

impl TimetableIndex {
    pub fn build(buf: Rc<Vec<u8>>) -> Self {
        let mut lines: Vec<Range<usize>> = Vec::new();
        let mut start = 0usize;
        for end in memchr_iter(b'\n', &buf).chain(std::iter::once(buf.len())) {
            let mut stop = end;
            if stop > start && buf[stop - 1] == b'\r' {
                stop -= 1;
            }
            lines.push(start..stop);
            start = end + 1;
        }

        let mut variants = Vec::new();
        let mut sets: HashMap<String, HashSet<u32>> = HashMap::new();
        let (mut special_rows, mut last_type, mut last_number) =
            (false, String::new(), String::new());

        let mut index = 1; // header row
        while index < lines.len() {
            let range = lines[index].clone();
            index += 1;
            let Ok(line) = std::str::from_utf8(&buf[range]) else {
                continue;
            };
            if line.starts_with('#') || !line.contains(';') {
                continue;
            }
            let cols: Vec<&str> = line.split(';').collect();
            let col = |n: usize| cols.get(n).copied().unwrap_or("").trim();

            if !col(1).is_empty() {
                special_rows = col(1) == "SpecialDates";
            }
            if !col(0).is_empty() {
                last_number = col(0).to_string();
            }
            if special_rows && col(13).is_empty() {
                // Day-set definition: running deltas, an empty field repeats
                // the previous delta. Rows without a number are weekday
                // overrides with an empty weekday column, which are inert.
                if !col(0).is_empty() {
                    let (mut day, mut delta) = (0u32, 0u32);
                    let days = sets.entry(col(0).to_string()).or_default();
                    for field in col(5).split(',') {
                        if !field.is_empty() {
                            delta = field.parse().unwrap_or(delta);
                        }
                        day += delta;
                        days.insert(day);
                    }
                }
                continue;
            }
            if col(13).is_empty() {
                continue;
            }
            if !col(3).is_empty() {
                last_type = col(3).to_string();
            }
            let Some(times_line) = lines.get(index).cloned() else {
                break;
            };
            index += 1;
            variants.push(Variant {
                route_type: last_type.clone(),
                number: base_number(&last_number).to_string(),
                raw_number: last_number.clone(),
                dir: col(8).to_string(),
                name: col(10).to_string(),
                stops: col(13).split(',').map(str::to_string).collect(),
                special: special_pairs(col(6)),
                times_line,
            });
        }

        Self {
            buf,
            variants,
            sets,
        }
    }

    pub fn decode(&self, variant: &Variant) -> Option<Decoded> {
        let line = std::str::from_utf8(&self.buf[variant.times_line.clone()]).ok()?;
        decode_times(line, variant.stops.len())
    }

    /// Weekday the variant runs as on `day`, or `None` when it does not run.
    pub fn service_weekday(&self, variant: &Variant, day: u32) -> Option<u8> {
        let real = iso_weekday(day);
        for (key, weekday) in &variant.special {
            if self.sets.get(key).is_some_and(|days| days.contains(&day)) {
                return match weekday.as_str() {
                    "0" => None,
                    "*" => Some(real),
                    other => match other.parse::<u8>() {
                        Ok(w) if (1..=7).contains(&w) => Some(w),
                        _ => Some(real),
                    },
                };
            }
        }
        Some(real)
    }
}

/// ISO weekday 1 (Mon) ..= 7 (Sun) of a day number (days since 1970-01-01,
/// which was a Thursday).
pub fn iso_weekday(day: u32) -> u8 {
    ((day + 3) % 7 + 1) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timetable_fixtures::*;

    fn legacy_checksum(times: &[u16]) -> u32 {
        times.iter().enumerate().fold(0u64, |acc, (k, &v)| {
            (acc + (k as u64 + 1) * v as u64) % 4_294_967_296
        }) as u32
    }

    #[test]
    fn night_line_matches_legacy_decoder() {
        let d = decode_times(NIGHT_LINE, NIGHT_STOPS).unwrap();
        assert_eq!(d.trips, NIGHT_TRIPS);
        assert_eq!(d.times, NIGHT_TIMES);
        assert_eq!(legacy_checksum(&d.times), NIGHT_CHECKSUM);
        assert_eq!(d.valid_from, NIGHT_VALID_FROM);
        assert_eq!(d.valid_to, NIGHT_VALID_TO);
        let masks: Vec<u8> = NIGHT_WORKDAYS.iter().map(|w| weekday_mask(w)).collect();
        assert_eq!(d.workdays, masks);
        // after-midnight times survive (service day > 24:00)
        assert!(d.times.iter().any(|&m| m >= 1440));
    }

    #[test]
    fn tram_line_matches_legacy_decoder() {
        let d = decode_times(T3_LINE, T3_STOPS).unwrap();
        assert_eq!(d.trips, T3_TRIPS);
        assert_eq!(legacy_checksum(&d.times), T3_CHECKSUM);
        assert_eq!(d.valid_from, T3_VALID_FROM);
        assert_eq!(d.valid_to, T3_VALID_TO);
        let masks: Vec<u8> = T3_WORKDAYS.iter().map(|w| weekday_mask(w)).collect();
        assert_eq!(d.workdays, masks);
        for &(stop, trip, minutes) in T3_SPOT {
            assert_eq!(d.time(stop, trip), Some(minutes), "stop {stop} trip {trip}");
        }
    }

    #[test]
    fn tram_trip_matches_the_legacy_screen() {
        // legacy mobile page, Tondi - Kadriorg, Wednesday 07:28 trip
        let d = decode_times(T3_LINE, T3_STOPS).unwrap();
        let wednesday = 3u8;
        let trip = (0..d.trips)
            .find(|&t| d.time(0, t) == Some(448) && d.workdays[t] & (1 << (wednesday - 1)) != 0)
            .unwrap();
        let minutes: Vec<u16> = (0..T3_STOPS).map(|s| d.time(s, trip).unwrap()).collect();
        assert_eq!(
            minutes,
            [448, 449, 450, 454, 456, 458, 460, 463, 466, 468, 469]
        );
    }

    #[test]
    fn polyline_lines_are_rejected() {
        assert!(decode_times("wwriJ{z}uClAd@^RLDL?NELGTOLYd@", 3).is_none());
    }

    #[test]
    fn day_numbers_and_weekdays() {
        assert_eq!(iso_weekday(0), 4); // 1970-01-01, Thursday
        assert_eq!(iso_weekday(20761), 3); // 2026-11-04, Wednesday
        assert_eq!(iso_weekday(20762), 4);
    }

    const ROUTES: &str = "\u{feff}RouteNum;Authority;City;Transport;Operator;ValidityPeriods;SpecialDates;RouteTag;RouteType;Commercial;RouteName;Weekdays;Streets;RouteStops\r\n\
1;SpecialDates;;;;20811,1,,6;;;;;;;;\r\n\
2;;;;;20762;;;;;;;;\r\n\
;;;;;20985,1,,,;;;;;;;;\r\n\
7 (05.11);Tallinna TA;tallinna-linn;bus;Op;20758,,,,,,;1,7;;a-b;A;Seli - Sõjamäe;4z;;S1,S2,S3\r\n\
+600,+10,,20762,,0,,4,,1,,1,,\r\n\
;;;;;;;;b-a;A;Sõjamäe - Seli;4z;;S3,S2,S1\r\n\
+600,+10,,20762,,0,,4,,1,,1,,\r\n\
8;;;tram;;;2,0;;a-b;A;A - B;12345z;;S1,S2\r\n\
+480,,20000,,0,,12345,,1,,\r\n\
;;;;;;;;b-a;A;B - A;12345z;;S2,S1\r\n\
+480,,20000,,0,,12345,,1,,\r\n";

    fn index() -> TimetableIndex {
        TimetableIndex::build(Rc::new(ROUTES.as_bytes().to_vec()))
    }

    #[test]
    fn index_carries_number_and_type_forward() {
        let idx = index();
        let seen: Vec<_> = idx
            .variants
            .iter()
            .map(|v| (v.route_type.as_str(), v.number.as_str(), v.dir.as_str()))
            .collect();
        assert_eq!(
            seen,
            [
                ("bus", "7", "a-b"),
                ("bus", "7", "b-a"),
                ("tram", "8", "a-b"),
                ("tram", "8", "b-a"),
            ]
        );
        assert_eq!(idx.variants[0].name, "Seli - Sõjamäe");
        assert_eq!(idx.variants[0].stops, ["S1", "S2", "S3"]);
    }

    #[test]
    fn special_day_sets_override_the_weekday() {
        let idx = index();
        let seven = &idx.variants[0]; // special "1,7"
        let eight = &idx.variants[2]; // special "2,0"
        // set 1 = 20811, 20812, 20813, 20819
        assert_eq!(idx.service_weekday(seven, 20812), Some(7));
        assert_eq!(idx.service_weekday(seven, 20819), Some(7));
        // outside the set: real weekday (20761 is a Wednesday)
        assert_eq!(idx.service_weekday(seven, 20761), Some(3));
        // set 2 = day 20762 only, weekday "0" means no service
        assert_eq!(idx.service_weekday(eight, 20762), None);
        assert_eq!(idx.service_weekday(eight, 20763), Some(5));
    }

    #[test]
    fn variant_times_decode_lazily_and_respect_validity() {
        let idx = index();
        let d = idx.decode(&idx.variants[0]).unwrap();
        assert_eq!((d.trips, d.stops), (2, 3));
        let stops = |trip| [d.time(0, trip), d.time(1, trip), d.time(2, trip)];
        assert_eq!(stops(0), [Some(600), Some(601), Some(602)]);
        assert_eq!(stops(1), [Some(610), Some(611), Some(612)]);
        // valid_from 20762, open ended, Thursday only (digit 4)
        assert!(d.runs_on(0, 20762, 4));
        assert!(d.runs_on(0, 20763, 4));
        assert!(!d.runs_on(0, 20761, 4)); // before the dated variant starts
        assert!(!d.runs_on(0, 20762, 5)); // wrong weekday
    }
}
