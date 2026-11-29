//! Process hygiene for `t3z serve` (rev 3 C4): detaching from the terminal and Zellij, and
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
    }
    Ok(())
}

/// Ignore SIGHUP: the terminal or Zellij pane that started us going away is no reason to stop.
pub fn ignore_sighup() {
    unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
}

/// Drop every `ZELLIJ*` variable, so nothing the daemon runs talks to the session it happened
/// to be started from (Zellij is addressed explicitly, by session name). Call it before any
/// thread exists.
pub fn scrub_zellij_env() {
    let names: Vec<_> = std::env::vars_os().map(|(k, _)| k).filter(|k| k.to_string_lossy().starts_with("ZELLIJ")).collect();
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
    let spawned = std::thread::Builder::new().name("t3z-signals".into()).spawn(move || loop {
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
