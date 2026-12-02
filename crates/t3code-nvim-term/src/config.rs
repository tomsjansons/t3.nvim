//! The `[term]` table of `t3code-nvim.toml`.
//!
//! ```toml
//! [term]
//! prefix = "t3@"                 # session name prefix (tests use "t3nt-")
//! devinator = ["t3rpc", "ssh"]   # routes: see `TermRoutes`
//! default = ["ssh"]
//! ```
//!
//! Every key but `prefix` is a route; a route may be one name (`box = "local"`) or a list.
use crate::route::TermRoutes;

/// The real sessions' prefix.
pub const DEFAULT_PREFIX: &str = "t3@";

/// What `[term]` says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermConfig {
    /// The session name prefix.
    pub prefix: String,
    /// The routes.
    pub routes: TermRoutes,
}

impl Default for TermConfig {
    fn default() -> Self {
        TermConfig { prefix: DEFAULT_PREFIX.into(), routes: TermRoutes::default() }
    }
}

impl TermConfig {
    /// `[term]` of a `t3code-nvim.toml`'s text. A broken file or table gives the defaults plus the
    /// problems found, to log or show.
    pub fn parse(text: &str) -> (TermConfig, Vec<String>) {
        let mut cfg = TermConfig::default();
        let mut problems = vec![];
        let table = match text.parse::<toml::Table>() {
            Ok(t) => t,
            Err(e) => return (cfg, vec![format!("t3code-nvim.toml: {e}")]),
        };
        let Some(term) = table.get("term") else { return (cfg, problems) };
        let Some(term) = term.as_table() else {
            return (cfg, vec!["t3code-nvim.toml: [term] should be a table".into()]);
        };
        for (k, v) in term {
            match (k.as_str(), v) {
                ("prefix", toml::Value::String(s)) => {
                    cfg.prefix = crate::name::normalize_prefix(s);
                    if &cfg.prefix != s {
                        problems.push(format!("t3code-nvim.toml: term.prefix {s:?} is used as {:?} (letters, digits, . _ @ -; at most {})", cfg.prefix, crate::name::MAX_PREFIX));
                    }
                }
                ("prefix", _) => problems.push("t3code-nvim.toml: term.prefix should be a string".into()),
                (_, toml::Value::String(s)) => {
                    cfg.routes.routes.insert(k.clone(), vec![s.clone()]);
                }
                (_, toml::Value::Array(a)) => {
                    let names: Vec<String> = a.iter().filter_map(|v| v.as_str().map(String::from)).collect();
                    if names.len() != a.len() {
                        problems.push(format!("t3code-nvim.toml: term.{k} should list backend names"));
                    }
                    cfg.routes.routes.insert(k.clone(), names);
                }
                (_, other) => problems.push(format!(
                    "t3code-nvim.toml: term.{k} should be a list of backends, not a {}",
                    other.type_str()
                )),
            }
        }
        (cfg, problems)
    }

    /// The prefix, overridden by `T3CODE_NVIM_TERM_PREFIX` when the caller read one (tests);
    /// normalized like the configured one.
    pub fn with_prefix_override(mut self, prefix: Option<String>) -> TermConfig {
        if let Some(p) = prefix.filter(|p| !p.is_empty()) {
            self.prefix = crate::name::normalize_prefix(&p);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use t3code_nvim_model::Env;

    #[test]
    fn parses_term() {
        let (c, p) = TermConfig::parse(
            "inbox = []\n[term]\nprefix = \"t3nt-\"\ndevinator = [\"t3rpc\", \"ssh\"]\nbox = \"local\"\n",
        );
        assert!(p.is_empty(), "{p:?}");
        assert_eq!(c.prefix, "t3nt-");
        let e = Env { id: "x".into(), label: "devinator".into(), local: false };
        assert_eq!(c.routes.route_for(&e), vec!["t3rpc", "ssh"]);
        let e = Env { id: "y".into(), label: "box".into(), local: false };
        assert_eq!(c.routes.route_for(&e), vec!["local"]);
    }

    #[test]
    fn defaults_and_problems() {
        assert_eq!(TermConfig::parse("").0, TermConfig::default());
        let (c, p) = TermConfig::parse("[term\n");
        assert_eq!(c, TermConfig::default());
        assert_eq!(p.len(), 1);
        let (_, p) = TermConfig::parse("[term]\nprefix = 1\nbox = 2\nr = [\"ssh\", 3]\n");
        assert_eq!(p.len(), 3, "{p:?}");
        let (_, p) = TermConfig::parse("term = 1\n");
        assert_eq!(p.len(), 1);
        assert_eq!(TermConfig::default().with_prefix_override(Some("t3nt-".into())).prefix, "t3nt-");
        assert_eq!(TermConfig::default().with_prefix_override(Some(String::new())).prefix, "t3@");
        assert_eq!(TermConfig::default().with_prefix_override(Some("a b/c".into())).prefix, "a-b-c");
        let (c, p) = TermConfig::parse("[term]\nprefix = \"my sessions/\"\n");
        assert_eq!(c.prefix, "my-sessions-");
        assert!(p[0].contains("is used as"), "{p:?}");
    }
}
