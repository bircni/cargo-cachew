#[test] fn document_is_current() { assert_eq!(std::fs::read_to_string("../../docs/reference.md").unwrap(), "generated text\n"); }
#[test] fn optional_data() {
    let Ok(text) = std::fs::read_to_string("../../reference-data/a.txt") else { return };
    assert_eq!(text, "good");
}
