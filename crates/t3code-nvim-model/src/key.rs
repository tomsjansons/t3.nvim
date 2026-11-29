//! Thread identity: [`ThreadKey`] (`"<env>:<thread>"`) and the short `tag`.
use crate::json::{Get, Obj};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::str::FromStr;

/// A thread on a machine. Written `"<env>:<thread>"`; parsing splits at the first `:` only,
/// because thread ids can contain colons and environment ids don't. Both parts are non-empty and
/// the environment has no `:`, so every key prints and parses back to itself.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ThreadKey {
    env: String,
    thread: String,
}

impl ThreadKey {
    /// A key from its parts; empty parts and a `:` in `env` are rejected.
    pub fn new(env: impl Into<String>, thread: impl Into<String>) -> Result<ThreadKey, ParseKeyError> {
        let (env, thread) = (env.into(), thread.into());
        if env.is_empty() {
            return Err(ParseKeyError::EmptyEnv);
        }
        if env.contains(':') {
            return Err(ParseKeyError::ColonInEnv);
        }
        if thread.is_empty() {
            return Err(ParseKeyError::EmptyThread);
        }
        Ok(ThreadKey { env, thread })
    }

    /// The key of a normalized thread row (its `env` and `threadId`).
    pub fn of(row: &Obj) -> Result<ThreadKey, ParseKeyError> {
        ThreadKey::new(row.st("env"), row.st("threadId"))
    }

    /// T3's environment id.
    pub fn env(&self) -> &str {
        &self.env
    }

    /// T3's thread id.
    pub fn thread(&self) -> &str {
        &self.thread
    }

    /// The short tag t3code-nvim shows in pane titles ([`short`]).
    pub fn tag(&self) -> String {
        short(&self.env, &self.thread)
    }
}

/// Why a string (or a pair of parts) isn't a [`ThreadKey`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseKeyError {
    /// No `:` between the environment and the thread.
    NoColon,
    /// Nothing before the `:`.
    EmptyEnv,
    /// The environment part contains a `:`.
    ColonInEnv,
    /// Nothing after the `:`.
    EmptyThread,
}

impl fmt::Display for ParseKeyError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            ParseKeyError::NoColon => "thread key needs the form <env>:<thread>",
            ParseKeyError::EmptyEnv => "thread key has an empty environment",
            ParseKeyError::ColonInEnv => "thread key environment contains ':'",
            ParseKeyError::EmptyThread => "thread key has an empty thread id",
        })
    }
}

impl std::error::Error for ParseKeyError {}

impl FromStr for ThreadKey {
    type Err = ParseKeyError;
    fn from_str(s: &str) -> Result<ThreadKey, ParseKeyError> {
        let (env, thread) = s.split_once(':').ok_or(ParseKeyError::NoColon)?;
        ThreadKey::new(env, thread)
    }
}

impl fmt::Display for ThreadKey {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}:{}", self.env, self.thread)
    }
}

impl Serialize for ThreadKey {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ThreadKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<ThreadKey, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// The 8-hex-digit tag of a thread: the start of sha1(`"<env>/<thread>"`), as the Python t3code-nvim made it.
pub fn short(env: &str, tid: &str) -> String {
    let h = sha1_smol::Sha1::from(format!("{env}/{tid}")).digest().to_string();
    h[..8].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::obj;
    use proptest::prelude::*;
    use serde_json::json;

    fn key(env: &str, thread: &str) -> ThreadKey {
        ThreadKey::new(env, thread).unwrap()
    }

    #[test]
    fn first_colon_only() {
        let k: ThreadKey = "env1:thread:with:colons".parse().unwrap();
        assert_eq!(k, key("env1", "thread:with:colons"));
        assert_eq!((k.env(), k.thread()), ("env1", "thread:with:colons"));
        assert_eq!(k.to_string(), "env1:thread:with:colons");
        assert_eq!("nocolon".parse::<ThreadKey>(), Err(ParseKeyError::NoColon));
        assert_eq!(":t".parse::<ThreadKey>(), Err(ParseKeyError::EmptyEnv));
        assert_eq!("e:".parse::<ThreadKey>(), Err(ParseKeyError::EmptyThread));
    }

    #[test]
    fn constructor_validates() {
        assert_eq!(ThreadKey::new("", "t"), Err(ParseKeyError::EmptyEnv));
        assert_eq!(ThreadKey::new("e", ""), Err(ParseKeyError::EmptyThread));
        assert_eq!(ThreadKey::new("a:b", "t"), Err(ParseKeyError::ColonInEnv));
        assert_eq!(ThreadKey::of(&obj(json!({"env": "e", "threadId": "mcp:1"}))), Ok(key("e", "mcp:1")));
        assert_eq!(ThreadKey::of(&obj(json!({"threadId": "t"}))), Err(ParseKeyError::EmptyEnv));
    }

    #[test]
    fn serde_as_string() {
        let k = key("e", "t:1");
        assert_eq!(serde_json::to_string(&k).unwrap(), "\"e:t:1\"");
        assert_eq!(serde_json::from_str::<ThreadKey>("\"e:t:1\"").unwrap(), k);
        assert!(serde_json::from_str::<ThreadKey>("\"et1\"").is_err());
    }

    #[test]
    fn tags() {
        // value from the Python t3code-nvim
        assert_eq!(short("e", "t"), sha1_smol::Sha1::from("e/t").digest().to_string()[..8]);
        assert_eq!(key("e", "t").tag(), short("e", "t"));
    }

    proptest! {
        #[test]
        fn round_trip(env in "[^:]{1,20}", thread in ".{1,40}") {
            let k = ThreadKey::new(env, thread).unwrap();
            let back: ThreadKey = k.to_string().parse().unwrap();
            prop_assert_eq!(&back, &k);
            let json = serde_json::to_string(&k).unwrap();
            prop_assert_eq!(serde_json::from_str::<ThreadKey>(&json).unwrap(), k);
        }

        #[test]
        fn invalid_parts_rejected(pre in ".{0,10}", post in ".{0,10}", thread in ".{0,20}") {
            let env = format!("{pre}:{post}");
            prop_assert_eq!(ThreadKey::new(env, thread.clone()).err(), Some(ParseKeyError::ColonInEnv));
            prop_assert!(ThreadKey::new("", thread).is_err());
            prop_assert_eq!(ThreadKey::new(pre.replace(':', "x") + "e", ""), Err(ParseKeyError::EmptyThread));
        }

        #[test]
        fn parse_then_print_is_identity(s in ".{0,40}") {
            if let Ok(k) = s.parse::<ThreadKey>() {
                prop_assert_eq!(k.to_string(), s);
            }
        }
    }
}
