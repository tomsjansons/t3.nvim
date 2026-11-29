//! The JSON-lines decoder on arbitrary bytes in arbitrary chunks: never panics, never buffers
//! past the limit, and every frame it yields encodes back and decodes the same. (Re-encoding
//! can be longer than the input, numbers are reformatted, so its size isn't checked.)
#![no_main]
use libfuzzer_sys::fuzz_target;
use t3code_nvim_proto::codec::{decode_line, encode_max, Decoder};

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
        let line = encode_max(&f, usize::MAX).expect("no limit");
        assert_eq!(line.iter().filter(|b| **b == b'\n').count(), 1);
        let back = decode_line(&line[..line.len() - 1]).expect("not blank").expect("decodes");
        assert_eq!(back, f);
    }
});
