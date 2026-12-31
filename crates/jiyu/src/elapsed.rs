use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

pub fn seconds(count: u64) -> String {
    plural(count, "second")
}

pub fn ago(seconds: u64) -> String {
    let said = if seconds < 90 {
        plural(seconds, "second")
    } else if seconds < 90 * 60 {
        plural(seconds / 60, "minute")
    } else {
        plural(seconds / 3600, "hour")
    };
    format!("{said} ago")
}

fn plural(count: u64, unit: &str) -> String {
    if count == 1 {
        format!("1 {unit}")
    } else {
        format!("{count} {unit}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_are_said_the_way_a_person_says_them() {
        assert_eq!(seconds(1), "1 second");
        assert_eq!(seconds(24), "24 seconds");
        assert_eq!(ago(0), "0 seconds ago");
        assert_eq!(ago(45), "45 seconds ago");
        assert_eq!(ago(89), "89 seconds ago");
        assert_eq!(ago(90), "1 minute ago");
        assert_eq!(ago(120), "2 minutes ago");
        assert_eq!(ago(90 * 60 - 1), "89 minutes ago");
        assert_eq!(ago(90 * 60), "1 hour ago");
        assert_eq!(ago(60 * 60 * 3), "3 hours ago");
    }
}
