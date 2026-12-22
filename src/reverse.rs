//! Finds the stop to board for the same line going the other way.
//!
//! Matching is by stop name, only within another direction of the same route.
//! Upstream has no "opposite of" field, so the direction is found by flipping
//! its name, or failing that by the order in which it passes shared stops.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::models::{ReverseStop, StopData};

/// Direction name to stop IDs in travel order, as in `RouteGroup::directions`.
type Directions = HashMap<String, Vec<String>>;
type StopMap = HashMap<String, Rc<StopData>>;

/// Night lines prefix every direction name with this.
const NIGHT_PREFIX: &str = "ÖÖ ";

/// Where a stop sits on a route, and the matching stop going back.
#[derive(Debug, Default, PartialEq)]
pub struct Located {
    pub direction: Option<String>,
    pub reverse: Option<ReverseStop>,
}

/// `direction` pins the direction the rider is looking at. Without it, one is
/// picked from those serving `stop_id`.
pub fn locate(
    directions: &Directions,
    stops: &StopMap,
    stop_id: &str,
    direction: Option<&str>,
) -> Located {
    let serving = serving_directions(directions, stop_id);
    let current = match direction {
        Some(wanted) => serving.iter().copied().find(|name| *name == wanted),
        None => serving.first().copied(),
    };
    let Some(current) = current else {
        return Located::default();
    };

    // A stop can sit on several variants of one direction. If the current one
    // has no way back, another variant might, as long as the result does not
    // head the same way the rider already is.
    let reverse = reverse_of(directions, stops, current, stop_id).or_else(|| {
        serving
            .iter()
            .filter(|name| **name != current)
            .filter_map(|name| reverse_of(directions, stops, name, stop_id))
            .find(|found| {
                found.direction != current
                    && !runs_same_way(&directions[current], &directions[&found.direction], stops)
            })
    });

    Located {
        direction: Some(current.to_string()),
        reverse,
    }
}

/// Directions listing the stop, best first: one that departs from it rather
/// than ends there, then the longest.
fn serving_directions<'a>(directions: &'a Directions, stop_id: &str) -> Vec<&'a str> {
    let mut serving: Vec<(&str, &Vec<String>)> = directions
        .iter()
        .filter(|(_, ids)| ids.iter().any(|id| id == stop_id))
        .map(|(name, ids)| (name.as_str(), ids))
        .collect();
    serving.sort_unstable_by_key(|(name, ids)| {
        let ends_here = ids.last().is_some_and(|id| id == stop_id);
        (ends_here, std::cmp::Reverse(ids.len()), *name)
    });
    serving.into_iter().map(|(name, _)| name).collect()
}

fn reverse_of(
    directions: &Directions,
    stops: &StopMap,
    current: &str,
    stop_id: &str,
) -> Option<ReverseStop> {
    by_flipped_name(directions, stops, current, stop_id)
        .or_else(|| by_stop_order(directions, stops, current, stop_id))
}

/// `A - B - C` is answered by `C - B - A`.
fn by_flipped_name(
    directions: &Directions,
    stops: &StopMap,
    current: &str,
    stop_id: &str,
) -> Option<ReverseStop> {
    let (night, mut parts) = name_parts(current);
    parts.reverse();
    let (name, ids) = sorted_others(directions, current)
        .into_iter()
        .find(|(name, _)| {
            let (other_night, other_parts) = name_parts(name);
            other_night == night && other_parts == parts
        })?;
    let at = same_named_stop(ids, stops, stop_id)?;
    Some(ReverseStop {
        direction: name.to_string(),
        stop: ids[at].clone(),
    })
}

/// Picks the direction that passes the most stops around this one in the
/// opposite order. It needs no exact mirror, a partial overlap is enough.
fn by_stop_order(
    directions: &Directions,
    stops: &StopMap,
    current: &str,
    stop_id: &str,
) -> Option<ReverseStop> {
    let ids = &directions[current];
    let at = ids.iter().position(|id| id == stop_id)?;
    let own_name = stop_name(stops, stop_id)?;
    let names_of = |ids: &[String]| -> HashSet<&str> {
        ids.iter()
            .filter_map(|id| stop_name(stops, id))
            .filter(|name| *name != own_name)
            .collect()
    };
    let before = names_of(&ids[..at]);
    let after = names_of(&ids[at + 1..]);

    let mut best: Option<(usize, ReverseStop)> = None;
    for (name, other) in sorted_others(directions, current) {
        let Some(found) = same_named_stop(other, stops, stop_id) else {
            continue;
        };
        let other_before = names_of(&other[..found]);
        let other_after = names_of(&other[found + 1..]);
        let opposite =
            before.intersection(&other_after).count() + after.intersection(&other_before).count();
        let same =
            before.intersection(&other_before).count() + after.intersection(&other_after).count();
        let margin = opposite.saturating_sub(same);
        if margin > best.as_ref().map_or(0, |(margin, _)| *margin) {
            best = Some((
                margin,
                ReverseStop {
                    direction: name.to_string(),
                    stop: other[found].clone(),
                },
            ));
        }
    }
    best.map(|(_, found)| found)
}

/// Every direction but the current one, in a stable order.
fn sorted_others<'a>(directions: &'a Directions, current: &str) -> Vec<(&'a str, &'a [String])> {
    let mut others: Vec<(&str, &[String])> = directions
        .iter()
        .filter(|(name, _)| *name != current)
        .map(|(name, ids)| (name.as_str(), ids.as_slice()))
        .collect();
    others.sort_unstable_by_key(|(name, _)| *name);
    others
}

/// Index in `ids` of another stop carrying the same name as `stop_id`. The
/// closest one wins when there are several.
fn same_named_stop(ids: &[String], stops: &StopMap, stop_id: &str) -> Option<usize> {
    let origin = stops.get(stop_id)?;
    ids.iter()
        .enumerate()
        .filter(|(_, id)| *id != stop_id)
        .filter_map(|(index, id)| stops.get(id).map(|stop| (index, stop)))
        .filter(|(_, stop)| stop.name == origin.name)
        .min_by_key(|(_, stop)| distance_squared(origin, stop))
        .map(|(index, _)| index)
}

/// Only for ranking nearby stops against each other.
fn distance_squared(a: &StopData, b: &StopData) -> i64 {
    let lat = i64::from(a.lat) - i64::from(b.lat);
    // A degree of longitude is about half a degree of latitude in Estonia.
    let lng = (i64::from(a.lng) - i64::from(b.lng)) / 2;
    lat * lat + lng * lng
}

/// Whether the stops two directions share mostly come in the same order.
fn runs_same_way(a: &[String], b: &[String], stops: &StopMap) -> bool {
    let positions: Vec<usize> = a
        .iter()
        .filter_map(|id| stop_name(stops, id))
        .filter_map(|name| b.iter().position(|id| stop_name(stops, id) == Some(name)))
        .collect();
    let forward = positions.windows(2).filter(|w| w[0] < w[1]).count();
    let backward = positions.windows(2).filter(|w| w[0] > w[1]).count();
    forward > backward
}

fn stop_name<'a>(stops: &'a StopMap, id: &str) -> Option<&'a str> {
    stops.get(id).map(|stop| stop.name.as_str())
}

/// Splits a direction name into its night flag and the places it lists. A
/// hyphen separates places only when spaced on at least one side, which keeps
/// names like `Väike-Õismäe` whole.
fn name_parts(direction: &str) -> (bool, Vec<&str>) {
    let (night, rest) = match direction.strip_prefix(NIGHT_PREFIX) {
        Some(rest) => (true, rest),
        None => (false, direction),
    };
    let mut parts = Vec::with_capacity(3);
    let mut start = 0;
    for (i, _) in rest.match_indices('-') {
        let spaced = rest[..i].ends_with(' ') || rest[i + 1..].starts_with(' ');
        if spaced {
            parts.push(rest[start..i].trim());
            start = i + 1;
        }
    }
    parts.push(rest[start..].trim());
    (night, parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(id, name, lat)`
    fn stop_map(stops: &[(&str, &str, i32)]) -> StopMap {
        stops
            .iter()
            .map(|(id, name, lat)| {
                let stop = StopData {
                    id: id.to_string(),
                    siri_id: id.to_string(),
                    name: Rc::new(name.to_string()),
                    lat: *lat,
                    lng: 0,
                };
                (id.to_string(), Rc::new(stop))
            })
            .collect()
    }

    fn directions(list: &[(&str, &[&str])]) -> Directions {
        list.iter()
            .map(|(name, ids)| {
                let ids = ids.iter().map(|id| id.to_string()).collect();
                (name.to_string(), ids)
            })
            .collect()
    }

    fn found(direction: &str, stop: &str) -> Option<ReverseStop> {
        Some(ReverseStop {
            direction: direction.to_string(),
            stop: stop.to_string(),
        })
    }

    /// Two platforms per name: `x1` going one way, `x2` the other.
    fn line() -> StopMap {
        stop_map(&[
            ("a1", "A", 0),
            ("b1", "B", 100),
            ("c1", "C", 200),
            ("a2", "A", 1),
            ("b2", "B", 101),
            ("c2", "C", 201),
            ("d1", "D", 300),
        ])
    }

    #[test]
    fn hyphens_inside_names_do_not_split() {
        assert_eq!(
            name_parts("ÖÖ Väike-Õismäe- Balti jaam"),
            (true, vec!["Väike-Õismäe", "Balti jaam"])
        );
    }

    #[test]
    fn flipped_name_with_via_point() {
        let dirs = directions(&[
            ("A - B - C", &["a1", "b1", "c1"]),
            ("C - B - A", &["c2", "b2", "a2"]),
        ]);
        let located = locate(&dirs, &line(), "b1", None);
        assert_eq!(located.direction.as_deref(), Some("A - B - C"));
        assert_eq!(located.reverse, found("C - B - A", "b2"));
    }

    #[test]
    fn night_line_only_flips_to_night_line() {
        let dirs = directions(&[
            ("ÖÖ A - C", &["a1", "b1", "c1"]),
            ("ÖÖ C- A", &["c2", "b2", "a2"]),
        ]);
        let located = locate(&dirs, &line(), "b1", None);
        assert_eq!(located.reverse, found("ÖÖ C- A", "b2"));
    }

    #[test]
    fn stop_order_finds_a_direction_without_a_mirrored_name() {
        let dirs = directions(&[
            ("A - C", &["a1", "b1", "c1"]),
            ("Elsewhere - A", &["c2", "b2", "a2"]),
        ]);
        let located = locate(&dirs, &line(), "b1", None);
        assert_eq!(located.reverse, found("Elsewhere - A", "b2"));
    }

    #[test]
    fn a_variant_heading_the_same_way_is_not_a_reverse() {
        let dirs = directions(&[
            ("A - C", &["a1", "b1", "c1"]),
            ("A - D", &["a2", "b2", "c2", "d1"]),
        ]);
        assert_eq!(locate(&dirs, &line(), "b1", None).reverse, None);
    }

    #[test]
    fn a_differently_named_stop_is_never_picked() {
        let dirs = directions(&[("A - C", &["a1", "b1", "c1"]), ("C - A", &["c2", "a2"])]);
        assert_eq!(locate(&dirs, &line(), "b1", None).reverse, None);
    }

    #[test]
    fn the_current_stop_is_never_the_reverse() {
        // one platform serves both ways at the terminus
        let dirs = directions(&[
            ("A - C", &["a1", "b1", "c1"]),
            ("C - A", &["c1", "b2", "a2"]),
        ]);
        let located = locate(&dirs, &line(), "c1", None);
        assert_eq!(located.reverse, None);
    }

    #[test]
    fn closest_of_two_same_named_stops_wins() {
        let stops = stop_map(&[
            ("a1", "A", 0),
            ("b1", "B", 100),
            ("far", "B", 900),
            ("near", "B", 110),
            ("a2", "A", 1),
        ]);
        let dirs = directions(&[("A - B", &["a1", "b1"]), ("B - A", &["far", "near", "a2"])]);
        let located = locate(&dirs, &stops, "b1", None);
        assert_eq!(located.reverse, found("B - A", "near"));
    }

    #[test]
    fn prefers_a_direction_that_departs_from_the_stop() {
        let dirs = directions(&[("D - A - B", &["d1", "a2", "b1"]), ("B - C", &["b1", "c1"])]);
        let located = locate(&dirs, &line(), "b1", None);
        assert_eq!(located.direction.as_deref(), Some("B - C"));
    }

    #[test]
    fn falls_back_to_another_variant_for_the_way_back() {
        // the longer variant has no mirror, the shorter one does
        let dirs = directions(&[
            ("B - D", &["a1", "b1", "d1"]),
            ("A - C", &["a1", "b1"]),
            ("C - A", &["c2", "b2", "a2"]),
        ]);
        let stops = stop_map(&[
            ("a1", "A", 0),
            ("b1", "B", 100),
            ("b2", "B", 101),
            ("a2", "X", 1),
            ("c2", "C", 201),
            ("d1", "D", 300),
        ]);
        let located = locate(&dirs, &stops, "b1", Some("B - D"));
        assert_eq!(located.direction.as_deref(), Some("B - D"));
        assert_eq!(located.reverse, found("C - A", "b2"));
    }

    #[test]
    fn unknown_direction_or_stop_locates_nothing() {
        let dirs = directions(&[("A - C", &["a1", "b1", "c1"])]);
        assert_eq!(
            locate(&dirs, &line(), "b1", Some("C - A")),
            Located::default()
        );
        assert_eq!(locate(&dirs, &line(), "zz", None), Located::default());
    }
}
