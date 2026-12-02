//! [`TermRoutes`]: which backends a machine's terminals use, in order (§9.4).
//!
//! From `t3code-nvim.toml`:
//!
//! ```toml
//! [term]
//! devinator = ["t3rpc", "ssh"]   # a machine, by T3 label or environment id
//! default = ["ssh"]              # every other linked machine (built-in: ["ssh"])
//! local = ["local"]              # this machine (built-in: ["local"])
//! ```
//!
//! An environment's route is the first of: its environment id, its label, then `local` (this
//! machine) or `default` (a linked one), then the built-in default.
use std::collections::BTreeMap;
use t3code_nvim_model::Env;

/// The local shell.
pub const LOCAL: &str = "local";
/// `ssh -tt <host>`.
pub const SSH: &str = "ssh";
/// T3's own terminal RPC (not implemented yet: never available).
pub const T3RPC: &str = "t3rpc";

/// The configured routes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TermRoutes {
    /// Key (env id, label, `default` or `local`) → backend names in order.
    pub routes: BTreeMap<String, Vec<String>>,
}

impl TermRoutes {
    /// The backends to try for `env`, in order. Never empty.
    pub fn route_for(&self, env: &Env) -> Vec<String> {
        let fallback = if env.local { LOCAL } else { "default" };
        let found = [env.id.as_str(), env.label.as_str(), fallback]
            .into_iter()
            .filter(|k| !k.is_empty())
            .find_map(|k| self.routes.get(k).filter(|r| !r.is_empty()));
        match found {
            Some(r) => r.clone(),
            None if env.local => vec![LOCAL.into()],
            None => vec![SSH.into()],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(id: &str, label: &str, local: bool) -> Env {
        Env { id: id.into(), label: label.into(), local }
    }

    fn routes(pairs: &[(&str, &[&str])]) -> TermRoutes {
        TermRoutes {
            routes: pairs.iter().map(|(k, v)| (k.to_string(), v.iter().map(|s| s.to_string()).collect())).collect(),
        }
    }

    #[test]
    fn built_in_defaults() {
        let r = TermRoutes::default();
        assert_eq!(r.route_for(&env("L", "here", true)), vec!["local"]);
        assert_eq!(r.route_for(&env("R", "devinator", false)), vec!["ssh"]);
    }

    #[test]
    fn id_then_label_then_default() {
        let r = routes(&[
            ("devinator", &["t3rpc", "ssh"]),
            ("env-2", &["local"]),
            ("default", &["t3rpc"]),
            ("local", &["ssh"]),
        ]);
        assert_eq!(r.route_for(&env("R1", "devinator", false)), vec!["t3rpc", "ssh"]);
        assert_eq!(r.route_for(&env("env-2", "devinator", false)), vec!["local"], "the id wins over the label");
        assert_eq!(r.route_for(&env("R3", "other", false)), vec!["t3rpc"], "default for linked machines");
        assert_eq!(r.route_for(&env("L", "here", true)), vec!["ssh"], "local for this machine");
    }

    #[test]
    fn empty_routes_fall_through() {
        let r = routes(&[("devinator", &[])]);
        assert_eq!(r.route_for(&env("R1", "devinator", false)), vec!["ssh"]);
    }
}
