//! `ThreadKey` parsing: never panics, and what parses prints back to the same string.
#![no_main]
use libfuzzer_sys::fuzz_target;
use t3code_nvim_model::ThreadKey;

fuzz_target!(|s: &str| {
    if let Ok(k) = s.parse::<ThreadKey>() {
        assert_eq!(k.to_string(), s);
        assert!(!k.env().contains(':') && !k.env().is_empty() && !k.thread().is_empty());
        assert_eq!(ThreadKey::new(k.env(), k.thread()).as_ref(), Ok(&k));
        let json = serde_json::to_string(&k).unwrap();
        assert_eq!(serde_json::from_str::<ThreadKey>(&json).unwrap(), k);
    }
});
