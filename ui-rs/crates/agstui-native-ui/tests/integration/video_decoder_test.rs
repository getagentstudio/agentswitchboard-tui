#[test]
#[ignore = "release-only, requires the pinned video-disabled archive"]
fn decoder_reports_unavailable() {
    crate::shell_schedule::one_worker!();
    let app = opentui::app::App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let video = opentui::widget::VideoView::new(&app);
    assert!(video.open("unavailable.mp4").is_err());
    assert_eq!(
        video.last_error().as_deref(),
        Some("video decoding is unavailable on this target")
    );
}
