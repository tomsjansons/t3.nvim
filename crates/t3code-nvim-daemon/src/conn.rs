//! The Unix socket transport's connection side: an accept loop, and per client a reader
//! thread (bytes → frames → the hub) and a writer thread (the hub's frames → bytes).
//!
//! The writer reports what it wrote as `ClientDrained`, so the hub's queue accounting follows
//! the socket: a client that stops reading stalls its writer, its queue grows in the hub, and
//! the hub resets it. Frames the reader answers by itself (undecodable lines) skip that
//! accounting, since the hub never queued them.
use crate::runtime::Msg;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use t3code_nvim_hub::ClientId;
use t3code_nvim_proto::{codec, Decoder, ErrorKind, Frame, ProtoError};

/// Frames for one client's writer.
pub(crate) enum Out {
    /// A frame; `counted` when the hub queued it (and wants `ClientDrained` for it).
    Frame(Frame, bool),
    /// Hang up once what is queued before this is written.
    Close,
}

/// The hub thread's handle on a client's writer.
pub(crate) struct Writer {
    tx: Sender<Out>,
    stream: UnixStream,
}

impl Writer {
    /// Queue a frame the hub sent.
    pub fn send(&self, f: Frame) {
        let _ = self.tx.send(Out::Frame(f, true));
    }

    /// Queue a frame the transport answers by itself (not counted by the hub).
    pub fn send_raw(&self, f: Frame) {
        let _ = self.tx.send(Out::Frame(f, false));
    }

    /// Close the connection after the frames already queued.
    pub fn close_after(&self) {
        let _ = self.tx.send(Out::Close);
    }

    /// Close the connection now, even if the writer is stuck on a full socket (the reader
    /// then sees the end and reports the client gone).
    pub fn close(&self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }

    /// The socket, for closing it after the writer was dropped.
    pub fn stream(&self) -> Option<UnixStream> {
        self.stream.try_clone().ok()
    }
}

/// Live writer threads (a graceful shutdown waits for them to flush).
pub(crate) type LiveWriters = Arc<AtomicUsize>;

/// Accept connections until `stop` is set. The listener is polled (200 ms) so the loop notices
/// `stop` without needing a connection to wake it, even when the socket file is gone.
pub(crate) fn accept_loop(
    listener: UnixListener,
    tx: Sender<Msg>,
    stop: Arc<AtomicBool>,
    live: LiveWriters,
    sndbuf: Option<usize>,
) {
    use std::os::unix::io::AsRawFd;
    let mut next: ClientId = 1;
    if let Err(e) = listener.set_nonblocking(true) {
        crate::log!("listener: {e}");
    }
    while !stop.load(Ordering::SeqCst) {
        let mut pfd = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        if unsafe { libc::poll(&mut pfd, 1, 200) } <= 0 {
            continue;
        }
        let stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::Interrupted => {
                continue
            }
            Err(e) => {
                crate::log!("accept: {e}");
                std::thread::sleep(std::time::Duration::from_millis(50));
                continue;
            }
        };
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let _ = stream.set_nonblocking(false);
        let client = next;
        next += 1;
        if let Some(n) = sndbuf {
            crate::socket::set_sndbuf(&stream, n);
        }
        if let Err(e) = start_client(client, stream, &tx, &live) {
            crate::log!("client {client}: {e}");
        }
    }
}

fn start_client(client: ClientId, stream: UnixStream, tx: &Sender<Msg>, live: &LiveWriters) -> std::io::Result<()> {
    let (out_tx, out_rx) = channel::<Out>();
    let wstream = stream.try_clone()?;
    let handle = stream.try_clone()?;
    live.fetch_add(1, Ordering::SeqCst);
    let (wtx, wlive) = (tx.clone(), live.clone());
    let spawned = std::thread::Builder::new().name(format!("t3code-nvim-w{client}")).spawn(move || {
        writer(client, wstream, out_rx, &wtx);
        wlive.fetch_sub(1, Ordering::SeqCst);
    });
    if let Err(e) = spawned {
        live.fetch_sub(1, Ordering::SeqCst);
        return Err(e);
    }
    // the hub hears of the client before any of its frames (one channel, sent in order)
    if tx.send(Msg::Connected { client, writer: Writer { tx: out_tx, stream: handle } }).is_err() {
        return Ok(());
    }
    // only the hub thread holds the writer's queue: dropping it ends the writer
    let rtx = tx.clone();
    std::thread::Builder::new().name(format!("t3code-nvim-r{client}")).spawn(move || reader(client, stream, &rtx))?;
    Ok(())
}

fn reader(client: ClientId, mut stream: UnixStream, tx: &Sender<Msg>) {
    let mut dec = Decoder::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        for f in dec.feed(&buf[..n]) {
            match f {
                Ok(frame) => {
                    if tx.send(Msg::Frame { client, frame }).is_err() {
                        return;
                    }
                }
                Err(e) => drop(tx.send(Msg::Raw { client, frame: e.reply() })),
            }
        }
    }
    let _ = tx.send(Msg::Gone { client });
}

fn writer(client: ClientId, mut stream: UnixStream, rx: Receiver<Out>, tx: &Sender<Msg>) {
    while let Ok(first) = rx.recv() {
        let mut batch = vec![first];
        while batch.len() < 256 {
            match rx.try_recv() {
                Ok(o) => batch.push(o),
                Err(_) => break,
            }
        }
        let (mut frames, mut bytes, mut buf) = (0u64, 0u64, Vec::new());
        let mut close = false;
        for o in batch {
            let Out::Frame(f, counted) = o else {
                close = true;
                break;
            };
            let line = match codec::encode(&f) {
                Ok(l) => l,
                Err(e) => {
                    crate::log!("client {client}: dropping a frame: {e}");
                    // a response must still answer its request
                    match &f {
                        Frame::Response { id, .. } => codec::encode_error(
                            id.clone(),
                            &ProtoError::new(ErrorKind::Transport, "the response is too large"),
                        ),
                        _ => vec![],
                    }
                }
            };
            if counted {
                frames += 1;
                bytes += serde_json::to_string(&f).map(|s| s.len() as u64).unwrap_or(0);
            }
            buf.extend_from_slice(&line);
        }
        if stream.write_all(&buf).and_then(|_| stream.flush()).is_err() {
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
        if frames > 0 && tx.send(Msg::Drained { client, frames, bytes }).is_err() {
            return;
        }
        if close {
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
    }
}
