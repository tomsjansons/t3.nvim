//! JSON-RPC 2.0 frames: requests, responses and notifications, untyped.
//!
//! A [`Frame`] is one JSON-RPC message with its method and params still as JSON. The typed
//! layers ([`crate::Request`], [`crate::Event`]) convert to and from frames; the codec reads and
//! writes them.
use crate::error::RpcError;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use std::fmt;

/// A request id: an integer or a string, as JSON-RPC allows (fractions are refused).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Id {
    /// A number.
    Num(i64),
    /// A string.
    Str(String),
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Id::Num(n) => write!(f, "{n}"),
            Id::Str(s) => write!(f, "{s:?}"),
        }
    }
}

impl From<i64> for Id {
    fn from(n: i64) -> Id {
        Id::Num(n)
    }
}

/// One JSON-RPC 2.0 message.
#[derive(Clone, Debug, PartialEq)]
pub enum Frame {
    /// A call that wants a response.
    Request {
        /// Echoed in the response.
        id: Id,
        /// The method name.
        method: String,
        /// Its params: an object or an array, or absent.
        params: Option<Value>,
    },
    /// The answer to a request. `id` is `None` (JSON `null`) only for errors about frames whose
    /// id couldn't be read.
    Response {
        /// The request's id.
        id: Option<Id>,
        /// `result` or `error`.
        outcome: Result<Value, RpcError>,
    },
    /// A one-way message: the daemon's events.
    Notification {
        /// The event name.
        method: String,
        /// Its params, as for requests.
        params: Option<Value>,
    },
}

/// Why a JSON value isn't a JSON-RPC 2.0 frame. Carries the id when one could be read, so the
/// error response can be addressed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not a JSON-RPC 2.0 frame: {why}")]
pub struct ShapeError {
    /// What's wrong.
    pub why: String,
    /// The frame's id, if it had a readable one.
    pub id: Option<Id>,
}

impl Frame {
    /// A success response.
    pub fn ok(id: Id, result: Value) -> Frame {
        Frame::Response { id: Some(id), outcome: Ok(result) }
    }

    /// An error response.
    pub fn err(id: Option<Id>, e: impl Into<RpcError>) -> Frame {
        Frame::Response { id, outcome: Err(e.into()) }
    }

    /// The method, for requests and notifications.
    pub fn method(&self) -> Option<&str> {
        match self {
            Frame::Request { method, .. } | Frame::Notification { method, .. } => Some(method),
            Frame::Response { .. } => None,
        }
    }

    /// As a JSON object with `"jsonrpc": "2.0"`.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("jsonrpc".into(), "2.0".into());
        let id_value = |id: &Id| serde_json::to_value(id).expect("ids serialize");
        match self {
            Frame::Request { id, method, params } => {
                m.insert("id".into(), id_value(id));
                m.insert("method".into(), method.clone().into());
                if let Some(p) = params {
                    m.insert("params".into(), p.clone());
                }
            }
            Frame::Notification { method, params } => {
                m.insert("method".into(), method.clone().into());
                if let Some(p) = params {
                    m.insert("params".into(), p.clone());
                }
            }
            Frame::Response { id, outcome } => {
                m.insert("id".into(), id.as_ref().map(id_value).unwrap_or(Value::Null));
                match outcome {
                    Ok(r) => m.insert("result".into(), r.clone()),
                    Err(e) => m.insert("error".into(), serde_json::to_value(e).expect("errors serialize")),
                };
            }
        }
        Value::Object(m)
    }

    /// Read a frame from JSON, checking the JSON-RPC 2.0 shape.
    pub fn from_value(v: Value) -> Result<Frame, ShapeError> {
        let Value::Object(mut m) = v else {
            return Err(ShapeError { why: "not an object (batches are not supported)".into(), id: None });
        };
        let id = match m.remove("id") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(v) => match read_id(&v) {
                Some(id) => Some(Some(id)),
                None => return Err(ShapeError { why: "id must be an integer or a string".into(), id: None }),
            },
        };
        let err_id = id.clone().flatten();
        let bad = |why: &str| ShapeError { why: why.into(), id: err_id.clone() };
        if m.remove("jsonrpc").as_ref().and_then(|v| v.as_str()) != Some("2.0") {
            return Err(bad("jsonrpc must be \"2.0\""));
        }
        let params = match m.remove("params") {
            None => None,
            Some(p @ (Value::Object(_) | Value::Array(_))) => Some(p),
            Some(_) => return Err(bad("params must be an object or an array")),
        };
        if let Some(method) = m.remove("method") {
            let Value::String(method) = method else { return Err(bad("method must be a string")) };
            if m.contains_key("result") || m.contains_key("error") {
                return Err(bad("a request has no result or error"));
            }
            return match id {
                Some(Some(id)) => Ok(Frame::Request { id, method, params }),
                Some(None) => Err(bad("a request id can't be null")),
                None => Ok(Frame::Notification { method, params }),
            };
        }
        if params.is_some() {
            return Err(bad("params without a method"));
        }
        let Some(id) = id else { return Err(bad("no method and no id")) };
        let outcome = match (m.remove("result"), m.remove("error")) {
            (Some(r), None) => Ok(r),
            (None, Some(e)) => Err(serde_json::from_value::<RpcError>(e).map_err(|e| bad(&format!("error: {e}")))?),
            (Some(_), Some(_)) => return Err(bad("both result and error")),
            (None, None) => return Err(bad("a response needs result or error")),
        };
        if outcome.is_ok() && id.is_none() {
            return Err(bad("a success response needs an id"));
        }
        Ok(Frame::Response { id, outcome })
    }
}

fn read_id(v: &Value) -> Option<Id> {
    match v {
        Value::String(s) => Some(Id::Str(s.clone())),
        Value::Number(n) => n.as_i64().map(Id::Num),
        _ => None,
    }
}

impl Serialize for Frame {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.to_value().serialize(s)
    }
}

impl<'de> Deserialize<'de> for Frame {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Frame, D::Error> {
        Frame::from_value(Value::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}
