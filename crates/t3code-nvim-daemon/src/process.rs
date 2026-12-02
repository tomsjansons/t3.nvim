//! Process hygiene for `t3code-nvim serve` (rev 3 C4): detaching from the terminal and Zellij, and
//! turning SIGTERM / SIGINT into a graceful shutdown.
use crate::runtime::Msg;
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::sync::mpsc::Sender;

/// Detach: fork (the parent exits 0 at once), `setsid`, fork again (so the daemon can never
/// reacquire a terminal), `chdir /`, stdin from `/dev/null`, stdout and stderr appended to
/// `log` (mode 600). Call it before any thread exists.
pub fn daemonize(log: &Path) -> io::Result<()> {
    if let Some(dir) = log.parent() {
        std::fs::create_dir_all(dir)?;
    }
    rotate(log);
    let out = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(log)?;
    let null = std::fs::File::open("/dev/null")?;
    unsafe {
        match libc::fork() {
            -1 => return Err(io::Error::last_os_error()),
            0 => {}
            _ => libc::_exit(0),
        }
        if libc::setsid() == -1 {
            return Err(io::Error::last_os_error());
        }
        match libc::fork() {
            -1 => return Err(io::Error::last_os_error()),
            0 => {}
            _ => libc::_exit(0),
        }
        libc::umask(0o077);
        let _ = libc::chdir(c"/".as_ptr());
        libc::dup2(null.as_raw_fd(), 0);
        libc::dup2(out.as_raw_fd(), 1);
        libc::dup2(out.as_raw_fd(), 2);
        // nothing inherited from whoever started us stays open (a client's sockets, pipes)
        libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32);
    }
    std::mem::forget(out); // closed by close_range already
    std::mem::forget(null);
    Ok(())
}

/// The largest log kept as is: past it, it becomes `<log>.1` (replacing an older one).
pub const LOG_MAX: u64 = 5 << 20;

/// Rotate the log when it has grown past [`LOG_MAX`].
pub fn rotate(log: &Path) {
    if std::fs::metadata(log).is_ok_and(|m| m.len() > LOG_MAX) {
        let mut old = log.as_os_str().to_owned();
        old.push(".1");
        let _ = std::fs::rename(log, old);
    }
}

/// Ignore SIGHUP: the terminal or Zellij pane that started us going away is no reason to stop.
pub fn ignore_sighup() {
    unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
}

/// Drop every `ZELLIJ*` variable, so nothing the daemon runs talks to the session it happened
/// to be started from (Zellij is addressed explicitly, by session name). Call it before any
/// thread exists.
pub fn scrub_zellij_env() {
    let names: Vec<_> =
        std::env::vars_os().map(|(k, _)| k).filter(|k| k.to_string_lossy().starts_with("ZELLIJ")).collect();
    for k in names {
        std::env::remove_var(k);
    }
}

fn term_set() -> libc::sigset_t {
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        set
    }
}

/// Block SIGTERM and SIGINT in this thread (and so in every thread started after) and
/// deliver them to the hub as [`Msg::Stop`] from a thread of their own. A second one cuts a
/// graceful shutdown's drain short.
pub(crate) fn signal_thread(tx: Sender<Msg>) {
    let set = term_set();
    unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) };
    let spawned = std::thread::Builder::new().name("t3code-nvim-signals".into()).spawn(move || loop {
        let mut sig: libc::c_int = 0;
        if unsafe { libc::sigwait(&set, &mut sig) } != 0 {
            continue;
        }
        crate::log!("signal {sig}");
        if tx.send(Msg::Stop { graceful: true }).is_err() {
            return;
        }
    });
    if let Err(e) = spawned {
        crate::log!("could not start the signal thread: {e}");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn big_logs_rotate_to_dot_one() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("daemon.log");
        std::fs::write(&log, b"small").unwrap();
        super::rotate(&log);
        assert!(log.exists(), "small logs stay");
        std::fs::write(&log, vec![b'x'; (super::LOG_MAX + 1) as usize]).unwrap();
        super::rotate(&log);
        assert!(!log.exists());
        assert!(d.path().join("daemon.log.1").exists());
    }
}
