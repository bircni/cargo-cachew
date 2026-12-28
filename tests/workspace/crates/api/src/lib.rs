pub const LOGO: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../shared/logo.bin"));
pub fn ok() -> bool { catalog::valid() }
#[test] fn uses_catalog() { assert!(ok()); }
