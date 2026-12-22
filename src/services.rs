use crate::Caches;
use crate::models::*;
use crate::str_utils::*;
use crate::timetable::TimetableIndex;

use futures::TryStreamExt;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::str::Utf8Error;
use std::string::FromUtf8Error;
use std::sync::OnceLock;
use worker::ByteStream;
use worker::send::SendWrapper;

/// SIRI answers with only its header line — no error — when a request names
/// more than this many stops, so every call is split into chunks of this size.
const SIRI_MAX_STOPS: usize = 15;

pub static SERVICE: OnceLock<SendWrapper<TransportService>> = OnceLock::new();

#[derive(Debug)]
pub enum ParsingUpstreamError {
    Http(worker::Error),
    Utf8,
    Error(String),
}

impl From<worker::Error> for ParsingUpstreamError {
    fn from(err: worker::Error) -> Self {
        ParsingUpstreamError::Http(err)
    }
}

impl From<FromUtf8Error> for ParsingUpstreamError {
    fn from(_err: FromUtf8Error) -> Self {
        ParsingUpstreamError::Utf8
    }
}

impl From<Utf8Error> for ParsingUpstreamError {
    fn from(_err: Utf8Error) -> Self {
        ParsingUpstreamError::Utf8
    }
}

pub struct TransportService {}

impl TransportService {
    pub fn get_service() -> &'static SendWrapper<TransportService> {
        SERVICE.get_or_init(|| SendWrapper::new(TransportService::new()))
    }

    pub fn new() -> Self {
        Self {}
    }

    async fn get_routes_stream() -> worker::Result<ByteStream> {
        let uri = "https://transport.tallinn.ee/data/routes.txt";
        let req_init = worker::RequestInit {
            method: worker::Method::Get,
            cf: worker::CfProperties {
                cache_ttl: Some(3600),
                ..Default::default()
            },
            ..Default::default()
        };
        let req = worker::Request::new_with_init(uri, &req_init)?;
        let mut res = worker::Fetch::Request(req).send().await?;
        res.stream()
    }

    async fn get_stops_stream() -> worker::Result<ByteStream> {
        let uri = "https://transport.tallinn.ee/data/stops.txt";
        let req_init = worker::RequestInit {
            method: worker::Method::Get,
            cf: worker::CfProperties {
                cache_ttl: Some(3600),
                ..Default::default()
            },
            ..Default::default()
        };
        let req = worker::Request::new_with_init(uri, &req_init)?;
        let mut res = worker::Fetch::Request(req).send().await?;
        res.stream()
    }

    async fn get_stops_arrivals(&self, stop_siri_ids: &[String]) -> worker::Result<String> {
        let uri = format!(
            "https://transport.tallinn.ee/siri-stop-departures.php?stopid={}",
            stop_siri_ids.join(",")
        );
        let req_init = worker::RequestInit {
            method: worker::Method::Get,
            cf: worker::CfProperties {
                cache_ttl: Some(120),
                ..Default::default()
            },
            ..Default::default()
        };
        let req = worker::Request::new_with_init(&uri, &req_init)?;
        let mut res = worker::Fetch::Request(req).send().await?;
        res.text().await
    }

    /// Fetches and caches arrivals for any number of SIRI stop ids: duplicates
    /// are dropped, the rest goes upstream in chunks of `SIRI_MAX_STOPS` run
    /// concurrently. A stop SIRI has no departures for is simply absent from
    /// the response, so it is cached as empty — otherwise it would be fetched
    /// again on every poll.
    pub async fn update_stops_arrival_cache(
        &self,
        stop_siri_ids: &[String],
    ) -> core::result::Result<(), ParsingUpstreamError> {
        let mut seen = HashSet::with_capacity(stop_siri_ids.len());
        let ids: Vec<String> = stop_siri_ids
            .iter()
            .filter(|id| !id.is_empty() && seen.insert(id.as_str()))
            .cloned()
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        let chunks: Vec<&[String]> = ids.chunks(SIRI_MAX_STOPS).collect();
        let responses =
            futures::future::join_all(chunks.iter().map(|chunk| self.get_stops_arrivals(chunk)))
                .await;
        let stop_map = self.get_stop_map().await?;
        let cache = Caches::get_cache();
        let stop_arrival_cache = &cache.stop_arrival;
        // One clock read and one timezone lookup for the whole batch.
        let anchor = DayAnchor::now();
        for (chunk, response) in chunks.iter().zip(responses) {
            let arrivals_raw = response?;
            let mut returned = HashSet::new();
            let stop_arrivals = split_arrival_by_stops(arrivals_raw.as_bytes()).flat_map(
                |stop_arrival_raw| {
                    self::extract_arrival_stop_data_from_line(stop_arrival_raw, &stop_map, anchor)
                },
            );
            for stop_arrival in stop_arrivals {
                let stop_arrival = Rc::new(stop_arrival?);
                returned.insert(stop_arrival.id.clone());
                stop_arrival_cache.set(stop_arrival.id.clone(), stop_arrival).ok();
            }
            for id in chunk.iter().filter(|id| !returned.contains(*id)) {
                let empty = StopArrivals {
                    id: id.clone(),
                    name: TransportService::get_stop_name_by_id(id, &stop_map)
                        .map(|name| name.to_string())
                        .unwrap_or_default(),
                    arrivals: HashMap::new(),
                };
                stop_arrival_cache.set(id.clone(), Rc::new(empty)).ok();
            }
        }
        Ok(())
    }

    /// Raw `routes.txt`, shared with the route map parser through the same
    /// cache entry.
    async fn get_routes_raw(&self) -> worker::Result<Rc<Vec<u8>>> {
        let cache = Caches::get_cache();
        if let Some(raw) = cache.routes_raw.get() {
            return Ok(raw);
        }
        let req_init = worker::RequestInit {
            method: worker::Method::Get,
            cf: worker::CfProperties {
                cache_ttl: Some(3600),
                ..Default::default()
            },
            ..Default::default()
        };
        let req = worker::Request::new_with_init(
            "https://transport.tallinn.ee/data/routes.txt",
            &req_init,
        )?;
        let mut res = worker::Fetch::Request(req).send().await?;
        let raw = Rc::new(res.bytes().await?);
        cache.routes_raw.set(Rc::clone(&raw)).ok();
        Ok(raw)
    }

    /// Route variants plus their timetables, indexed once per cache lifetime.
    pub async fn get_timetable(&self) -> worker::Result<Rc<TimetableIndex>> {
        let cache = Caches::get_cache();
        if let Some(index) = cache.timetable.get() {
            return Ok(index);
        }
        let index = Rc::new(TimetableIndex::build(self.get_routes_raw().await?));
        cache.timetable.set(Rc::clone(&index)).ok();
        Ok(index)
    }

    pub async fn get_types(&self) -> Result<HashSet<String>, ParsingUpstreamError> {
        let cache = Caches::get_cache();
        let from_cache = cache.routes_raw.get();

        let (buf, type_set) = match from_cache {
            Some(cache) => {
                let (type_set, _, _) =
                    extract_type_from_buffer(&cache[..], HashSet::with_capacity(5), 0usize, false)
                        .await?;
                (None, type_set)
            }
            None => {
                let reader = Self::get_routes_stream().await?;
                let (mut buf, type_set, _, _) = reader
                    .try_fold(
                        (
                            Vec::with_capacity(128 * 1024),
                            HashSet::with_capacity(5),
                            0usize,
                            false,
                        ),
                        extract_type_from_buffer_fold,
                    )
                    .await?;
                buf.shrink_to_fit();
                (Some(buf), type_set)
            }
        };

        if let Some(buf) = buf {
            cache.routes_raw.set(Rc::new(buf)).ok();
        }

        Ok(type_set)
    }

    pub async fn get_route_map(
        &self,
    ) -> Result<HashMap<String, HashMap<String, RouteGroup>>, ParsingUpstreamError> {
        let cache = Caches::get_cache();
        let from_cache = cache.routes_raw.get();

        let (buf, route_map) = match from_cache {
            Some(cache) => {
                let (route_map, _, _, _) = extract_route_data_from_buffer(
                    &cache[..],
                    HashMap::new(),
                    LastRouteData::default(),
                    0usize,
                    false,
                )
                .await?;
                (None, route_map)
            }
            None => {
                let reader = Self::get_routes_stream().await?;
                let (mut buf, route_map, _, _, _) = reader
                    .try_fold(
                        (
                            Vec::with_capacity(128 * 1024),
                            HashMap::<String, HashMap<String, RouteGroup>>::new(),
                            LastRouteData::default(),
                            0usize,
                            false,
                        ),
                        extract_route_data_from_buffer_fold,
                    )
                    .await?;
                buf.shrink_to_fit();
                (Some(buf), route_map)
            }
        };

        if let Some(buf) = buf {
            cache.routes_raw.set(Rc::new(buf)).ok();
        }

        Ok(route_map)
    }

    pub async fn get_stop_map(
        &self,
    ) -> Result<Rc<HashMap<String, Rc<StopData>>>, ParsingUpstreamError> {
        let cache = Caches::get_cache();

        let from_cache = cache.stop_map.get();
        if let Some(stop_map) = from_cache {
            return Ok(stop_map);
        }

        let from_cache = cache.stops_raw.get();

        let (buf, stop_map) = match from_cache {
            Some(cache) => {
                let (stop_map, _, _, _) =
                    extract_stop_data_from_buffer(&cache[..], HashMap::new(), None, 0usize, false)
                        .await?;
                (None, stop_map)
            }
            None => {
                let reader = Self::get_stops_stream().await?;
                let (mut buf, stop_map, _, _, _) = reader
                    .try_fold(
                        (
                            Vec::with_capacity(90 * 1024),
                            HashMap::<String, Rc<StopData>>::new(),
                            None,
                            0usize,
                            false,
                        ),
                        extract_stop_data_from_buffer_fold,
                    )
                    .await?;
                buf.shrink_to_fit();
                (Some(buf), stop_map)
            }
        };

        if let Some(buf) = buf {
            cache.stops_raw.set(Rc::new(buf)).ok();
        }

        let stop_map = Rc::new(stop_map);
        cache.stop_map.set(Rc::clone(&stop_map)).ok();

        Ok(stop_map)
    }

    #[inline(always)]
    pub async fn get_stop_name_by_id_async(&self, stop_id: &str) -> Option<Rc<String>> {
        let stop_map = self.get_stop_map().await.ok()?;
        TransportService::get_stop_name_by_id(stop_id, &stop_map)
    }

    #[inline(always)]
    pub fn get_stop_name_by_id(
        stop_id: &str,
        stop_map: &HashMap<String, Rc<StopData>>,
    ) -> Option<Rc<String>> {
        stop_map
            .get(stop_id)
            .map(|stop_data| Rc::clone(&stop_data.name))
    }
}
