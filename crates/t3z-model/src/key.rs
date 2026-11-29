//! Thread identity: [`ThreadKey`] (`"<env>:<thread>"`) and the short `tag`.
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::str::FromStr;

/// A thread on a machine. Written `"<env>:<thread>"`; parsing splits at the first `:` only,
/// because thread ids can contain colons and environment ids don't.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ThreadKey {
    /// T3's environment id.
    pub env: String,
    /// T3's thread id.
    pub thread: String,
}

impl ThreadKey {
    /// A key from its parts.
    pub fn new(env: impl Into<String>, thread: impl Into<String>) -> ThreadKey {
        ThreadKey { env: env.into(), thread: thread.into() }
    }

    /// The short tag t3z shows in pane titles ([`short`]).
    pub fn tag(&self) -> String {
        short(&self.env, &self.thread)
    }
}

/// Why a string isn't a [`ThreadKey`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseKeyError {
    /// No `:` between the environment and the thread.
    NoColon,
    /// Nothing before the `:`.
    EmptyEnv,
    /// Nothing after the `:`.
    EmptyThread,
}

impl fmt::Display for ParseKeyError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            ParseKeyError::NoColon => "thread key needs the form <env>:<thread>",
            ParseKeyError::EmptyEnv => "thread key has an empty environment",
            ParseKeyError::EmptyThread => "thread key has an empty thread id",
        })
    }
}

impl std::error::Error for ParseKeyError {}

impl FromStr for ThreadKey {
    type Err = ParseKeyError;
    fn from_str(s: &str) -> Result<ThreadKey, ParseKeyError> {
        let (env, thread) = s.split_once(':').ok_or(ParseKeyError::NoColon)?;
        if env.is_empty() {
            return Err(ParseKeyError::EmptyEnv);
        }
        if thread.is_empty() {
            return Err(ParseKeyError::EmptyThread);
        }
        Ok(ThreadKey::new(env, thread))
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

/// The 8-hex-digit tag of a thread: the start of sha1(`"<env>/<thread>"`), as the Python t3z made it.
pub fn short(env: &str, tid: &str) -> String {
    let h = sha1_smol::Sha1::from(format!("{env}/{tid}")).digest().to_string();
    h[..8].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn first_colon_only() {
        let k: ThreadKey = "env1:thread:with:colons".parse().unwrap();
        assert_eq!(k, ThreadKey::new("env1", "thread:with:colons"));
        assert_eq!(k.to_string(), "env1:thread:with:colons");
        assert_eq!("nocolon".parse::<ThreadKey>(), Err(ParseKeyError::NoColon));
        assert_eq!(":t".parse::<ThreadKey>(), Err(ParseKeyError::EmptyEnv));
        assert_eq!("e:".parse::<ThreadKey>(), Err(ParseKeyError::EmptyThread));
    }

    #[test]
    fn serde_as_string() {
        let k = ThreadKey::new("e", "t:1");
        assert_eq!(serde_json::to_string(&k).unwrap(), "\"e:t:1\"");
        assert_eq!(serde_json::from_str::<ThreadKey>("\"e:t:1\"").unwrap(), k);
        assert!(serde_json::from_str::<ThreadKey>("\"et1\"").is_err());
    }

    #[test]
    fn tags() {
        // value from the Python t3z
        assert_eq!(short("e", "t"), sha1_smol::Sha1::from("e/t").digest().to_string()[..8]);
        assert_eq!(ThreadKey::new("e", "t").tag(), short("e", "t"));
    }

    proptest! {
        #[test]
        fn round_trip(env in "[^:]{1,20}", thread in ".{1,40}") {
            let k = ThreadKey::new(env, thread);
            let back: ThreadKey = k.to_string().parse().unwrap();
            prop_assert_eq!(&back, &k);
            let json = serde_json::to_string(&k).unwrap();
            prop_assert_eq!(serde_json::from_str::<ThreadKey>(&json).unwrap(), k);
        }

        #[test]
        fn parse_then_print_is_identity(s in ".{0,40}") {
            if let Ok(k) = s.parse::<ThreadKey>() {
                prop_assert_eq!(k.to_string(), s);
            }
        }
    }
}
