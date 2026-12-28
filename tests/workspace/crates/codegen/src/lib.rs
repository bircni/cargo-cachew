include!(concat!(env!("OUT_DIR"), "/gen.rs"));
#[test] fn t() { assert_eq!(T, "template"); }
