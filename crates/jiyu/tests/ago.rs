use jiyu::daemon::starts::ago;

#[test]
fn how_long_ago_turns_to_minutes_at_ninety_seconds_and_to_hours_at_ninety_minutes() {
    assert_eq!(ago(1), "1 second ago");
    assert_eq!(ago(89), "89 seconds ago");
    assert_eq!(ago(90), "1 minute ago");
    assert_eq!(ago(90 * 60 - 1), "89 minutes ago");
    assert_eq!(ago(90 * 60), "1 hour ago");
    assert_eq!(ago(3 * 3600), "3 hours ago");
}
