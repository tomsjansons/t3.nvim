//! The Unix socket transport's file side: where the socket lives, the single-instance lock,
//! and binding over a stale socket.
//!
//! Start-on-demand (rev 3 I5): two clients may spawn a daemon at once. Each spawned daemon
//! takes `flock` on the lock file first; the loser exits 0 quietly. Only the winner unlinks a
//! stale socket (one left by a crashed daemon) and binds, so a live daemon's socket is never
//! removed.
use std::fs::File;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

/// The default socket: `$XDG_RUNTIME_DIR/t3code-nvim/sock`, else `/tmp/t3code-nvim-$UID/sock`.
pub fn default_socket() -> PathBuf {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d).join("t3code-nvim"),
        None => PathBuf::from(format!("/tmp/t3code-nvim-{}", unsafe { libc::getuid() })),
    };
    dir.join("sock")
}

/// Create the socket's directory (mode 700) if needed. An existing one must belong to us; its
/// mode is tightened to 700.
pub fn ensure_dir(dir: &Path) -> io::Result<()> {
    match std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::getuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a directory of ours", dir.display()),
        ));
    }
    if meta.mode() & 0o777 != 0o700 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// The single-instance lock, held until dropped.
#[derive(Debug)]
pub struct Lock {
    _file: File,
}

/// Prepare the socket's directory: the default one with [`ensure_dir`]; an explicit
/// `--socket`'s is only created if missing (its mode is the caller's business).
pub fn prepare_dir(sock: &Path) -> io::Result<()> {
    let Some(dir) = sock.parent() else { return Ok(()) };
    if sock == default_socket() {
        ensure_dir(dir)
    } else {
        std::fs::create_dir_all(dir)
    }
}

/// Take the lock without waiting: `None` when another daemon holds it.
pub fn try_lock(path: &Path) -> io::Result<Option<Lock>> {
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(Lock { _file: f }));
    }
    let e = io::Error::last_os_error();
    if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
        return Ok(None);
    }
    Err(e)
}

/// Bind the socket, unlinking a stale one first. Only call this holding the [`Lock`].
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    // no window in which the socket is reachable by others
    let old = unsafe { libc::umask(0o077) };
    let l = UnixListener::bind(path);
    unsafe { libc::umask(old) };
    let l = l?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(l)
}

/// Shrink a socket's send buffer (tests of slow clients).
pub fn set_sndbuf(s: &impl AsRawFd, bytes: usize) {
    let v = bytes as libc::c_int;
    unsafe {
        libc::setsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            &v as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
}
