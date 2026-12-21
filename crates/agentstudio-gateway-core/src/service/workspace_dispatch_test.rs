use super::relative_entry;
#[test]
fn file_results_are_strictly_relative() {
    for path in [
        "",
        "/outside",
        "../x",
        "src/../file",
        "src//file",
        "src/./file",
        "a\0b",
        "C:\\tmp",
        "file:///local",
    ] {
        assert!(!relative_entry(path), "{path}");
    }
    assert!(relative_entry("src/main.rs"));
}
