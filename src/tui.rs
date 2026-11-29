//! The board's own widgets: a key reader (with bracketed paste), a filterable picker and a
//! multi-line text editor. They draw over the board pane, so paste and every key reach t3z
//! (Zellij's `prompt` popups take neither paste nor Ctrl+P / Ctrl+N).
use crate::util::*;
use std::collections::VecDeque;
use std::io::Write;
use unicode_width::UnicodeWidthChar;

#[derive(Debug, Clone, PartialEq)]
pub enum Key {
    Char(char),
    Ctrl(char), // Ctrl+letter, lower case ('j' = Ctrl+J / line feed)
    Alt(char),
    Enter,
    AltEnter,
    Tab,
    Backspace,
    Delete,
    Esc,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Paste(String),
    Other,
}

// ── terminal mode ──────────────────────────────────────────────────────────
/// No line buffering, no echo, no signals (Ctrl+C is a key), Enter stays \r (Ctrl+J is \n).
pub struct Raw {
    old: libc::termios,
}

impl Raw {
    pub fn enter() -> Option<Raw> {
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(0, &mut t) } != 0 {
            return None;
        }
        let r = Raw { old: t };
        r.on();
        Some(r)
    }
    pub fn on(&self) {
        let mut t = self.old;
        t.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN);
        t.c_iflag &= !(libc::ICRNL | libc::IXON);
        t.c_cc[libc::VMIN] = 1;
        t.c_cc[libc::VTIME] = 0;
        unsafe { libc::tcsetattr(0, libc::TCSADRAIN, &t) };
        out("\x1b[?2004h"); // bracketed paste
    }
    pub fn off(&self) {
        out("\x1b[?2004l");
        unsafe { libc::tcsetattr(0, libc::TCSADRAIN, &self.old) };
    }
}

pub fn out(s: &str) {
    let mut o = std::io::stdout().lock();
    let _ = o.write_all(s.as_bytes());
    let _ = o.flush();
}

fn stdin_ready(timeout: f64) -> bool {
    let mut fds = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
    unsafe { libc::poll(&mut fds, 1, (timeout * 1000.0) as i32) > 0 }
}

// ── keys ───────────────────────────────────────────────────────────────────
#[derive(Default)]
pub struct Keys {
    buf: Vec<u8>,
    queue: VecDeque<Key>,
    pub closed: bool,
}

enum Parse {
    Key(Key, usize),
    NeedMore,
}

fn parse(b: &[u8]) -> Parse {
    const PASTE_START: &[u8] = b"\x1b[200~";
    const PASTE_END: &[u8] = b"\x1b[201~";
    if b.starts_with(PASTE_START) {
        let rest = &b[PASTE_START.len()..];
        return match rest.windows(PASTE_END.len()).position(|w| w == PASTE_END) {
            Some(i) => {
                let s = String::from_utf8_lossy(&rest[..i]).replace("\r\n", "\n").replace('\r', "\n");
                Parse::Key(Key::Paste(s), PASTE_START.len() + i + PASTE_END.len())
            }
            None => Parse::NeedMore,
        };
    }
    if PASTE_START.starts_with(b) && b.len() > 1 {
        return Parse::NeedMore;
    }
    match b[0] {
        0x1b => {
            if b.len() == 1 {
                return Parse::NeedMore; // a lone Esc, or the start of a sequence
            }
            match b[1] {
                b'[' | b'O' => {
                    // CSI / SS3: parameters, then one final byte
                    let mut i = 2;
                    while i < b.len() && (0x20..0x40).contains(&b[i]) {
                        i += 1;
                    }
                    if i >= b.len() {
                        return Parse::NeedMore;
                    }
                    let params = std::str::from_utf8(&b[2..i]).unwrap_or("");
                    let k = match (b[i], params) {
                        (b'A', _) => Key::Up,
                        (b'B', _) => Key::Down,
                        (b'C', _) => Key::Right,
                        (b'D', _) => Key::Left,
                        (b'H', _) => Key::Home,
                        (b'F', _) => Key::End,
                        (b'~', "1" | "7") => Key::Home,
                        (b'~', "4" | "8") => Key::End,
                        (b'~', "3") => Key::Delete,
                        _ => Key::Other,
                    };
                    Parse::Key(k, i + 1)
                }
                b'\r' | b'\n' => Parse::Key(Key::AltEnter, 2),
                0x1b => Parse::Key(Key::Esc, 1),
                _ => match parse(&b[1..]) {
                    Parse::Key(Key::Char(ch), n) => Parse::Key(Key::Alt(ch), n + 1),
                    Parse::Key(_, n) => Parse::Key(Key::Other, n + 1),
                    Parse::NeedMore => Parse::NeedMore,
                },
            }
        }
        b'\r' => Parse::Key(Key::Enter, 1),
        b'\t' => Parse::Key(Key::Tab, 1),
        0x7f | 0x08 => Parse::Key(Key::Backspace, 1),
        c @ 0x00..=0x1f => Parse::Key(Key::Ctrl((c + 0x60) as char), 1),
        c => {
            let n = match c {
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf7 => 4,
                _ => 1,
            };
            if b.len() < n {
                return Parse::NeedMore;
            }
            match std::str::from_utf8(&b[..n]).ok().and_then(|s| s.chars().next()) {
                Some(ch) => Parse::Key(Key::Char(ch), n),
                None => Parse::Key(Key::Other, 1),
            }
        }
    }
}

impl Keys {
    fn fill(&mut self, timeout: f64) -> bool {
        if !stdin_ready(timeout) {
            return false;
        }
        let mut b = [0u8; 4096];
        let n = unsafe { libc::read(0, b.as_mut_ptr() as *mut libc::c_void, b.len()) };
        if n <= 0 {
            let e = std::io::Error::last_os_error().raw_os_error();
            if n == 0 || !matches!(e, Some(libc::EINTR) | Some(libc::EAGAIN)) {
                self.closed = true; // the pane's terminal is gone
            }
            return false;
        }
        self.buf.extend_from_slice(&b[..n as usize]);
        true
    }

    fn drain(&mut self, flush_partial: bool) {
        while !self.buf.is_empty() {
            match parse(&self.buf) {
                Parse::Key(k, n) => {
                    self.buf.drain(..n);
                    self.queue.push_back(k);
                }
                Parse::NeedMore if flush_partial && self.buf[0] == 0x1b && self.buf.len() == 1 => {
                    self.buf.clear();
                    self.queue.push_back(Key::Esc);
                }
                Parse::NeedMore => break,
            }
        }
    }

    /// The next key, waiting up to `timeout` seconds. None on timeout or a closed terminal.
    pub fn next(&mut self, timeout: f64) -> Option<Key> {
        let k = self.next_inner(timeout);
        if let (Some(k), Ok(p)) = (&k, std::env::var("T3Z_KEYLOG")) {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                let _ = writeln!(f, "{k:?}");
            }
        }
        k
    }

    fn next_inner(&mut self, timeout: f64) -> Option<Key> {
        if let Some(k) = self.queue.pop_front() {
            return Some(k);
        }
        if self.closed || !self.fill(timeout) {
            return None;
        }
        loop {
            self.drain(false);
            if !self.queue.is_empty() || self.buf.is_empty() {
                break;
            }
            // an incomplete sequence: more is on its way (a paste in pieces), or it was a lone Esc
            let wait = if self.buf.starts_with(b"\x1b[200~") { 1.0 } else { 0.03 };
            if !self.fill(wait) {
                if self.closed {
                    return None;
                }
                self.drain(true);
                if self.queue.is_empty() {
                    self.buf.clear(); // a truncated sequence: drop it
                }
                break;
            }
        }
        self.queue.pop_front()
    }
}

// ── drawing helpers ────────────────────────────────────────────────────────
fn cw(ch: char) -> usize {
    ch.width().unwrap_or(0)
}

pub fn dwidth(s: &str) -> usize {
    s.chars().map(cw).sum()
}

/// Cut to at most `w` display columns, with … when cut.
pub fn fit(s: &str, w: usize) -> String {
    if dwidth(s) <= w {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in s.chars() {
        if used + cw(ch) + 1 > w {
            break;
        }
        used += cw(ch);
        out.push(ch);
    }
    out + "…"
}

fn screen(lines: &[String], h: usize, cursor: Option<(usize, usize)>) {
    let mut s = String::from("\x1b[?25l\x1b[H");
    for (i, l) in lines.iter().take(h).enumerate() {
        if i > 0 {
            s.push_str("\r\n");
        }
        s.push_str(l);
        s.push_str("\x1b[0m\x1b[K");
    }
    s.push_str("\x1b[J");
    if let Some((row, col)) = cursor {
        s.push_str(&format!("\x1b[{};{}H\x1b[?25h", row + 1, col + 1));
    }
    out(&s);
}

// ── picker ─────────────────────────────────────────────────────────────────
/// Choose one of `items`. Type to filter; ↑↓, Ctrl+P / Ctrl+N (or Ctrl+K / Ctrl+J) to move;
/// Enter picks, Esc goes back. Returns the index into `items`.
pub fn pick(keys: &mut Keys, title: &str, items: &[String], hint: &str) -> Option<usize> {
    let mut query = String::new();
    let mut sel = 0usize;
    let mut top = 0usize;
    loop {
        let terms: Vec<String> = query.to_lowercase().split_whitespace().map(String::from).collect();
        let shown: Vec<usize> = (0..items.len())
            .filter(|&i| {
                let l = items[i].to_lowercase();
                terms.iter().all(|t| l.contains(t.as_str()))
            })
            .collect();
        sel = sel.min(shown.len().saturating_sub(1));
        let (w, h) = term_size();
        let room = h.saturating_sub(6).max(1);
        if sel < top {
            top = sel;
        }
        if sel >= top + room {
            top = sel + 1 - room;
        }
        let mut lines = vec![c(BOLD, &format!(" {}", fit(title, w.saturating_sub(2)))), String::new()];
        lines.push(format!(" {} {query}", c("38;5;75", "›")));
        let qrow = lines.len() - 1;
        for (row, &i) in shown.iter().enumerate().skip(top).take(room) {
            let text = format!(" {}", fit(&items[i], w.saturating_sub(2)));
            lines.push(if row == sel { format!("\x1b[7m{text}{}", " ".repeat(w.saturating_sub(dwidth(&text)))) } else { text });
        }
        if shown.is_empty() {
            lines.push(c(DIM, "   no match"));
        }
        while lines.len() < h.saturating_sub(2) {
            lines.push(String::new());
        }
        lines.push(c(DIM, &fit(&format!(" ↑↓ ^p ^n move · ⏎ pick · esc back{hint}"), w)));
        screen(&lines, h, Some((qrow, 3 + dwidth(&query))));
        let Some(k) = keys.next(0.5) else {
            if keys.closed {
                return None;
            }
            continue; // redraw (the pane may have been resized)
        };
        match k {
            Key::Esc | Key::Ctrl('c') | Key::Ctrl('g') => return None,
            Key::Enter => {
                if let Some(&i) = shown.get(sel) {
                    return Some(i);
                }
            }
            Key::Up | Key::Ctrl('p') | Key::Ctrl('k') => sel = sel.saturating_sub(1),
            Key::Down | Key::Ctrl('n') | Key::Ctrl('j') | Key::Tab => sel = (sel + 1).min(shown.len().saturating_sub(1)),
            Key::Backspace => {
                query.pop();
            }
            Key::Ctrl('u') => query.clear(),
            Key::Char(ch) => {
                query.push(ch);
                sel = 0;
            }
            Key::Paste(s) => {
                query.push_str(&squash(&s));
                sel = 0;
            }
            _ => {}
        }
    }
}

// ── editor ─────────────────────────────────────────────────────────────────
/// Lay `text` out in rows of `w` columns: (rows as char ranges, cursor row, cursor col).
fn layout(text: &[char], cursor: usize, w: usize) -> (Vec<(usize, usize)>, usize, usize) {
    let w = w.max(2);
    let mut rows = vec![];
    let (mut start, mut col) = (0usize, 0usize);
    let (mut crow, mut ccol) = (0, 0);
    for (i, &ch) in text.iter().enumerate() {
        if i == cursor {
            crow = rows.len();
            ccol = col;
        }
        if ch == '\n' {
            rows.push((start, i));
            start = i + 1;
            col = 0;
            continue;
        }
        if col + cw(ch) > w {
            rows.push((start, i));
            start = i;
            col = 0;
            if i == cursor {
                crow = rows.len();
                ccol = 0;
            }
        }
        col += cw(ch);
    }
    rows.push((start, text.len()));
    if cursor >= text.len() {
        crow = rows.len() - 1;
        ccol = col;
        if ccol >= w {
            rows.push((text.len(), text.len()));
            crow += 1;
            ccol = 0;
        }
    }
    (rows, crow, ccol)
}

pub struct EditOpts<'a> {
    pub title: &'a str,
    pub label: &'a str,
    pub multiline: bool,
    pub initial: &'a str,
    pub raw: Option<&'a Raw>, // to step out for $EDITOR
}

/// Edit text. Enter submits; Alt+Enter / Ctrl+J add a line (multiline); paste works;
/// Ctrl+O opens $EDITOR on it; Esc cancels (Err holds the text so far, to resume from).
pub fn edit(keys: &mut Keys, o: &EditOpts) -> Result<String, String> {
    let mut text: Vec<char> = o.initial.chars().collect();
    let mut cur = text.len();
    let mut top = 0usize;
    let mut note = String::new();
    loop {
        let (w, h) = term_size();
        let tw = w.saturating_sub(2).max(2);
        let (rows, crow, ccol) = layout(&text, cur, tw);
        let mut lines = vec![c(BOLD, &format!(" {}", fit(o.title, w.saturating_sub(2))))];
        lines.push(c(DIM, &format!(" {}", fit(o.label, w.saturating_sub(2)))));
        lines.push(String::new());
        let head = lines.len();
        let hint = if o.multiline {
            " ⏎ send · alt+⏎ / ^j new line · ^o $EDITOR · esc cancel"
        } else {
            " ⏎ ok · esc cancel"
        };
        let foot: Vec<String> = textwrap::wrap(hint, w.max(10)).into_iter().map(|l| c(DIM, &l)).collect();
        let room = h.saturating_sub(head + foot.len() + 1 + usize::from(!note.is_empty())).max(1);
        if crow < top {
            top = crow;
        }
        if crow >= top + room {
            top = crow + 1 - room;
        }
        for &(a, b) in rows.iter().skip(top).take(room) {
            lines.push(format!(" {}", text[a..b].iter().collect::<String>()));
        }
        while lines.len() < h.saturating_sub(foot.len() + usize::from(!note.is_empty())) {
            lines.push(String::new());
        }
        if !note.is_empty() {
            lines.push(format!(" {note}"));
        }
        lines.extend(foot);
        screen(&lines, h, Some((head + crow - top, 1 + ccol)));
        let Some(k) = keys.next(0.5) else {
            if keys.closed {
                return Err(text.iter().collect());
            }
            continue;
        };
        note.clear();
        let line_start = |cur: usize| text[..cur].iter().rposition(|&c| c == '\n').map(|i| i + 1).unwrap_or(0);
        let line_end = |cur: usize| text[cur..].iter().position(|&c| c == '\n').map(|i| cur + i).unwrap_or(text.len());
        match k {
            Key::Esc | Key::Ctrl('c') | Key::Ctrl('g') => {
                out("\x1b[?25l");
                return Err(text.iter().collect());
            }
            Key::Enter => {
                let s: String = text.iter().collect();
                if s.trim().is_empty() {
                    note = c("38;5;214", "empty");
                    continue;
                }
                out("\x1b[?25l");
                return Ok(s);
            }
            Key::AltEnter | Key::Ctrl('j') if o.multiline => {
                text.insert(cur, '\n');
                cur += 1;
            }
            Key::Char(ch) => {
                text.insert(cur, ch);
                cur += 1;
            }
            Key::Tab => {
                text.insert(cur, '\t');
                cur += 1;
            }
            Key::Paste(s) => {
                let s = if o.multiline { s } else { squash(&s) };
                let ins: Vec<char> = s.chars().collect();
                let n = ins.len();
                text.splice(cur..cur, ins);
                cur += n;
            }
            Key::Backspace | Key::Ctrl('h') if cur > 0 => {
                cur -= 1;
                text.remove(cur);
            }
            Key::Delete | Key::Ctrl('d') if cur < text.len() => {
                text.remove(cur);
            }
            Key::Left | Key::Ctrl('b') => cur = cur.saturating_sub(1),
            Key::Right | Key::Ctrl('f') => cur = (cur + 1).min(text.len()),
            Key::Home | Key::Ctrl('a') => cur = line_start(cur),
            Key::End | Key::Ctrl('e') => cur = line_end(cur),
            Key::Up | Key::Ctrl('p') | Key::Down | Key::Ctrl('n') => {
                // same column, one row up / down
                let up = matches!(k, Key::Up | Key::Ctrl('p'));
                let target = if up { crow.checked_sub(1) } else { Some(crow + 1).filter(|r| *r < rows.len()) };
                if let Some(r) = target {
                    let (a, b) = rows[r];
                    let mut col = 0;
                    cur = a;
                    while cur < b && col + cw(text[cur]) <= ccol {
                        col += cw(text[cur]);
                        cur += 1;
                    }
                }
            }
            Key::Ctrl('u') => {
                let a = line_start(cur);
                text.drain(a..cur);
                cur = a;
            }
            Key::Ctrl('k') => {
                let b = line_end(cur);
                text.drain(cur..b);
            }
            Key::Ctrl('w') => {
                let mut a = cur;
                while a > 0 && text[a - 1].is_whitespace() {
                    a -= 1;
                }
                while a > 0 && !text[a - 1].is_whitespace() {
                    a -= 1;
                }
                text.drain(a..cur);
                cur = a;
            }
            Key::Ctrl('o') if o.multiline => {
                let s: String = text.iter().collect();
                match in_editor(&s, o.raw) {
                    Some(s) => {
                        text = s.trim_end().chars().collect();
                        cur = text.len();
                    }
                    None => note = c("38;5;160", "couldn't run $EDITOR"),
                }
                out("\x1b[2J");
            }
            _ => {}
        }
    }
}

/// Edit `text` in $VISUAL / $EDITOR (default nvim, then vi), full screen in this pane.
fn in_editor(text: &str, raw: Option<&Raw>) -> Option<String> {
    let path = std::env::temp_dir().join(format!("t3z-new-{}.md", std::process::id()));
    std::fs::write(&path, text).ok()?;
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .ok()
        .filter(|e| !e.trim().is_empty())
        .unwrap_or_else(|| if which("nvim").is_some() { "nvim".into() } else { "vi".into() });
    if let Some(r) = raw {
        r.off();
    }
    out("\x1b[?25h\x1b[2J\x1b[H");
    let ok = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("sh")
        .arg(&path)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if let Some(r) = raw {
        r.on();
    }
    let res = std::fs::read_to_string(&path).ok();
    let _ = std::fs::remove_file(&path);
    if ok {
        res
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(b: &[u8]) -> Vec<Key> {
        let mut k = Keys { buf: b.to_vec(), ..Default::default() };
        k.drain(true);
        k.queue.into_iter().collect()
    }

    #[test]
    fn parses_keys() {
        assert_eq!(keys(b"a\x10\x0e\r"), vec![Key::Char('a'), Key::Ctrl('p'), Key::Ctrl('n'), Key::Enter]);
        assert_eq!(keys(b"\x1b[A\x1b[B\x1bOC\x1b[3~"), vec![Key::Up, Key::Down, Key::Right, Key::Delete]);
        assert_eq!(keys(b"\x1b\r\x1bx\x1b"), vec![Key::AltEnter, Key::Alt('x'), Key::Esc]);
        assert_eq!(keys("é€".as_bytes()), vec![Key::Char('é'), Key::Char('€')]);
        assert_eq!(keys(b"\x1b[200~line 1\r\nline 2\x1b[201~z"), vec![Key::Paste("line 1\nline 2".into()), Key::Char('z')]);
        // a paste still arriving waits for its end
        let mut k = Keys { buf: b"\x1b[200~half".to_vec(), ..Default::default() };
        k.drain(false);
        assert!(k.queue.is_empty() && !k.buf.is_empty());
    }

    #[test]
    fn lays_out_text() {
        let t: Vec<char> = "abcdef\ngh".chars().collect();
        let (rows, r, c) = layout(&t, t.len(), 4);
        assert_eq!(rows, vec![(0, 4), (4, 6), (7, 9)]);
        assert_eq!((r, c), (2, 2));
        let (_, r, c) = layout(&t, 5, 4);
        assert_eq!((r, c), (1, 1));
    }
}
