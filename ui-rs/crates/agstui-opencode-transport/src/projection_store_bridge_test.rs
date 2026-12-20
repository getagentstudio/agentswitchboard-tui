use super::viewport_keep;
#[test]
fn keeps_only_the_visible_slice() {
    let rows = (0..400).map(|n| n.to_string()).collect::<Vec<_>>();
    let keep = viewport_keep(&rows, 100..125, String::as_str).unwrap();
    assert_eq!((keep.oldest, keep.newest), ("100".into(), "124".into()));
    assert_eq!(
        viewport_keep(&rows, 390..500, String::as_str)
            .unwrap()
            .newest,
        "399"
    );
    assert!(viewport_keep(&rows, 400..500, String::as_str).is_none());
    assert!(viewport_keep(&rows, 12..12, String::as_str).is_none());
}
