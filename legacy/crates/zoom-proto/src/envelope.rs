//! The three frame kinds and their JSON envelopes.

use zoom_json::Json;

use crate::error::ProtoError;
use crate::event::Event;
use crate::method::Method;

/// A client call: an id chosen by the client, a method and its params.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub id: u64,
    pub method: Method,
}

impl Request {
    pub fn new(id: u64, method: Method) -> Request {
        Request { id, method }
    }

    pub fn to_json(&self) -> Json {
        Json::object([
            ("id", Json::Int(self.id as i64)),
            ("method", Json::string(self.method.name())),
            ("params", self.method.to_params()),
        ])
    }

    pub fn from_json(value: &Json) -> Result<Request, ProtoError> {
        let id = value.u64_field("id")?;
        let name = value.str_field("method")?;
        let params = value.get("params").cloned().unwrap_or_else(Json::empty_object);
        Ok(Request {
            id,
            method: Method::from_params(name, &params)?,
        })
    }
}

/// The server's answer to one request: the same id, and either a result or the
/// error that explains why there is none.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub id: u64,
    pub result: Result<Json, ProtoError>,
}

impl Reply {
    pub fn ok(id: u64, result: Json) -> Reply {
        Reply {
            id,
            result: Ok(result),
        }
    }

    pub fn error(id: u64, error: ProtoError) -> Reply {
        Reply {
            id,
            result: Err(error),
        }
    }

    /// True when the server answered with a value.
    pub fn is_ok(&self) -> bool {
        self.result.is_ok()
    }

    pub fn to_json(&self) -> Json {
        match &self.result {
            Ok(value) => Json::object([
                ("id", Json::Int(self.id as i64)),
                ("ok", Json::Bool(true)),
                ("result", value.clone()),
            ]),
            Err(err) => Json::object([
                ("id", Json::Int(self.id as i64)),
                ("ok", Json::Bool(false)),
                ("error", err.to_json()),
            ]),
        }
    }

    pub fn from_json(value: &Json) -> Result<Reply, ProtoError> {
        let id = value.u64_field("id")?;
        let ok = value.bool_field("ok")?;
        if ok {
            let result = value.field("result")?.clone();
            Ok(Reply { id, result: Ok(result) })
        } else {
            let err = value.field("error")?;
            Ok(Reply {
                id,
                result: Err(ProtoError::remote(
                    err.str_field("code")?,
                    err.opt_str_field("message")?.unwrap_or(""),
                )),
            })
        }
    }
}

/// Anything that can travel on the wire.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Request(Request),
    Reply(Reply),
    Event(Event),
}

impl Frame {
    pub fn to_json(&self) -> Json {
        match self {
            Frame::Request(r) => r.to_json(),
            Frame::Reply(r) => r.to_json(),
            Frame::Event(e) => e.to_json(),
        }
    }

    pub fn encode(&self) -> String {
        self.to_json().to_string()
    }

    /// Decode a frame, deciding the kind from the keys present.
    pub fn from_json(value: &Json) -> Result<Frame, ProtoError> {
        if value.get("event").is_some() {
            return Ok(Frame::Event(Event::from_json(value)?));
        }
        if value.get("method").is_some() {
            return Ok(Frame::Request(Request::from_json(value)?));
        }
        if value.get("id").is_some() && value.get("ok").is_some() {
            return Ok(Frame::Reply(Reply::from_json(value)?));
        }
        Err(ProtoError::decode(
            "a frame must be a request, a reply or an event",
        ))
    }

    pub fn parse(text: &str) -> Result<Frame, ProtoError> {
        let value = Json::parse(text)?;
        Frame::from_json(&value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_round_trips_and_encodes_inspectably() {
        let req = Request::new(7, Method::ListMeetings);
        let text = Frame::Request(req.clone()).encode();
        assert!(text.contains("\"method\":\"list_meetings\""));
        assert_eq!(Frame::parse(&text).unwrap(), Frame::Request(req));
    }

    #[test]
    fn a_successful_reply_round_trips() {
        let reply = Reply::ok(3, Json::object([("ok", Json::Bool(true))]));
        assert!(reply.is_ok());
        let frame = Frame::Reply(reply);
        assert_eq!(Frame::parse(&frame.encode()).unwrap(), frame);
    }

    #[test]
    fn an_error_reply_round_trips_with_its_code() {
        let reply = Reply::error(4, ProtoError::remote("forbidden", "no passcode"));
        let frame = Frame::Reply(reply.clone());
        let back = Frame::parse(&frame.encode()).unwrap();
        assert_eq!(back, frame);
        match back {
            Frame::Reply(r) => {
                let err = r.result.unwrap_err();
                assert_eq!(err.code(), "forbidden");
            }
            _ => panic!("expected a reply"),
        }
    }

    #[test]
    fn a_frame_missing_its_marker_is_rejected() {
        assert!(Frame::parse("{\"hello\":1}").is_err());
        assert!(Frame::parse("not json").is_err());
    }
}
