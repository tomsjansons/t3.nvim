//! The wrapper a session's `default_shell` points at: `t3code-nvim term` for the session's thread.
//!
//! Everything `t3code-nvim term` needs is baked in (the key, the machine, the cwd), so a new pane
//! starts without asking T3 anything. The script is regenerated on every
//! `t3code-nvim term-session` / `term.open`, so a moved worktree is picked up next time.
//!
//! `t3code-nvim term` replaces itself with the backend's command (`ssh …`, your `$SHELL`). If that
//! fails to connect (ssh's 255) or t3code-nvim can't start it, the pane waits for Enter instead of
//! vanishing, so the error stays readable.
use crate::target::TermTarget;
use t3code_nvim_ops::shell_quote;

/// The wrapper script for `target`, running `t3code-nvim` at `exe`.
pub fn wrapper_script(exe: &str, target: &TermTarget, session: &str) -> String {
    // `--opt=<value>`: a value starting with `-` can't be taken for an option
    let mut args = vec![
        shell_quote(exe),
        "term".to_string(),
        format!("--key={}", shell_quote(&target.key.to_string())),
        format!("--machine={}", shell_quote(&target.env.label)),
    ];
    if target.env.local {
        args.push("--local".into());
    }
    if let Some(cwd) = &target.cwd {
        args.push(format!("--cwd={}", shell_quote(cwd)));
    }
    let exports: String = target
        .vars
        .iter()
        .filter(|(k, _)| TermTarget::PASSED.contains(&k.as_str()))
        .map(|(k, v)| format!("export {k}={}\n", shell_quote(v)))
        .collect();
    let title = one_line(&target.label);
    format!(
        "#!/bin/sh\n\
         # t3code-nvim terminal for {key} ({title}) in Zellij session {session}.\n\
         # Written by t3code-nvim term-session on every call; edits are lost.\n\
         {exports}\
         start=$(date +%s)\n\
         {cmd}\n\
         s=$?\n\
         # it couldn't start (ssh's 255, not found / not runnable): keep the error readable\n\
         if [ $(( $(date +%s) - start )) -lt 3 ] && {{ [ \"$s\" = 255 ] || [ \"$s\" = 126 ] || [ \"$s\" = 127 ]; }}; then\n\
         \x20 printf '\\n[t3code-nvim term: exit %s; press Enter to close]' \"$s\"\n\
         \x20 read -r _\n\
         fi\n\
         exit \"$s\"\n",
        key = one_line(&target.key.to_string()),
        session = one_line(session),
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
    use t3code_nvim_model::{Env, ThreadKey};

    fn target(local: bool, cwd: Option<&str>) -> TermTarget {
        TermTarget {
            key: ThreadKey::new("E1", "th:1").unwrap(),
            env: Env { id: "E1".into(), label: "dev box".into(), local },
            cwd: cwd.map(String::from),
            label: "fix\nthe 'thing'".into(),
            vars: vec![],
        }
    }

    #[test]
    fn bakes_in_the_target() {
        let s = wrapper_script("/usr/bin/t3code-nvim", &target(false, Some("/w/it's here")), "t3@dev-box-1");
        assert!(s.starts_with("#!/bin/sh\n"));
        assert!(
            s.contains("\n/usr/bin/t3code-nvim term --key=E1:th:1 --machine='dev box' --cwd='/w/it'\"'\"'s here'\n"),
            "{s}"
        );
        assert!(!s.contains("--local"));
        assert!(s.contains("# t3code-nvim terminal for E1:th:1 (fix the 'thing')"), "{s}");
        let s = wrapper_script("/x/t3code-nvim", &target(true, None), "t3@x");
        assert!(s.contains("term --key=E1:th:1 --machine='dev box' --local\n"), "{s}");
        let mut t = target(false, Some("-rf"));
        t.vars = vec![("SSH_AUTH_SOCK".into(), "/run/a b".into()), ("LD_PRELOAD".into(), "/x.so".into())];
        let s = wrapper_script("/x/t3code-nvim", &t, "t3@x");
        assert!(s.contains("--cwd=-rf"), "{s}");
        assert!(s.contains("export SSH_AUTH_SOCK='/run/a b'\n") && !s.contains("LD_PRELOAD"), "{s}");
    }

    /// The script runs: the command gets the target as `--opt=value`, the agent socket is
    /// exported, and a command that fails to start at once leaves its exit status readable.
    #[test]
    fn the_script_runs_in_sh() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("fake t3code-nvim");
        std::fs::write(
            &exe,
            "#!/bin/sh\nfor a in \"$@\"; do echo \"[$a]\"; done\necho \"sock=$SSH_AUTH_SOCK\"\nexit 127\n",
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let mut t = target(false, Some("-w d"));
        t.vars = vec![("SSH_AUTH_SOCK".into(), "/run/s".into())];
        let script = dir.path().join("w.sh");
        std::fs::write(&script, wrapper_script(exe.to_str().unwrap(), &t, "t3@x")).unwrap();
        let out = std::process::Command::new("sh").arg(&script).stdin(std::process::Stdio::null()).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(127));
        assert!(text.contains("[term]\n[--key=E1:th:1]\n[--machine=dev box]\n[--cwd=-w d]\nsock=/run/s\n"), "{text}");
        assert!(text.contains("press Enter"), "{text}");
    }
}
