//! JSON lines: one [`Frame`] per `\n`-terminated line, at most [`MAX_FRAME`] bytes.
//!
//! The [`Decoder`] takes bytes in whatever chunks the socket delivers and yields frames as
//! whole lines complete. A line over the limit yields one [`DecodeError::TooLarge`] and is
//! skipped up to its newline: the stream resyncs on the next line and nothing is buffered beyond
//! the limit. Bad lines are errors, never panics, and the next line decodes normally.
use crate::error::{ProtoError, INVALID_REQUEST, PARSE_ERROR};
use crate::frame::{Frame, Id, ShapeError};
use serde_json::Value;

/// The largest frame, in bytes, not counting its newline: 1 MiB.
pub const MAX_FRAME: usize = 1 << 20;

/// A line that isn't a frame.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    /// Longer than the limit; skipped up to its newline.
    #[error("frame over {max} bytes")]
    TooLarge {
        /// The limit.
        max: usize,
    },
    /// Not JSON (or not UTF-8).
    #[error("not JSON: {0}")]
    Parse(String),
    /// JSON, but not a JSON-RPC 2.0 frame.
    #[error(transparent)]
    Shape(#[from] ShapeError),
    /// The stream ended inside a line.
    #[error("stream ended mid-frame ({0} bytes)")]
    Truncated(usize),
}

impl DecodeError {
    /// The error response to send back for this line (addressed when the id was readable).
    pub fn reply(&self) -> Frame {
        let (code, id) = match self {
            DecodeError::Parse(_) => (PARSE_ERROR, None),
            DecodeError::Shape(s) => (INVALID_REQUEST, s.id.clone()),
            DecodeError::TooLarge { .. } | DecodeError::Truncated(_) => (INVALID_REQUEST, None),
        };
        let mut e = ProtoError::bad_request(self.to_string());
        e.code = Some(code);
        Frame::err(id, e)
    }
}

/// Why a frame couldn't be encoded.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EncodeError {
    /// It would be longer than the limit.
    #[error("frame of {len} bytes is over {max}")]
    TooLarge {
        /// Its encoded length.
        len: usize,
        /// The limit.
        max: usize,
    },
}

/// Incremental JSON-lines decoder.
#[derive(Debug)]
pub struct Decoder {
    buf: Vec<u8>,
    max: usize,
    /// Inside an oversized line: drop bytes until the next newline.
    skipping: bool,
}

impl Default for Decoder {
    fn default() -> Self {
        Decoder::new()
    }
}

impl Decoder {
    /// A decoder with the 1 MiB limit.
    pub fn new() -> Decoder {
        Decoder::with_max(MAX_FRAME)
    }

    /// A decoder with another limit (tests, fuzzing).
    pub fn with_max(max: usize) -> Decoder {
        Decoder { buf: Vec::new(), max, skipping: false }
    }

    /// Bytes held for an unfinished line (never more than the limit).
    pub fn buffered(&self) -> usize {
        self.buf.len()
    }

    /// Feed a chunk; returns the lines it completed, decoded. Blank lines are skipped.
    pub fn feed(&mut self, mut chunk: &[u8]) -> Vec<Result<Frame, DecodeError>> {
        let mut out = Vec::new();
        while !chunk.is_empty() {
            let nl = chunk.iter().position(|b| *b == b'\n');
            if self.skipping {
                match nl {
                    Some(i) => {
                        self.skipping = false;
                        chunk = &chunk[i + 1..];
                        continue;
                    }
                    None => break,
                }
            }
            let take = nl.unwrap_or(chunk.len());
            if self.buf.len() + take > self.max {
                self.buf.clear();
                out.push(Err(DecodeError::TooLarge { max: self.max }));
                match nl {
                    Some(i) => chunk = &chunk[i + 1..],
                    None => {
                        self.skipping = true;
                        break;
                    }
                }
                continue;
            }
            self.buf.extend_from_slice(&chunk[..take]);
            match nl {
                Some(i) => {
                    let line = std::mem::take(&mut self.buf);
                    if let Some(f) = decode_line(&line) {
                        out.push(f);
                    }
                    chunk = &chunk[i + 1..];
                }
                None => break,
            }
        }
        out
    }

    /// The stream ended: an error if a line was left unfinished (and not blank).
    pub fn finish(&mut self) -> Option<DecodeError> {
        let left = std::mem::take(&mut self.buf);
        self.skipping = false;
        (!left.iter().all(u8::is_ascii_whitespace)).then_some(DecodeError::Truncated(left.len()))
    }
}

/// Decode one line (without its newline); `None` for a blank one.
pub fn decode_line(line: &[u8]) -> Option<Result<Frame, DecodeError>> {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if line.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    Some(match serde_json::from_slice::<Value>(line) {
        Ok(v) => Frame::from_value(v).map_err(DecodeError::from),
        Err(e) => Err(DecodeError::Parse(e.to_string())),
    })
}

/// Encode a frame as one line, newline included, refusing frames over [`MAX_FRAME`].
pub fn encode(f: &Frame) -> Result<Vec<u8>, EncodeError> {
    encode_max(f, MAX_FRAME)
}

/// [`encode`] with another limit.
pub fn encode_max(f: &Frame, max: usize) -> Result<Vec<u8>, EncodeError> {
    // serde_json escapes control characters, so the line never contains a raw newline
    let mut v = serde_json::to_vec(&f.to_value()).expect("JSON values serialize");
    if v.len() > max {
        return Err(EncodeError::TooLarge { len: v.len(), max });
    }
    v.push(b'\n');
    Ok(v)
}

/// The error response for a request id, as a line (errors are small; never over the limit).
pub fn encode_error(id: Option<Id>, e: &ProtoError) -> Vec<u8> {
    let mut e = e.clone();
    if e.message.len() > 4096 {
        let mut cut = 4096;
        while !e.message.is_char_boundary(cut) {
            cut -= 1;
        }
        e.message.truncate(cut);
    }
    encode(&Frame::err(id, e)).expect("small frames fit")
}
