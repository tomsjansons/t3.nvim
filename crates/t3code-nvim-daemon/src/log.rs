//! The daemon's log: timestamped lines on stderr (a detached daemon's stderr is
//! `~/.cache/t3code-nvim/daemon.log`).

/// One log line (best effort; a closed stderr is ignored).
pub fn line(msg: std::fmt::Arguments) {
    use std::io::Write;
    let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let _ = writeln!(std::io::stderr().lock(), "{ts} {msg}");
}

/// `log!("…", args)`: a timestamped line on stderr.
#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { $crate::log::line(format_args!($($t)*)) };
}
