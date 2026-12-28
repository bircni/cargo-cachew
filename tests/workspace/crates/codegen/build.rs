fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let text = include_str!("../../shared/template.txt").trim();
    std::fs::write(out.join("gen.rs"), format!("pub const T: &str = {text:?};")).unwrap();
}
