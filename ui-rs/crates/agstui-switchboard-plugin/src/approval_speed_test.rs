use super::{NAME, Offer, approval, fixture_for, text};
fn large_request(pages: usize) {
    let mut item = approval(true);
    if let Offer::ProviderApproval { description, .. } = &mut item {
        *description = Some("0123456789abcdef".repeat(65536));
    }
    let fixture = fixture_for(item);
    for page in 0..=pages {
        if page > 0 {
            fixture.key(NAME, "pagedown");
        }
        let frame = text(&fixture.view(NAME, (80, 30)));
        assert!(frame.contains("0123456789abcdef") && frame.contains("more below"));
    }
}

#[test]
fn mebibyte_first_draw() {
    large_request(0);
}

#[test]
fn mebibyte_ten_page_keys() {
    large_request(10);
}

#[test]
fn mebibyte_six_hundred_page_keys() {
    large_request(600);
}
