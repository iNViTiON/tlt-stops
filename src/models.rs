use serde::ser::SerializeMap;
use serde::{self, Deserialize, Serialize, Serializer};
use std::collections::HashMap;
use std::ops::Deref;
use std::rc::Rc;
use utoipa::ToSchema;

use crate::caches::CacheDataWithKeys;

pub enum RequestError {
    MissingParameter(String),
    InvalidParameter(String),
}

pub struct RouteData {
    pub number: String,
    pub route_type: String,
    pub directions: String,
    pub stops: Vec<String>,
}

// #[derive(Debug, Clone, Serialize, Deserialize)]
// pub struct RouteDirection {
//     pub name: String,
//     pub stops: Vec<String>,
// }

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[schema(example = json!({
    "number": "1",
    "type": "bus",
    "directions": {
        "Kopli": ["1001", "1002"],
        "Linnahall": ["2001", "2002"]
    }
}))]
pub struct RouteGroup {
    #[schema(example = "1")]
    pub number: String,
    #[schema(example = "bus")]
    pub r#type: String,
    #[schema(example = json!({"Kopli": ["1001", "1002"]}))]
    pub directions: HashMap<String, Vec<String>>,
}

pub struct StopData {
    pub id: String,
    pub siri_id: String,
    pub name: Rc<String>,
    /// Degrees times 100 000, as upstream sends them.
    pub lat: i32,
    pub lng: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[schema(example = json!(["1001", "Stop Name"]))]
pub struct StopResponse(pub String, pub String);

/// One departure at a stop, as reported by the SIRI feed.
///
/// `time` and `scheduled` are Unix epoch milliseconds, UTC — integers rather
/// than ISO8601: they sort as-is, need no parsing on the client, and drop a
/// heap allocation per arrival on the worker.
///
/// `time == scheduled` means the feed has no prediction for this departure
/// and is echoing the timetable (verified: not-yet-departed trips read
/// exactly 0 s off at every stop, running trips never do).
pub struct Arrival {
    pub time: i64,
    pub scheduled: i64,
    pub low_entry: bool,
    /// Final stop name as SIRI spells it (e.g. `Kadriorg`). Not serialized.
    pub destination: Rc<str>,
}

impl Serialize for Arrival {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("time", &self.time)?;
        map.serialize_entry("scheduled", &self.scheduled)?;
        if self.low_entry {
            map.serialize_entry("isLowEntry", &true)?;
        }
        map.end()
    }
}

// Serialize is hand-written above, so the schema is too — a derive would
// document the struct fields instead of the emitted object.
impl utoipa::PartialSchema for Arrival {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{KnownFormat, ObjectBuilder, SchemaFormat, Type};
        let epoch_ms = |description: &'static str| {
            ObjectBuilder::new()
                .schema_type(Type::Integer)
                .format(Some(SchemaFormat::KnownFormat(KnownFormat::Int64)))
                .description(Some(description))
                .examples([serde_json::json!(1786000000000i64)])
        };
        ObjectBuilder::new()
            .property(
                "time",
                epoch_ms("Expected departure as Unix epoch milliseconds (UTC)"),
            )
            .required("time")
            .property(
                "scheduled",
                epoch_ms("Timetable departure as Unix epoch milliseconds (UTC)"),
            )
            .required("scheduled")
            .property(
                "isLowEntry",
                ObjectBuilder::new()
                    .schema_type(Type::Boolean)
                    .description(Some("Present and true when the vehicle is low-entry")),
            )
            .into()
    }
}
impl utoipa::ToSchema for Arrival {}

#[derive(Serialize, ToSchema)]
pub struct StopArrival {
    pub number: String,
    pub r#type: String,
    pub arrivals: Arrival,
}

#[derive(Serialize, ToSchema)]
pub struct StopArrivals {
    pub id: String,
    pub name: String,
    pub arrivals: HashMap<String, HashMap<String, Vec<Arrival>>>,
    // pub arrivals: HashMap<String, HashMap<String, Vec<StopArrival>>>,
}

#[derive(Serialize, ToSchema)]
pub struct PostArrivalsResponse {
    #[schema(value_type = Vec<Option<StopArrivals>>)]
    pub stops: Vec<Option<Rc<StopArrivals>>>,
}

/// The stop to board for the same line going the other way.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[schema(example = json!({"direction": "Viimsi - Viru - Vana-Pääsküla", "stop": "1002"}))]
pub struct ReverseStop {
    pub direction: String,
    pub stop: String,
}

#[derive(Serialize, ToSchema)]
pub struct LineReverse {
    pub r#type: String,
    pub route: String,
    /// Direction serving the requested stop, `null` if the line does not.
    pub direction: Option<String>,
    pub reverse: Option<ReverseStop>,
}

#[derive(Serialize, ToSchema)]
pub struct ReverseResponse {
    /// One entry per requested line, in request order.
    pub lines: Vec<LineReverse>,
}

pub struct StopId(pub String);
impl Deref for StopId {
    type Target = String;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
pub struct ValidStop {
    pub data: Rc<StopData>,
}
pub struct ReadyStopArrivals(pub Rc<StopArrivals>);

pub enum StopArrivalState {
    StopId(StopId),
    Invalid,
    Valid(ValidStop),
    Ready(ReadyStopArrivals),
}

impl StopId {
    pub fn validate(self, stop_map: &HashMap<String, Rc<StopData>>) -> StopArrivalState {
        let id: String = self.to_string();
        if let Some(data) = stop_map.get(&id) {
            StopArrivalState::Valid(ValidStop {
                data: Rc::clone(data),
            })
        } else {
            StopArrivalState::Invalid
        }
    }
}

impl ValidStop {
    pub fn fetch_arrivals_from_cache(
        self,
        arrivals_cache: &CacheDataWithKeys<String, StopArrivals>,
    ) -> StopArrivalState {
        let from_cache = arrivals_cache.get(&self.data.siri_id);
        if let Some(arrivals) = from_cache {
            StopArrivalState::Ready(ReadyStopArrivals(arrivals))
        } else {
            StopArrivalState::Valid(self)
        }
    }
}
