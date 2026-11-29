//! Writes `crates/t3z-proto/schema/protocol.json` (`cargo run -p t3z-proto --example schema`).
fn main() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/schema/protocol.json");
    let text = t3z_proto::schema::protocol_schema_text();
    let old = std::fs::read_to_string(path).unwrap_or_default();
    if old == text {
        println!("{path} is up to date");
    } else {
        std::fs::write(path, text).expect("writing the schema");
        println!("wrote {path}");
    }
}
