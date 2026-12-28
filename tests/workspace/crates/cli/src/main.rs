fn main() { println!("{}", catalog_len()); }
fn catalog_len() -> usize { api::LOGO.len() }
#[test] fn works() { assert!(api::ok()); }
