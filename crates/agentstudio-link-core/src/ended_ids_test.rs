use super::*;

fn id(number: u64) -> RequestId {
    RequestId(number)
}

#[test]
fn numbers_forgotten_in_sequence_take_one_range_and_a_gap_stays_free() {
    let mut forgotten = ForgottenRequestIds::new();
    for number in 2..=1_026 {
        forgotten.insert(id(number));
    }
    assert_eq!(forgotten.ranges(), 1);
    assert_eq!(forgotten.floor(), None);
    assert!(forgotten.contains(id(2)));
    assert!(forgotten.contains(id(1_026)));
    assert_eq!(forgotten.lookup(id(500)), Some(ForgottenAs::Ended));
    assert!(!forgotten.contains(id(1)), "a number never ended is free");
    assert!(!forgotten.contains(id(1_027)));
}

#[test]
fn a_number_between_two_ranges_merges_them_into_one() {
    let mut forgotten = ForgottenRequestIds::new();
    for number in [1, 2, 3, 5, 6] {
        forgotten.insert(id(number));
    }
    assert_eq!(forgotten.ranges(), 2);
    assert!(!forgotten.contains(id(4)));
    forgotten.insert(id(4));
    assert_eq!(forgotten.ranges(), 1);
    for number in 1..=6 {
        assert!(forgotten.contains(id(number)));
    }
    assert!(!forgotten.contains(id(0)));
    assert!(!forgotten.contains(id(7)));
    // Inserting a number already held changes nothing.
    forgotten.insert(id(3));
    assert_eq!(forgotten.ranges(), 1);
}

#[test]
fn scattered_numbers_past_the_cap_fold_the_lowest_range_into_the_floor() {
    let mut forgotten = ForgottenRequestIds::new();
    // Every other number: no two touch, so each is its own range.
    for index in 0..(MAX_FORGOTTEN_ID_RANGES as u64 + 2) {
        forgotten.insert(id(10 + 2 * index));
    }
    assert_eq!(forgotten.ranges(), MAX_FORGOTTEN_ID_RANGES);
    assert_eq!(forgotten.floor(), Some(id(12)), "the two lowest folded");
    assert!(forgotten.contains(id(11)), "at or below the floor counts");
    assert!(!forgotten.contains(id(15)), "a gap above the floor is free");
    assert!(forgotten.contains(id(14)));
    // Only a kept range says the number itself ended; the floor cannot.
    assert_eq!(forgotten.lookup(id(14)), Some(ForgottenAs::Ended));
    assert_eq!(forgotten.lookup(id(11)), Some(ForgottenAs::AtOrBelowFloor));
    assert_eq!(forgotten.lookup(id(12)), Some(ForgottenAs::AtOrBelowFloor));
    assert_eq!(forgotten.lookup(id(15)), None);
    assert!(forgotten.tracked_bytes() <= FORGOTTEN_ID_RANGES_MAX_BYTES);
    // A number at or below the floor adds nothing.
    forgotten.insert(id(3));
    assert_eq!(forgotten.ranges(), MAX_FORGOTTEN_ID_RANGES);
}

#[test]
fn the_highest_number_coalesces_without_overflow() {
    let mut forgotten = ForgottenRequestIds::new();
    forgotten.insert(id(u64::MAX));
    forgotten.insert(id(u64::MAX - 1));
    assert_eq!(forgotten.ranges(), 1);
    assert!(forgotten.contains(id(u64::MAX)));
    assert!(!forgotten.contains(id(u64::MAX - 2)));
}
