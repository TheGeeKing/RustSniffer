use chrono::{DateTime, Local};

/// Formats a byte count with binary units, e.g. `1.5 GB`.
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut value = n as f64;
    let mut unit = 0;
    // 1023.95 would round up to "1024.0", so move to the next unit first.
    while value >= 1023.95 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{n} B") } else { format!("{value:.1} {}", UNITS[unit]) }
}

/// Formats an integer with thousands separators.
pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Formats a duration in its two largest units, e.g. `1 year 3 months`.
pub fn age(seconds: u64) -> String {
    const UNITS: [(&str, u64); 6] = [
        ("year", 31_556_952),
        ("month", 2_629_746),
        ("day", 86_400),
        ("hour", 3600),
        ("minute", 60),
        ("second", 1),
    ];
    let first = UNITS.iter().position(|&(_, size)| seconds >= size).unwrap_or(UNITS.len() - 1);
    let mut rest = seconds;
    let mut parts = Vec::new();
    for (name, size) in UNITS.iter().skip(first).take(2) {
        let n = rest / size;
        rest %= size;
        if n > 0 || parts.is_empty() {
            parts.push(format!("{n} {name}{}", if n == 1 { "" } else { "s" }));
        }
    }
    parts.join(" ")
}

/// Seconds since 1970 now.
pub fn now() -> u32 {
    Local::now().timestamp().clamp(0, u32::MAX as i64) as u32
}

/// Formats a file time in the local time zone. Empty when unknown.
pub fn time(seconds: u32, pattern: &str) -> String {
    match DateTime::from_timestamp(seconds as i64, 0) {
        Some(time) if seconds > 0 => time.with_timezone(&Local).format(pattern).to_string(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1536), "1.5 KB");
        assert_eq!(bytes(1024 * 1024 - 1), "1.0 MB");
    }

    #[test]
    fn formats_counts() {
        assert_eq!(count(7), "7");
        assert_eq!(count(1000), "1,000");
        assert_eq!(count(1234567), "1,234,567");
    }

    #[test]
    fn formats_ages() {
        assert_eq!(age(0), "0 seconds");
        assert_eq!(age(61), "1 minute 1 second");
        assert_eq!(age(86_400), "1 day");
        assert_eq!(age(31_556_952 + 3 * 2_629_746), "1 year 3 months");
    }
}
