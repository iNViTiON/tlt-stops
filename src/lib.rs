mod caches;
mod models;
mod reverse;
mod services;
mod str_utils;
mod timetable;
mod trip;
#[cfg(test)]
mod timetable_fixtures;

use crate::caches::*;
use crate::models::*;
use crate::services::*;
use crate::str_utils::splits_commas;
use crate::timetable::base_number;
use crate::trip::{Classified, Phase, Row, StopKind, TripResponse, TripStop};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use utoipa::OpenApi;
use worker::*;

#[derive(OpenApi)]
#[openapi(
    info(
        title = "TLT Stops API",
        version = "0.1.0",
        description = "API for Tallinn public transport stops and routes information"
    ),
    paths(
        health_check,
        get_types,
        get_routes_by_type,
        get_directions_by_route_type_number,
        get_stops_by_route_type_number_direction,
        get_stop_arrivals,
        get_reverse_stops,
        get_trip,
    ),
    components(schemas(
        HealthStatus,
        StopResponse,
        PostArrivalsResponse,
        StopArrivals,
        StopArrival,
        Arrival,
        ReverseResponse,
        LineReverse,
        ReverseStop,
        TripResponse,
        TripStop,
        Classified,
        StopKind,
        Phase
    ))
)]
struct ApiDoc;

macro_rules! get_require_param {
    ($ctx:expr, $name:literal) => {{
        match $ctx.param($name) {
            Some(s) if !s.is_empty() => s,
            _ => return Response::error(concat!("missing ", $name, " query param"), 400),
        }
    }};
}

pub enum HttpResponseError {
    Worker(worker::Error),
    Upstream(ParsingUpstreamError),
}
impl From<worker::Error> for HttpResponseError {
    fn from(error: worker::Error) -> Self {
        HttpResponseError::Worker(error)
    }
}
impl From<ParsingUpstreamError> for HttpResponseError {
    fn from(error: ParsingUpstreamError) -> Self {
        HttpResponseError::Upstream(error)
    }
}
impl From<ParsingUpstreamError> for worker::Error {
    fn from(error: ParsingUpstreamError) -> Self {
        match error {
            ParsingUpstreamError::Http(e) => worker::Error::Json((e.to_string(), 502)),
            ParsingUpstreamError::Utf8 => {
                worker::Error::RustError("UTF-8 parsing error".to_string())
            }
            ParsingUpstreamError::Error(msg) => worker::Error::Json((msg, 500)),
        }
    }
}

impl From<RequestError> for worker::Error {
    fn from(error: RequestError) -> Self {
        match error {
            RequestError::MissingParameter(msg) | RequestError::InvalidParameter(msg) => {
                worker::Error::Json((msg, 400))
            }
        }
    }
}

#[event(fetch)]
async fn fetch(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    Router::new()
        .get("/api/health", health_check)
        .get("/api/openapi.json", openapi_spec)
        .get_async("/api/types", get_types)
        .get_async("/api/types/:type/routes", get_routes_by_type)
        .get_async(
            "/api/types/:type/routes/:number/directions",
            get_directions_by_route_type_number,
        )
        .get_async(
            "/api/types/:type/routes/:number/directions/:direction/stops",
            get_stops_by_route_type_number_direction,
        )
        .get_async("/api/arrivals", get_stop_arrivals)
        .get_async("/api/reverse", get_reverse_stops)
        .get_async("/api/trip", get_trip)
        .run(req, env)
        .await
}

/// Serves the OpenAPI specification
fn openapi_spec(_req: Request, _ctx: RouteContext<()>) -> Result<Response> {
    let openapi = ApiDoc::openapi();
    Response::from_json(&openapi)
}

#[derive(Serialize, utoipa::ToSchema)]
#[schema(example = json!({
    "status": "healthy",
    "timestamp": "2025-10-20T12:00:00Z",
    "version": "0.1.0"
}))]
struct HealthStatus {
    #[schema(example = "healthy")]
    status: &'static str,
    #[schema(example = "2025-10-20T12:00:00Z")]
    timestamp: String,
    #[schema(example = "0.1.0")]
    version: &'static str,
}

/// Health check endpoint
///
/// Returns the current status of the API service
#[utoipa::path(
    get,
    path = "/api/health",
    responses(
        (status = 200, description = "Service is healthy", body = HealthStatus)
    ),
    tag = "Health"
)]
fn health_check(_req: Request, _ctx: RouteContext<()>) -> Result<Response> {
    Response::from_json(&HealthStatus {
        status: "healthy",
        timestamp: chrono::Utc::now().to_rfc3339(),
        version: env!("CARGO_PKG_VERSION"),
    })
}

/// Get all transport types
///
/// Returns a list of all available transport types (e.g., bus, tram, trol)
#[utoipa::path(
    get,
    path = "/api/types",
    responses(
        (status = 200, description = "List of transport types", body = Vec<String>,
         example = json!(["bus", "tram", "trol"]))
    ),
    tag = "Routes"
)]
async fn get_types(_req: Request, _ctx: RouteContext<()>) -> Result<Response> {
    let cache = Caches::get_cache();
    let from_cache = cache.types.get();
    let types = match from_cache {
        Some(types) => types,
        None => {
            let service = TransportService::get_service();
            let mut types = service
                .get_types()
                .await?
                .into_iter()
                .collect::<Vec<String>>();
            types.sort_unstable();
            let types = Rc::new(types);
            cache.types.set(types.clone()).ok();
            types
        }
    };
    Response::from_json(&types)
}

/// Get routes by transport type
///
/// Returns a list of all route numbers for the specified transport type
#[utoipa::path(
    get,
    path = "/api/types/{type}/routes",
    params(
        ("type" = String, Path, description = "Transport type (e.g., bus, tram)", example = "bus")
    ),
    responses(
        (status = 200, description = "List of route numbers", body = Vec<String>,
         example = json!(["1", "2", "3"])),
        (status = 404, description = "Transport type not found")
    ),
    tag = "Routes"
)]
async fn get_routes_by_type(_req: Request, ctx: RouteContext<()>) -> Result<Response> {
    let route_type = get_require_param!(ctx, "type");
    let service = TransportService::get_service();
    let route_map = service.get_route_map().await?;
    let routes = route_map.get(route_type);
    match routes {
        Some(routes) => {
            let mut routes = routes.keys().collect::<Vec<&String>>();
            routes.sort_unstable_by(|a, b| natural_cmp(a, b));
            Response::from_json(&routes)
        }
        None => Response::error("type not found", 404),
    }
}

/// Get directions for a specific route
///
/// Returns a list of all direction names for the specified route
#[utoipa::path(
    get,
    path = "/api/types/{type}/routes/{number}/directions",
    params(
        ("type" = String, Path, description = "Transport type", example = "bus"),
        ("number" = String, Path, description = "Route number", example = "1")
    ),
    responses(
        (status = 200, description = "List of direction names", body = Vec<String>,
         example = json!(["Kopli", "Linnahall"])),
        (status = 404, description = "Transport type or route not found")
    ),
    tag = "Routes"
)]
async fn get_directions_by_route_type_number(
    _req: Request,
    ctx: RouteContext<()>,
) -> Result<Response> {
    let route_type = get_require_param!(ctx, "type");
    let route_number = get_require_param!(ctx, "number");

    let service = TransportService::get_service();
    let route_map = service.get_route_map().await?;

    let routes = match route_map.get(route_type) {
        Some(routes) => routes,
        None => return Response::error("type not found", 404),
    };

    let route = match routes.get(route_number) {
        Some(route) => route,
        None => return Response::error("route number not found", 404),
    };

    let mut directions: Vec<&str> = route.directions.keys().map(|s| s.as_str()).collect();
    directions.sort_unstable();

    Response::from_json(&directions)
}

/// Get stops for a specific route and direction
///
/// Returns a list of stop IDs and names for the specified route and direction
#[utoipa::path(
    get,
    path = "/api/types/{type}/routes/{number}/directions/{direction}/stops",
    params(
        ("type" = String, Path, description = "Transport type", example = "bus"),
        ("number" = String, Path, description = "Route number", example = "1"),
        ("direction" = String, Path, description = "Direction name (URL encoded)", example = "Kopli")
    ),
    responses(
        (status = 200, description = "List of stops with IDs and names", body = Vec<StopResponse>,
         example = json!([["1001", "Stop Name 1"], ["1002", "Stop Name 2"]])),
        (status = 400, description = "Invalid direction parameter"),
        (status = 404, description = "Transport type, route, or direction not found")
    ),
    tag = "Stops"
)]
async fn get_stops_by_route_type_number_direction(
    _req: Request,
    ctx: RouteContext<()>,
) -> Result<Response> {
    let route_type = get_require_param!(ctx, "type");
    let route_number = get_require_param!(ctx, "number");
    let direction_raw = get_require_param!(ctx, "direction");

    let service = TransportService::get_service();
    let route_map = service.get_route_map().await?;

    let routes = match route_map.get(route_type) {
        Some(routes) => routes,
        None => return Response::error("type not found", 404),
    };

    let route = match routes.get(route_number) {
        Some(route) => route,
        None => return Response::error("route number not found", 404),
    };

    let direction = match urlencoding::decode(direction_raw) {
        Ok(direction) if !direction.is_empty() => direction.to_string(),
        _ => return Response::error("invalid direction", 400),
    };

    let stops = match route.directions.get(&direction) {
        Some(stops) => stops,
        None => return Response::error("direction not found", 404),
    };

    let mut stops_data = Vec::with_capacity(stops.len());
    for stop_id in stops {
        let stop_name = service
            .get_stop_name_by_id_async(stop_id)
            .await
            .unwrap_or_else(|| Rc::new("Can't resolve stop name".to_string()));
        stops_data.push((stop_id, stop_name));
    }

    Response::from_json(&stops_data)
}

/// Get arrival times for specific stops
///
/// Returns real-time arrival information for the requested stops
#[utoipa::path(
    get,
    path = "/api/arrivals",
    params(
        ("stops" = String, Query, description = "Comma-separated list of stop IDs (max 5)", example = "1001,1002,1003"),
    ),
    responses(
        (status = 200, description = "Arrival times for requested stops", body = PostArrivalsResponse),
        (status = 400, description = "Invalid request - no stops provided or too many stops (max 5)"),
        (status = 500, description = "Internal server error")
    ),
    tag = "Arrivals"
)]
async fn get_stop_arrivals(req: Request, _ctx: RouteContext<()>) -> Result<Response> {
    let stops_param = req.url()?;
    let stops_param = stops_param
        .query_pairs()
        .find_map(|(k, v)| {
            if k == "stops" && !v.is_empty() {
                return Some(v);
            }
            None
        })
        .ok_or(RequestError::MissingParameter(String::from(
            "missing stops query parameter",
        )))?;
    let stops_request = splits_commas(stops_param.as_bytes()).map_err(|_| {
        RequestError::InvalidParameter(String::from("invalid stops query parameter"))
    })?;
    {
        let stop_count = stops_request.len();
        if !(1..=5).contains(&stop_count) {
            return Response::error("invalid number of stops provided (1-5)", 400);
        }
    }
    let service = TransportService::get_service();
    let stop_map = service.get_stop_map().await?;
    let arrivals_cache = &Caches::get_cache().stop_arrival;
    let mut stop_states: Vec<StopArrivalState> = stops_request
        .into_iter()
        .map(StopId)
        .map(StopArrivalState::StopId)
        .map(|state| match state {
            StopArrivalState::StopId(stop_id) => stop_id.validate(&stop_map),
            other => other,
        })
        .map(|state| match state {
            StopArrivalState::Valid(valid_stop_id) => {
                valid_stop_id.fetch_arrivals_from_cache(arrivals_cache)
            }
            other => other,
        })
        .collect();
    let missing_caches = stop_states
        .iter()
        .filter_map(|state| match state {
            StopArrivalState::Valid(stop) => Some(stop.data.siri_id.to_string()),
            _ => None,
        })
        .collect::<HashSet<String>>()
        .into_iter()
        .collect::<Vec<String>>();
    if !missing_caches.is_empty() {
        service.update_stops_arrival_cache(&missing_caches).await?;
        stop_states = stop_states
            .into_iter()
            .map(|state| match state {
                StopArrivalState::Valid(valid_stop_id) => {
                    valid_stop_id.fetch_arrivals_from_cache(arrivals_cache)
                }
                other => other,
            })
            .collect();
    }
    let stop_arrivals = stop_states
        .into_iter()
        .map(|state| match state {
            StopArrivalState::Ready(ready_stop_arrivals) => Ok(Some(ready_stop_arrivals.0)),
            StopArrivalState::Valid(stop_data) => {
                let stop_arrival = StopArrivals {
                    id: stop_data.data.siri_id.to_string(),
                    name: stop_data.data.name.to_string(),
                    arrivals: HashMap::new(),
                };
                Ok(Some(Rc::new(stop_arrival)))
            }
            StopArrivalState::Invalid => Ok(None),
            StopArrivalState::StopId(_) => Err(ParsingUpstreamError::Error(
                "unreachable state: StopId after validation".to_string(),
            )),
        })
        .collect::<core::result::Result<Vec<Option<Rc<StopArrivals>>>, ParsingUpstreamError>>()
        .map(|stops| PostArrivalsResponse { stops });
    Response::from_json(&stop_arrivals?)
}

/// Lines one request may ask about. No stop is served by nearly this many.
const MAX_REVERSE_LINES: usize = 40;

/// Find the reverse stop of lines serving a stop
///
/// For each line, returns the direction serving the stop and the stop with the
/// same name going the other way
#[utoipa::path(
    get,
    path = "/api/reverse",
    params(
        ("stop" = String, Query, description = "Stop ID", example = "1001"),
        ("lines" = String, Query, description = "Comma-separated `type-route` pairs", example = "bus-1,bus-18"),
        ("direction" = Option<String>, Query, description = "Direction being viewed, picked from the route data if omitted")
    ),
    responses(
        (status = 200, description = "Direction and reverse stop per line", body = ReverseResponse),
        (status = 400, description = "Missing parameter or too many lines")
    ),
    tag = "Stops"
)]
async fn get_reverse_stops(req: Request, _ctx: RouteContext<()>) -> Result<Response> {
    let url = req.url()?;
    let query: HashMap<_, _> = url.query_pairs().collect();
    let param = |name: &str| query.get(name).filter(|value| !value.is_empty());
    let (Some(stop_id), Some(lines)) = (param("stop"), param("lines")) else {
        return Response::error("missing stop or lines query parameter", 400);
    };
    let lines: Vec<&str> = lines.split(',').collect();
    if lines.len() > MAX_REVERSE_LINES {
        return Response::error("too many lines", 400);
    }
    let direction = param("direction").map(|value| value.as_ref());

    let service = TransportService::get_service();
    let route_map = service.get_route_map().await?;
    let stop_map = service.get_stop_map().await?;

    let lines = lines
        .into_iter()
        .map(|line| {
            let (route_type, route) = line.split_once('-').unwrap_or((line, ""));
            let located = route_map
                .get(route_type)
                .and_then(|routes| routes.get(route))
                .map(|group| reverse::locate(&group.directions, &stop_map, stop_id, direction))
                .unwrap_or_default();
            LineReverse {
                r#type: route_type.to_string(),
                route: route.to_string(),
                direction: located.direction,
                reverse: located.reverse,
            }
        })
        .collect();

    let mut response = Response::from_json(&ReverseResponse { lines })?;
    // Route data changes at most a few times a day.
    response
        .headers_mut()
        .set("cache-control", "max-age=3600")?;
    Ok(response)
}

/// Get a trip with a time at every stop
///
/// Resolves the timetable trip a departure belongs to (from its scheduled time
/// at one stop) and merges live SIRI predictions into it. Stops SIRI has no
/// prediction for are estimated as timetable plus the closest earlier delay.
#[utoipa::path(
    get,
    path = "/api/trip",
    params(
        ("stop" = String, Query, description = "Stop the departure was tapped at (stop id or SIRI id)", example = "11302-1"),
        ("type" = String, Query, description = "Transport type", example = "tram"),
        ("route" = String, Query, description = "Route number", example = "T3"),
        ("at" = i64, Query, description = "Scheduled departure at `stop`, Unix epoch milliseconds (the `scheduled` field of an arrival)", example = 1786000000000i64),
        ("dir" = Option<String>, Query, description = "Route variant to pin, as returned in the response", example = "a-b"),
    ),
    responses(
        (status = 200, description = "The trip with a time at every stop", body = TripResponse),
        (status = 400, description = "Missing or invalid parameter"),
        (status = 404, description = "Unknown stop or no trip departs there at that time"),
        (status = 500, description = "Internal server error")
    ),
    tag = "Trips"
)]
async fn get_trip(req: Request, _ctx: RouteContext<()>) -> Result<Response> {
    let url = req.url()?;
    let param = |name: &str| {
        url.query_pairs()
            .find(|(key, value)| key == name && !value.is_empty())
            .map(|(_, value)| value.into_owned())
    };
    let (Some(stop), Some(route_type), Some(route), Some(at)) =
        (param("stop"), param("type"), param("route"), param("at"))
    else {
        return Response::error("stop, type, route and at query parameters are required", 400);
    };
    let Ok(at) = at.parse::<i64>() else {
        return Response::error("at must be epoch milliseconds", 400);
    };
    let dir = param("dir");

    let service = TransportService::get_service();
    let stop_map = service.get_stop_map().await?;
    let Some(tapped) = stop_map.get(&stop) else {
        return Response::error("stop not found", 404);
    };
    let index = service.get_timetable().await?;
    let Some(resolved) = crate::trip::resolve(
        &index,
        &tapped.id,
        &route_type,
        &route,
        at,
        dir.as_deref(),
    ) else {
        return Response::error("no trip departs there at that time", 404);
    };
    let Some(timetable) = resolved.timetable_ms() else {
        return Response::error("timetable is incomplete for this trip", 500);
    };

    let variant = resolved.variant;
    let stops: Vec<Option<Rc<StopData>>> = variant
        .stops
        .iter()
        .map(|id| stop_map.get(id).cloned())
        .collect();

    // One path for both pages: reuse the 9 s per-isolate arrivals cache and
    // fetch only what it lacks (chunked and concurrent inside the service).
    let arrivals_cache = &Caches::get_cache().stop_arrival;
    let missing: Vec<String> = stops
        .iter()
        .flatten()
        .filter(|stop| arrivals_cache.get(&stop.siri_id).is_none())
        .map(|stop| stop.siri_id.clone())
        .collect();
    service.update_stops_arrival_cache(&missing).await?;

    let number = base_number(&route);
    let rows: Vec<Option<Row>> = stops
        .iter()
        .zip(&timetable)
        .enumerate()
        .map(|(index, (stop, &timetable_ms))| {
            // SIRI lists departures only, so the last stop has no row for this
            // trip; any row there is the next trip leaving in the other direction.
            if index + 1 == variant.stops.len() {
                return None;
            }
            let arrivals = arrivals_cache.get(&stop.as_ref()?.siri_id)?;
            let by_number = arrivals.arrivals.get(route_type.as_str())?;
            crate::trip::pair_row(
                by_number
                    .iter()
                    .filter(|(candidate, _)| candidate.eq_ignore_ascii_case(number))
                    .flat_map(|(_, arrivals)| arrivals.iter()),
                &variant.name,
                timetable_ms,
            )
        })
        .collect();
    let (phase, states) = crate::trip::classify(&timetable, &rows);

    let stops = variant
        .stops
        .iter()
        .zip(&stops)
        .zip(timetable.iter().zip(states))
        .map(|((id, stop), (&timetable, state))| TripStop {
            id: id.clone(),
            name: stop
                .as_ref()
                .map(|stop| stop.name.to_string())
                .unwrap_or_else(|| "Can't resolve stop name".to_string()),
            timetable,
            state,
        })
        .collect();

    Response::from_json(&TripResponse {
        r#type: variant.route_type.clone(),
        route: variant.raw_number.clone(),
        dir: variant.dir.clone(),
        name: variant.name.clone(),
        stop_index: resolved.stop_index,
        phase,
        stops,
    })
}

/// Orders "2" < "10" < "T1" < "T10": digit runs compare as numbers, everything
/// else bytewise, so numbered routes come first and T-prefixed trams follow.
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    while let (Some(&x), Some(&y)) = (a.first(), b.first()) {
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let run = |s: &[u8]| s.iter().take_while(|c| c.is_ascii_digit()).count();
            let (la, lb) = (run(a), run(b));
            let (na, nb) = (&a[..la], &b[..lb]);
            let trim = |n: &[u8]| n.iter().skip_while(|&&c| c == b'0').copied().collect::<Vec<u8>>();
            let (ta, tb) = (trim(na), trim(nb));
            let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(&tb));
            if ord.is_ne() {
                return ord;
            }
            (a, b) = (&a[la..], &b[lb..]);
        } else {
            if x != y {
                return x.cmp(&y);
            }
            (a, b) = (&a[1..], &b[1..]);
        }
    }
    a.len().cmp(&b.len())
}

#[cfg(test)]
mod natural_cmp_tests {
    use super::natural_cmp;

    #[test]
    fn orders_numbers_then_t_trams() {
        let mut v = vec!["T10", "10", "T2", "2", "1", "T1", "100", "5A", "5"];
        v.sort_unstable_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["1", "2", "5", "5A", "10", "100", "T1", "T2", "T10"]);
    }
}
