//! Bounded, additive JSON Lines contract; independent of the private binary wire.
use std::{fmt, io, time::Duration};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const VERSION: u32 = 1;
pub(crate) const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_INPUT_BYTES: usize = 64 * 1024;
pub(crate) const MAX_LINE_BYTES: usize = MAX_FRAME_BYTES.div_ceil(3) * 4 + 16 * 1024;
pub(crate) const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);
pub(crate) const PEER_IDLE_LIMIT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OutputRecord {
    pub version: u32,
    #[serde(flatten)]
    pub message: OutputMessage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum OutputMessage {
    Ready {
        nonce: String,
        owner: String,
        session: String,
        encoding: String,
    },
    Frame {
        seq: u64,
        cols: u16,
        rows: u16,
        full: bool,
        data_base64: String,
    },
    Mode {
        mouse_capture: bool,
        kitty_report_all: bool,
        prefix_input_source: bool,
    },
    Pong {},
    Closed {
        reason: String,
    },
    Error {
        code: String,
        message: String,
    },
    InputFenceAck {
        id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct InputRecord {
    pub version: u32,
    #[serde(flatten)]
    pub message: InputMessage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum InputMessage {
    Input { data_base64: String },
    Paste { data_base64: String },
    ReleaseInput {},
    Resize { cols: u16, rows: u16 },
    Detach {},
    Ping {},
    InputFence { id: String },
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid attachment stream record",
    )
}

pub(crate) fn valid_token(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)
}

pub(crate) fn valid_geometry(cols: u16, rows: u16) -> bool {
    (1..=512).contains(&cols) && (1..=256).contains(&rows)
}

fn payload(s: &str, limit: usize) -> bool {
    s.len() <= limit.div_ceil(3) * 4 && STANDARD.decode(s).is_ok_and(|b| b.len() <= limit)
}

// Seed budgets apply while parsing, before unknown fields can allocate an unbounded tree.
struct Budget {
    nodes: usize,
    keys: usize,
    strings: usize,
}
struct Strict<'a> {
    budget: &'a mut Budget,
    depth: usize,
    payload: bool,
}
impl<'de> DeserializeSeed<'de> for Strict<'_> {
    type Value = Value;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        if self.depth > 32 || self.budget.nodes == 0 {
            return Err(de::Error::custom("JSON budget"));
        }
        self.budget.nodes -= 1;
        d.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for Strict<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("bounded duplicate-free JSON")
    }
    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Value, E> {
        serde_json::Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| E::custom("number"))
    }
    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<Value, E> {
        if v.len()
            > if self.payload {
                MAX_FRAME_BYTES.div_ceil(3) * 4
            } else {
                4096
            }
            || v.len() > self.budget.strings
        {
            return Err(E::custom("string budget"));
        }
        self.budget.strings -= v.len();
        Ok(Value::String(v.to_owned()))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(v) = a.next_element_seed(Strict {
            budget: self.budget,
            depth: self.depth + 1,
            payload: false,
        })? {
            values.push(v);
        }
        Ok(Value::Array(values))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
        let mut values = serde_json::Map::new();
        while let Some(key) = a.next_key::<String>()? {
            if key.len() > 256
                || self.budget.keys == 0
                || values.contains_key(&key)
                || key.len() > self.budget.strings
            {
                return Err(de::Error::custom("duplicate key or key budget"));
            }
            self.budget.keys -= 1;
            self.budget.strings -= key.len();
            let v = a.next_value_seed(Strict {
                budget: self.budget,
                depth: self.depth + 1,
                payload: self.depth == 0 && key == "data_base64",
            })?;
            values.insert(key, v);
        }
        Ok(Value::Object(values))
    }
}

fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> io::Result<T> {
    if bytes.len() > MAX_LINE_BYTES || bytes.is_empty() {
        return Err(invalid());
    }
    let bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    if bytes.contains(&b'\n') || bytes.contains(&b'\r') {
        return Err(invalid());
    }
    let mut d = serde_json::Deserializer::from_slice(bytes);
    let mut budget = Budget {
        nodes: 512,
        keys: 256,
        strings: MAX_LINE_BYTES - 1024,
    };
    let value = Strict {
        budget: &mut budget,
        depth: 0,
        payload: false,
    }
    .deserialize(&mut d)
    .map_err(|_| invalid())?;
    d.end().map_err(|_| invalid())?;
    serde_json::from_value(value).map_err(|_| invalid())
}

pub(crate) fn decode_output(bytes: &[u8]) -> io::Result<OutputRecord> {
    let r: OutputRecord = parse(bytes)?;
    let valid = r.version == VERSION
        && match &r.message {
            OutputMessage::Ready {
                nonce,
                owner,
                session,
                encoding,
            } => {
                valid_token(nonce)
                    && valid_token(owner)
                    && session.len() <= 256
                    && crate::session::validate_name(session).is_ok()
                    && encoding == "terminal-ansi"
            }
            OutputMessage::Frame {
                cols,
                rows,
                data_base64,
                ..
            } => valid_geometry(*cols, *rows) && payload(data_base64, MAX_FRAME_BYTES),
            OutputMessage::Error { code, message } => valid_token(code) && message.len() <= 4096,
            OutputMessage::Closed { reason } => reason.len() <= 4096,
            OutputMessage::InputFenceAck { id } => valid_token(id),
            _ => true,
        };
    if valid {
        Ok(r)
    } else {
        Err(invalid())
    }
}

pub(crate) fn decode_input(bytes: &[u8]) -> io::Result<InputRecord> {
    let r: InputRecord = parse(bytes)?;
    let valid = r.version == VERSION
        && match &r.message {
            InputMessage::Input { data_base64 } => payload(data_base64, MAX_INPUT_BYTES),
            InputMessage::Paste { data_base64 } => {
                payload(data_base64, MAX_INPUT_BYTES)
                    && STANDARD
                        .decode(data_base64)
                        .is_ok_and(|b| String::from_utf8(b).is_ok())
            }
            InputMessage::Resize { cols, rows } => valid_geometry(*cols, *rows),
            InputMessage::InputFence { id } => valid_token(id),
            _ => true,
        };
    if valid {
        Ok(r)
    } else {
        Err(invalid())
    }
}

pub(crate) fn encode_output(r: &OutputRecord) -> io::Result<Vec<u8>> {
    let mut b = serde_json::to_vec(r)?;
    b.push(b'\n');
    decode_output(&b)?;
    Ok(b)
}
pub(crate) fn encode_input(r: &InputRecord) -> io::Result<Vec<u8>> {
    let mut b = serde_json::to_vec(r)?;
    b.push(b'\n');
    decode_input(&b)?;
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fence_records_are_additive_v1_and_require_bounded_ids() {
        let input = InputRecord {
            version: VERSION,
            message: InputMessage::InputFence {
                id: "fence-1".into(),
            },
        };
        assert_eq!(
            encode_input(&input).unwrap(),
            b"{\"version\":1,\"type\":\"input_fence\",\"id\":\"fence-1\"}\n"
        );
        let output = OutputRecord {
            version: VERSION,
            message: OutputMessage::InputFenceAck {
                id: "fence-1".into(),
            },
        };
        assert_eq!(
            decode_output(&encode_output(&output).unwrap()).unwrap(),
            output
        );
        for id in ["".to_owned(), "x".repeat(257), "bad\n".to_owned()] {
            assert!(encode_input(&InputRecord {
                version: VERSION,
                message: InputMessage::InputFence { id: id.clone() }
            })
            .is_err());
            assert!(encode_output(&OutputRecord {
                version: VERSION,
                message: OutputMessage::InputFenceAck { id }
            })
            .is_err());
        }
    }
    #[test]
    fn strict_framing_and_additive_fields() {
        for bytes in [
            br#"{"version":1,"type":"ping","version":1}"#.as_slice(),
            br#"{"version":1,"type":"ping","extra":{"x":1,"x":2}}"#,
            br#"{"version":2,"type":"ping"}"#,
            br#"{"version":1,"type":"future"}"#,
            br#"{"version":1,"type":"ping"} {}"#,
        ] {
            assert!(decode_input(bytes).is_err());
        }
        assert!(decode_input(br#"{"version":1,"type":"ping","extra":{"x":[1,true]}}"#).is_ok());
        let r = InputRecord {
            version: VERSION,
            message: InputMessage::Ping {},
        };
        let b = encode_input(&r).unwrap();
        assert_eq!(b.iter().filter(|b| **b == b'\n').count(), 1);
        assert_eq!(decode_input(&b).unwrap(), r);
    }
    #[test]
    fn geometry_payload_and_tree_limits() {
        for message in [
            InputMessage::Resize { cols: 0, rows: 1 },
            InputMessage::Resize { cols: 513, rows: 1 },
            InputMessage::Input {
                data_base64: "%%%".into(),
            },
            InputMessage::Input {
                data_base64: STANDARD.encode(vec![0; MAX_INPUT_BYTES + 1]),
            },
        ] {
            assert!(encode_input(&InputRecord {
                version: VERSION,
                message
            })
            .is_err());
        }
        let b = format!(
            r#"{{"version":1,"type":"ping","extra":[{}]}}"#,
            vec!["0"; 513].join(",")
        );
        assert!(decode_input(b.as_bytes()).is_err());
    }

    #[test]
    fn structured_paste_requires_bounded_utf8_and_never_interprets_chords() {
        for text in [
            "",
            "\u{00e9}\u{001f}\u{001b}[200~ctrl+/",
            &"x".repeat(MAX_INPUT_BYTES),
        ] {
            let record = InputRecord {
                version: VERSION,
                message: InputMessage::Paste {
                    data_base64: STANDARD.encode(text.as_bytes()),
                },
            };
            assert_eq!(
                decode_input(&encode_input(&record).unwrap()).unwrap(),
                record
            );
        }
        for data in [vec![255], vec![b'x'; MAX_INPUT_BYTES + 1]] {
            assert!(encode_input(&InputRecord {
                version: VERSION,
                message: InputMessage::Paste {
                    data_base64: STANDARD.encode(data)
                }
            })
            .is_err());
        }
        let release = InputRecord {
            version: VERSION,
            message: InputMessage::ReleaseInput {},
        };
        assert_eq!(
            decode_input(&encode_input(&release).unwrap()).unwrap(),
            release
        );
    }

    #[test]
    fn output_receipt_frames_and_metadata_are_bounded() {
        const { assert!(MAX_LINE_BYTES <= 4 * 1024 * 1024) };
        let ready = OutputRecord {
            version: VERSION,
            message: OutputMessage::Ready {
                nonce: "-nonce".into(),
                owner: "opaque owner".into(),
                session: "default".into(),
                encoding: "terminal-ansi".into(),
            },
        };
        assert_eq!(
            decode_output(&encode_output(&ready).unwrap()).unwrap(),
            ready
        );
        for message in [
            OutputMessage::Ready {
                nonce: "n".repeat(257),
                owner: "owner".into(),
                session: "default".into(),
                encoding: "terminal-ansi".into(),
            },
            OutputMessage::Ready {
                nonce: "n".into(),
                owner: "owner".into(),
                session: "../session".into(),
                encoding: "terminal-ansi".into(),
            },
            OutputMessage::Error {
                code: "bad".into(),
                message: "x".repeat(4097),
            },
            OutputMessage::Closed {
                reason: "x".repeat(4097),
            },
            OutputMessage::Frame {
                seq: 1,
                cols: 80,
                rows: 24,
                full: true,
                data_base64: STANDARD.encode(vec![0; MAX_FRAME_BYTES + 1]),
            },
        ] {
            assert!(encode_output(&OutputRecord {
                version: VERSION,
                message
            })
            .is_err());
        }
        let frame = OutputRecord {
            version: VERSION,
            message: OutputMessage::Frame {
                seq: 1,
                cols: 512,
                rows: 256,
                full: true,
                data_base64: STANDARD.encode(vec![0; MAX_FRAME_BYTES]),
            },
        };
        assert_eq!(
            decode_output(&encode_output(&frame).unwrap()).unwrap(),
            frame
        );
        assert!(decode_input(&vec![b' '; MAX_LINE_BYTES + 1]).is_err());
        let keys = (0..257)
            .map(|i| format!("\"k{i}\":0"))
            .collect::<Vec<_>>()
            .join(",");
        assert!(decode_input(
            format!("{{\"version\":1,\"type\":\"ping\",\"extra\":{{{keys}}}}}").as_bytes()
        )
        .is_err());
        let nested = format!(
            "{{\"version\":1,\"type\":\"ping\",\"extra\":{}0{}}}",
            "[".repeat(33),
            "]".repeat(33)
        );
        assert!(decode_input(nested.as_bytes()).is_err());
    }
}
