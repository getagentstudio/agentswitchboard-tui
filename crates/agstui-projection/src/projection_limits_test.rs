use super::{ProjectionLimits, ProjectionLimitsError as Error};
#[test]
fn limits_validate_each_bound_before_open() {
    assert_eq!(
        ProjectionLimits::default(),
        ProjectionLimits::new(400, 4 * 1024 * 1024, 60, 1280 * 1024, 600, 256 * 1024).unwrap()
    );
    for ((messages, bytes, page, cap, search, live), error) in [
        ((0, 10, 1, 1, 1, 1024), Error::ZeroRetainedMessages),
        ((1, 0, 1, 1, 1, 1024), Error::ZeroRetainedBytes),
        ((1, 1, 0, 1, 1, 1024), Error::InvalidPageMessageLimit),
        ((201, 1, 201, 1, 1, 1024), Error::InvalidPageMessageLimit),
        (
            (1, 1, 2, 1, 1, 1024),
            Error::PageMessagesExceedRetained {
                page: 2,
                retained: 1,
            },
        ),
        ((1, 1, 1, 0, 1, 1024), Error::InvalidPageMaxBytes),
        ((1, 1, 1, 2, 1, 1024), Error::InvalidPageMaxBytes),
        ((1, 1, 1, 1, 0, 1024), Error::InvalidSearchOpenLimit),
        ((1, 1, 1, 1, 601, 1024), Error::InvalidSearchOpenLimit),
        ((1, 1, 1, 1, 1, 1023), Error::LivePieceBudgetTooSmall),
    ] {
        assert_eq!(
            ProjectionLimits::new(messages, bytes, page, cap, search, live),
            Err(error)
        );
    }
    assert!(ProjectionLimits::new(200, 1, 200, 1, 600, 1024).is_ok());
}
