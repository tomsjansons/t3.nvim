//! What a reply can complete for a thread, read on the thread's machine: files under its
//! worktree, or the skills and slash commands its provider finds there.
//!
//! Both are one POSIX `sh` script ([`files_script`], [`commands_script`]) run locally or over
//! SSH, whose output [`parse_files`] and [`parse_commands`] turn into
//! [`Completions`]. Nothing here runs anything.
use std::collections::HashSet;
use t3code_nvim_proto::response::{CompletionItem, Completions};

/// At most this many files are listed.
pub const MAX_FILES: usize = 20000;

/// Lists the files under `$1` (relative to it), one per line, at most [`MAX_FILES`] + 1 (the
/// extra one says the list was cut): `git ls-files` in a repository (tracked and untracked,
/// ignoring what git ignores), else `rg --files`, else `find`.
pub fn files_script() -> String {
    format!(
        r#"cd -- "$1" 2>/dev/null || {{ echo "no directory $1" >&2; exit 3; }}
if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  git -c core.quotePath=false ls-files --cached --others --exclude-standard 2>/dev/null
elif command -v rg >/dev/null 2>&1; then
  rg --files --hidden -g '!.git' 2>/dev/null
else
  find . -name .git -prune -o -type f -print 2>/dev/null | sed 's|^\./||'
fi | head -n {}
"#,
        MAX_FILES + 1
    )
}

/// The provider family whose skills and commands are looked for: `claude`, `codex`, or both
/// when the provider is unknown.
pub fn family(provider: Option<&str>) -> &'static str {
    let p = provider.unwrap_or("").to_ascii_lowercase();
    if p.contains("claude") {
        "claude"
    } else if p.contains("codex") {
        "codex"
    } else {
        "all"
    }
}

/// Prints a record per skill or command the provider family `$2` would find with `$1` as its
/// workspace (`$1` may be empty: user-level ones only): `\x1e<kind>\t<source>\t<name>` and
/// then the start of the file (its frontmatter).
///
/// - Claude Code: `.claude/skills/*/SKILL.md` and `.claude/commands/**/*.md` in the workspace
///   and its repository root, then in `~/.claude`, then in enabled plugins
///   (`~/.claude/plugins/installed_plugins.json`, named `plugin:name`).
/// - Codex: `.codex/skills` and `.agents/skills` (workspace, repository root, `$CODEX_HOME`,
///   `~/.agents`), and `$CODEX_HOME/prompts/*.md` (`prompts:name`).
pub fn commands_script() -> String {
    r#"emit() { printf '\036%s\t%s\t%s\n' "$1" "$2" "$3"; head -n 40 -- "$4" 2>/dev/null; printf '\n'; }
skills() { for f in "$1"/*/SKILL.md "$1"/.system/*/SKILL.md; do [ -f "$f" ] || continue; d=${f%/SKILL.md}; emit "$3" "$2" "$4${d##*/}" "$f"; done; }
commands() {
  [ -d "$1" ] || return 0
  find -L "$1" -name '*.md' -type f 2>/dev/null | sort | while IFS= read -r f; do
    n=${f#"$1"/}; n=${n%.md}; emit command "$2" "$3$(printf '%s' "$n" | tr / :)" "$f"
  done
}
ws=$1 fam=$2
dirs=
if [ -n "$ws" ] && cd -- "$ws" 2>/dev/null; then
  dirs=$(pwd)
  top=$(git rev-parse --show-toplevel 2>/dev/null)
  [ -n "$top" ] && [ "$top" != "$dirs" ] && dirs="$dirs
$top"
fi
if [ "$fam" != codex ]; then
  printf '%s\n' "$dirs" | while IFS= read -r d; do
    [ -n "$d" ] || continue
    skills "$d/.claude/skills" project skill ""; commands "$d/.claude/commands" project ""
  done
  skills "$HOME/.claude/skills" user skill ""; commands "$HOME/.claude/commands" user ""
  pj=$HOME/.claude/plugins/installed_plugins.json
  if [ -f "$pj" ]; then
    grep -o '"installPath": *"[^"]*"' "$pj" | sed 's/.*: *"//; s/"$//' | sort -u | while IFS= read -r ip; do
      [ -d "$ip" ] || continue
      p=${ip%/*}; p=${p##*/}
      if [ -f "$HOME/.claude/settings.json" ] && grep -q "\"$p@[^\"]*\": *false" "$HOME/.claude/settings.json"; then continue; fi
      skills "$ip/skills" "$p" skill "$p:"; commands "$ip/commands" "$p" "$p:"
    done
  fi
fi
if [ "$fam" != claude ]; then
  ch=${CODEX_HOME:-$HOME/.codex}
  printf '%s\n' "$dirs" | while IFS= read -r d; do
    [ -n "$d" ] || continue
    skills "$d/.codex/skills" project codex-skill ""; skills "$d/.agents/skills" project codex-skill ""
  done
  skills "$ch/skills" user codex-skill ""; skills "$HOME/.agents/skills" user codex-skill ""
  for f in "$ch"/prompts/*.md; do [ -f "$f" ] || continue; n=${f##*/}; emit command user "prompts:${n%.md}" "$f"; done
fi
exit 0
"#
    .to_string()
}

/// [`files_script`]'s output: the files, then every directory above them (`dir/`), each once.
pub fn parse_files(cwd: Option<String>, out: &str) -> Completions {
    let mut lines: Vec<&str> = out.lines().map(|l| l.trim_end_matches('\r')).filter(|l| !l.is_empty()).collect();
    let truncated = lines.len() > MAX_FILES;
    lines.truncate(MAX_FILES);
    let mut items = Vec::with_capacity(lines.len());
    let mut dirs = HashSet::new();
    let mut dir_items = vec![];
    for l in &lines {
        let mut at = 0;
        while let Some(i) = l[at..].find('/') {
            let d = &l[..at + i + 1];
            if dirs.insert(d.to_string()) {
                dir_items.push(CompletionItem { word: d.to_string(), kind: "dir".into(), info: None, source: None });
            }
            at += i + 1;
        }
        items.push(CompletionItem { word: l.to_string(), kind: "file".into(), info: None, source: None });
    }
    items.extend(dir_items);
    Completions { cwd, items, truncated }
}

/// Claude Code's own commands and bundled skills (no files to find them by).
const CLAUDE_BUILTIN: &[(&str, &str, &str)] = &[
    ("compact", "command", "Compact the conversation"),
    ("init", "command", "Write a CLAUDE.md for the codebase"),
    ("review", "command", "Review a pull request"),
    ("security-review", "skill", "Security review of the branch's pending changes"),
    ("code-review", "skill", "Review the current diff for bugs"),
    ("simplify", "skill", "Review the changed code for simplifications, then apply them"),
];

/// [`commands_script`]'s output as items, first of each name winning (workspace before user
/// before plugins). Skills that aren't user-invocable are left out. Claude skills and
/// commands are typed `/name`, Codex skills `$name`.
pub fn parse_commands(cwd: Option<String>, family: &str, out: &str) -> Completions {
    let mut items = vec![];
    let mut seen = HashSet::new();
    if family != "codex" {
        for (name, kind, info) in CLAUDE_BUILTIN {
            seen.insert(format!("/{name}"));
            items.push(CompletionItem {
                word: format!("/{name}"),
                kind: (*kind).into(),
                info: Some((*info).into()),
                source: Some("built-in".into()),
            });
        }
    }
    for rec in out.split('\x1e').skip(1) {
        let (head, body) = rec.split_once('\n').unwrap_or((rec, ""));
        let mut parts = head.splitn(3, '\t');
        let (Some(kind), Some(source), Some(name)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let fm = frontmatter(body);
        if fm.invocable == Some(false) {
            continue;
        }
        let (kind, sigil) = match kind {
            "codex-skill" => ("skill", "$"),
            "skill" => ("skill", "/"),
            _ => ("command", "/"),
        };
        // a skill's frontmatter name is its name (plugins keep their prefix)
        let name = match (&fm.name, kind, name.rsplit_once(':')) {
            (Some(n), "skill", Some((plugin, _))) => format!("{plugin}:{n}"),
            (Some(n), "skill", None) => n.clone(),
            _ => name.to_string(),
        };
        let word = format!("{sigil}{name}");
        if name.is_empty() || name.contains(char::is_whitespace) || !seen.insert(word.clone()) {
            continue;
        }
        items.push(CompletionItem { word, kind: kind.into(), info: fm.description, source: Some(source.to_string()) });
    }
    Completions { cwd, items, truncated: false }
}

/// What a skill's or command's frontmatter says.
#[derive(Debug, Default, PartialEq)]
struct Front {
    name: Option<String>,
    description: Option<String>,
    invocable: Option<bool>,
}

/// The `name`, `description` and `user-invocable` of a markdown file's YAML frontmatter (a
/// command without one is described by its first line of text).
fn frontmatter(body: &str) -> Front {
    let mut f = Front::default();
    let lines: Vec<&str> = body.lines().collect();
    let mut rest = &lines[..];
    if lines.first().map(|l| l.trim()) == Some("---") {
        let end = lines[1..].iter().position(|l| l.trim() == "---").map(|i| i + 1).unwrap_or(lines.len());
        let fm = &lines[1..end];
        rest = &lines[(end + 1).min(lines.len())..];
        let mut i = 0;
        while i < fm.len() {
            let l = fm[i];
            i += 1;
            if l.starts_with(char::is_whitespace) {
                continue;
            }
            let Some((k, v)) = l.split_once(':') else { continue };
            let mut v = v.trim().to_string();
            if v.is_empty() || v == ">" || v == "|" || v == ">-" || v == "|-" {
                // a block scalar: the indented lines below
                let mut parts = vec![];
                while i < fm.len() && (fm[i].starts_with(char::is_whitespace) || fm[i].trim().is_empty()) {
                    parts.push(fm[i].trim());
                    i += 1;
                }
                v = parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
            }
            let v = unquote(&v);
            match k.trim() {
                "name" if !v.is_empty() => f.name = Some(v),
                "description" if !v.is_empty() => f.description = Some(one_line(&v)),
                "user-invocable" | "user_invocable" => f.invocable = Some(v != "false"),
                _ => {}
            }
        }
    }
    if f.description.is_none() {
        f.description =
            rest.iter().map(|l| l.trim().trim_start_matches('#').trim()).find(|l| !l.is_empty()).map(one_line);
    }
    f
}

fn unquote(v: &str) -> String {
    let v = v.trim();
    for q in ['"', '\''] {
        if v.len() >= 2 && v.starts_with(q) && v.ends_with(q) {
            return v[1..v.len() - 1].replace("\\\"", "\"").replace("''", "'");
        }
    }
    v.to_string()
}

/// At most 200 characters, on one line.
fn one_line(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > 200 {
        format!("{}…", s.chars().take(199).collect::<String>())
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn run(script: &str, args: &[&str], home: &std::path::Path) -> String {
        let out = Command::new("sh")
            .arg("-c")
            .arg(script)
            .arg("t3")
            .args(args)
            .env("HOME", home)
            .env_remove("CODEX_HOME")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    fn write(p: &std::path::Path, s: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }

    #[test]
    fn files_are_listed_relative_with_their_directories() {
        let d = tempfile::tempdir().unwrap();
        write(&d.path().join("src/a/b.rs"), "");
        write(&d.path().join("README.md"), "");
        let out = run(&files_script(), &[d.path().to_str().unwrap()], d.path());
        let c = parse_files(Some("/w".into()), &out);
        let mut words: Vec<_> = c.items.iter().map(|i| (i.word.as_str(), i.kind.as_str())).collect();
        words.sort();
        assert_eq!(words, vec![("README.md", "file"), ("src/", "dir"), ("src/a/", "dir"), ("src/a/b.rs", "file")]);
        assert!(!c.truncated);
    }

    #[test]
    fn a_missing_directory_fails() {
        let out = Command::new("sh").arg("-c").arg(files_script()).arg("t3").arg("/no/such/dir").output().unwrap();
        assert!(!out.status.success());
    }

    #[test]
    fn claude_skills_and_commands_project_first() {
        let home = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let h = home.path();
        write(
            &h.join(".claude/skills/simplify/SKILL.md"),
            "---\nname: simplify\ndescription: >\n  Review the code\n  and fix it\n---\nbody",
        );
        write(&h.join(".claude/skills/hidden/SKILL.md"), "---\nname: hidden\nuser-invocable: false\n---\n");
        write(&h.join(".claude/commands/git/push.md"), "# Push the branch\n");
        write(
            &ws.path().join(".claude/skills/simplify/SKILL.md"),
            "---\nname: simplify\ndescription: \"project one\"\n---\n",
        );
        write(
            &ws.path().join(".claude/skills/deploy/SKILL.md"),
            "---\nname: deploy\ndescription: \"project one\"\n---\n",
        );
        let ip = h.join(".claude/plugins/cache/mk/cloudflare/1.0");
        write(&ip.join("skills/wrangler/SKILL.md"), "---\nname: wrangler\ndescription: Run wrangler\n---\n");
        write(
            &h.join(".claude/plugins/installed_plugins.json"),
            &format!("{{\"plugins\": {{\"cloudflare@mk\": [{{\"installPath\": \"{}\"}}]}}}}", ip.display()),
        );
        write(&h.join(".codex/prompts/fix.md"), "Fix it\n");
        let out = run(&commands_script(), &[ws.path().to_str().unwrap(), "claude"], h);
        let c = parse_commands(None, "claude", &out);
        let got: Vec<_> = c
            .items
            .iter()
            .map(|i| (i.word.as_str(), i.info.as_deref().unwrap_or(""), i.source.as_deref().unwrap_or("")))
            .collect();
        assert_eq!(
            got,
            vec![
                ("/compact", "Compact the conversation", "built-in"),
                ("/init", "Write a CLAUDE.md for the codebase", "built-in"),
                ("/review", "Review a pull request", "built-in"),
                ("/security-review", "Security review of the branch's pending changes", "built-in"),
                ("/code-review", "Review the current diff for bugs", "built-in"),
                ("/simplify", "Review the changed code for simplifications, then apply them", "built-in"),
                ("/deploy", "project one", "project"),
                ("/git:push", "Push the branch", "user"),
                ("/cloudflare:wrangler", "Run wrangler", "cloudflare"),
            ]
        );
    }

    #[test]
    fn codex_skills_are_dollar_and_prompts_are_slash() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        write(&h.join(".codex/skills/review/SKILL.md"), "---\nname: review\ndescription: Review\n---\n");
        write(&h.join(".codex/prompts/fix.md"), "---\ndescription: Fix it\n---\n");
        write(&h.join(".claude/skills/simplify/SKILL.md"), "---\nname: simplify\n---\n");
        let out = run(&commands_script(), &["", "codex"], h);
        let c = parse_commands(None, "codex", &out);
        let got: Vec<_> = c.items.iter().map(|i| (i.word.as_str(), i.kind.as_str())).collect();
        assert_eq!(got, vec![("$review", "skill"), ("/prompts:fix", "command")]);
    }

    #[test]
    fn families() {
        assert_eq!(family(Some("claudeAgent")), "claude");
        assert_eq!(family(Some("codex")), "codex");
        assert_eq!(family(None), "all");
    }
}
