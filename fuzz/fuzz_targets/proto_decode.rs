//! The JSON-lines decoder on arbitrary bytes in arbitrary chunks: never panics, never buffers
//! past the limit, and every frame it yields encodes back within the limit and decodes the same.
#![no_main]
use libfuzzer_sys::fuzz_target;
use t3z_proto::codec::{decode_line, encode_max, Decoder};

const MAX: usize = 4096;

fuzz_target!(|data: &[u8]| {
    // the first byte picks the chunk size, so splits land everywhere
    let Some((&cut, rest)) = data.split_first() else { return };
    let cut = (cut as usize % 64) + 1;
    let mut d = Decoder::with_max(MAX);
    let mut frames = vec![];
    for chunk in rest.chunks(cut) {
        for f in d.feed(chunk) {
            if let Ok(f) = f {
                frames.push(f);
            }
        }
        assert!(d.buffered() <= MAX);
    }
    let _ = d.finish();
    for f in frames {
        let line = encode_max(&f, MAX).expect("a decoded frame re-encodes within the limit");
        assert_eq!(line.iter().filter(|b| **b == b'\n').count(), 1);
        let back = decode_line(&line[..line.len() - 1]).expect("not blank").expect("decodes");
        assert_eq!(back, f);
    }
});
