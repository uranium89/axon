//! Strict single-message JSON-RPC envelope for the headless ACP mock.
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Number, Value};
use std::fmt;

pub const MAX_FRAME: usize = 1 << 20;
pub const MAX_ID: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    FrameLimit,
    Malformed,
    State,
    UnsupportedVersion,
    InputLimit,
    Uncorrelated,
    UnknownSession,
    UnsupportedAuth,
    IdExhausted,
    OutputLimit,
}

/// Do not let a duplicate key silently replace a previously decoded value.
/// The JSON parser's recursion limit remains enabled.
struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(UniqueVisitor).map(Self)
    }
}

struct UniqueVisitor;
impl<'de> Visitor<'de> for UniqueVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON with unique object keys")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Value, E> {
        Ok(Value::Number(Number::from(v)))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Value, E> {
        Ok(Value::Number(Number::from(v)))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Value, E> {
        Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| E::custom("invalid number"))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.into()))
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }

    fn visit_none<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(Unique(value)) = seq.next_element()? {
            values.push(value);
        }
        Ok(Value::Array(values))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut values = Map::new();
        while let Some((key, Unique(value))) = map.next_entry::<String, Unique>()? {
            if values.insert(key, value).is_some() {
                return Err(de::Error::custom("duplicate key"));
            }
        }
        Ok(Value::Object(values))
    }
}

pub(crate) enum Message {
    Response {
        id: u32,
        outcome: Result<Value, i32>,
    },
    Call {
        id: Option<Value>,
        method: String,
        params: Value,
    },
}

pub(crate) fn encode(v: &Value) -> Result<Vec<u8>, Fault> {
    let bytes = serde_json::to_vec(v).map_err(|_| Fault::Malformed)?;
    if bytes.len() > MAX_FRAME {
        return Err(Fault::FrameLimit);
    }
    Ok(bytes)
}

pub(crate) fn safe_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_ID && !s.chars().any(char::is_control)
}

fn valid_id(v: &Value) -> bool {
    v.as_i64().is_some() || v.as_u64().is_some() || v.as_str().is_some_and(safe_id)
}

pub(crate) fn decode(bytes: &[u8]) -> Result<Message, Fault> {
    if bytes.len() > MAX_FRAME {
        return Err(Fault::FrameLimit);
    }
    let Unique(value) = serde_json::from_slice(bytes).map_err(|_| Fault::Malformed)?;
    let Value::Object(mut obj) = value else {
        return Err(Fault::Malformed);
    };
    if obj.remove("jsonrpc").as_ref().and_then(Value::as_str) != Some("2.0") {
        return Err(Fault::Malformed);
    }
    let id = obj.remove("id");
    if let Some(method) = obj.remove("method") {
        let method = method
            .as_str()
            .filter(|s| safe_id(s))
            .ok_or(Fault::Malformed)?;
        if id.as_ref().is_some_and(|v| !valid_id(v)) {
            return Err(Fault::Malformed);
        }
        let params = obj
            .remove("params")
            .unwrap_or_else(|| Value::Object(Map::new()));
        if !params.is_object() || !obj.is_empty() {
            return Err(Fault::Malformed);
        }
        return Ok(Message::Call {
            id,
            method: method.into(),
            params,
        });
    }
    let id = id
        .as_ref()
        .and_then(Value::as_u64)
        .and_then(|id| u32::try_from(id).ok())
        .ok_or(Fault::Malformed)?;
    let result = obj.remove("result");
    let error = obj.remove("error");
    if !obj.is_empty() {
        return Err(Fault::Malformed);
    }
    let outcome = match (result, error) {
        (Some(value), None) => Ok(value),
        (None, Some(value)) => {
            let code = value
                .get("code")
                .and_then(Value::as_i64)
                .and_then(|code| i32::try_from(code).ok())
                .ok_or(Fault::Malformed)?;
            if value.get("message").and_then(Value::as_str).is_none() {
                return Err(Fault::Malformed);
            }
            // Never retain or reflect arbitrary error messages/data.
            Err(code)
        }
        _ => return Err(Fault::Malformed),
    };
    Ok(Message::Response { id, outcome })
}
