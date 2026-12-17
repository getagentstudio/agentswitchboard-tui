use super::*;

#[test]
fn control_outranks_on_screen_which_outranks_background() {
    assert!(OfferClass::Control < OfferClass::OnScreen);
    assert!(OfferClass::OnScreen < OfferClass::Background);
    assert!(OfferClass::Control.quiche_urgency() < OfferClass::OnScreen.quiche_urgency());
    assert!(OfferClass::OnScreen.quiche_urgency() < OfferClass::Background.quiche_urgency());
    assert_eq!(OfferClass::Control.quiche_urgency(), 0);
}

#[test]
fn page_and_follow_class_depends_only_on_the_screen() {
    for kind in [StreamKind::LiveFollow, StreamKind::Page] {
        assert_eq!(OfferClass::for_stream(kind, true), OfferClass::OnScreen);
        assert_eq!(OfferClass::for_stream(kind, false), OfferClass::Background);
    }
    assert_eq!(
        OfferClass::for_stream(StreamKind::Control, false),
        OfferClass::Control
    );
}
