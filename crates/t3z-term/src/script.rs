//! The wrapper a session's `default_shell` points at: `t3z term` for the session's thread.
//!
//! Everything `t3z term` needs is baked in (the key, the machine, the cwd), so a new pane
//! starts without asking T3 anything. The script is regenerated on every
//! `t3z term-session` / `term.open`, so a moved worktree is picked up next time.
//!
//! `t3z term` replaces itself with the backend's command (`ssh …`, your `$SHELL`). If that
//! fails to connect (ssh's 255) or t3z can't start it, the pane waits for Enter instead of
//! vanishing, so the error stays readable.
use crate::target::TermTarget;
use t3z_ops::shell_quote;

/// The wrapper script for `target`, running `t3z` at `exe`.
pub fn wrapper_script(exe: &str, target: &TermTarget, session: &str) -> String {
    let mut args = vec![
        shell_quote(exe),
        "term".to_string(),
        "--key".into(),
        shell_quote(&target.key.to_string()),
        "--machine".into(),
        shell_quote(&target.env.label),
    ];
    if target.env.local {
        args.push("--local".into());
    }
    if let Some(cwd) = &target.cwd {
        args.push("--cwd".into());
        args.push(shell_quote(cwd));
    }
    let title = one_line(&target.label);
    format!(
        "#!/bin/sh\n\
         # t3z terminal for {key} ({title}) in Zellij session {session}.\n\
         # Written by t3z term-session on every call; edits are lost.\n\
         {cmd}\n\
         s=$?\n\
         if [ \"$s\" = 255 ] || [ \"$s\" = 126 ] || [ \"$s\" = 127 ]; then\n\
         \x20 printf '\\n[t3z term: exit %s; press Enter to close]' \"$s\"\n\
         \x20 read -r _\n\
         fi\n\
         exit \"$s\"\n",
        key = one_line(&target.key.to_string()),
        cmd = args.join(" "),
    )
}

/// One line, safe inside a `#` comment.
fn one_line(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).take(80).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use t3z_model::{Env, ThreadKey};

    fn target(local: bool, cwd: Option<&str>) -> TermTarget {
        TermTarget {
            key: ThreadKey::new("E1", "th:1").unwrap(),
            env: Env { id: "E1".into(), label: "dev box".into(), local },
            cwd: cwd.map(String::from),
            label: "fix\nthe 'thing'".into(),
        }
    }

    #[test]
    fn bakes_in_the_target() {
        let s = wrapper_script("/usr/bin/t3z", &target(false, Some("/w/it's here")), "t3@dev-box-1");
        assert!(s.starts_with("#!/bin/sh\n"));
        assert!(s.contains("\n/usr/bin/t3z term --key E1:th:1 --machine 'dev box' --cwd '/w/it'\"'\"'s here'\n"), "{s}");
        assert!(!s.contains("--local"));
        assert!(s.contains("# t3z terminal for E1:th:1 (fix the 'thing')"), "{s}");
        let s = wrapper_script("/x/t3z", &target(true, None), "t3@x");
        assert!(s.contains("term --key E1:th:1 --machine 'dev box' --local\n"), "{s}");
    }
}
