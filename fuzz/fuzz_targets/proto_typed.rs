//! Typed parsing of arbitrary frames: requests and events that parse convert back to frames
//! that parse to the same value; the handshake never panics.
#![no_main]
use libfuzzer_sys::fuzz_target;
use t3code_nvim_proto::{decode_line, Event, Frame, Request, Session};

fuzz_target!(|data: &[u8]| {
    let mut session = Session::new("0.2.0");
    for line in data.split(|b| *b == b'\n') {
        let Some(Ok(f)) = decode_line(line) else { continue };
        match &f {
            Frame::Request { .. } => {
                if let Ok((id, req)) = Request::from_frame(&f) {
                    let again = req.to_frame(id.clone());
                    assert_eq!(Request::from_frame(&again).unwrap(), (id, req.clone()));
                    assert_eq!(again.method(), Some(req.method()));
                }
            }
            Frame::Notification { .. } => {
                if let Ok(Some(ev)) = Event::from_frame(&f) {
                    let again = ev.to_frame();
                    assert_eq!(Event::from_frame(&again).unwrap(), Some(ev));
                }
            }
            Frame::Response { .. } => {}
        }
        let _ = session.accept(f);
    }
});
