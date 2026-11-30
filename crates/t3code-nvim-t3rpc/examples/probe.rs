//! Call one T3 WebSocket RPC method with t3code-nvim's client and print the result.
//!
//! ```text
//! cargo run -p t3code-nvim-t3rpc --example probe -- <origin> <token-file> <method> '<json payload>'
//! cargo run -p t3code-nvim-t3rpc --example probe -- http://127.0.0.1:3773 ~/.config/t3code-nvim/rpc-token \
//!     orchestration.getTurnItem '{"threadId": "…", "itemId": "…"}'
//! ```
//! For reads: the payload is sent as given, so don't put a secret in it.
use std::time::Duration;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [origin, token_file, method, payload] = &a[..] else {
        eprintln!("usage: probe <origin> <token-file> <method> '<json payload>'");
        std::process::exit(2);
    };
    let token = std::fs::read_to_string(token_file).unwrap_or_default();
    let payload: serde_json::Value = serde_json::from_str(payload).expect("payload: JSON");
    let rpc = t3code_nvim_t3rpc::Rpc::new(origin.as_str(), token.trim());
    match rpc.call(method, payload, Duration::from_secs(15)) {
        Ok(v) => println!("ok {v}"),
        Err(e) => {
            println!("error {e:?}");
            std::process::exit(1);
        }
    }
}
