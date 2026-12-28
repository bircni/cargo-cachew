pub const JSON: &str = include_str!("../../../shared/catalog.json");
pub fn valid() -> bool { JSON.trim().starts_with('{') && JSON.trim().ends_with('}') }
#[test] fn is_valid() { assert!(valid()); }
