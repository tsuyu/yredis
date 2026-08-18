//! Formatting helpers shared by every view.

pub fn fmt_bytes(bytes: f64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    if !bytes.is_finite() {
        return "-".into();
    }
    if bytes.abs() < 1024.0 {
        return format!("{bytes:.0} B");
    }
    let mut value = bytes;
    let mut unit = 0;
    while value.abs() >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.2} {}", UNITS[unit])
}

pub fn fmt_count(value: f64) -> String {
    if !value.is_finite() {
        return "-".into();
    }
    let value = value.round() as i64;
    let text = value.abs().to_string();
    let mut grouped = String::new();
    for (i, ch) in text.chars().enumerate() {
        if i > 0 && (text.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    if value < 0 {
        format!("-{grouped}")
    } else {
        grouped
    }
}

pub fn fmt_rate(value: f64) -> String {
    if value >= 1000.0 {
        format!("{}/s", fmt_count(value))
    } else if value >= 10.0 {
        format!("{value:.0}/s")
    } else {
        format!("{value:.1}/s")
    }
}

/// `18d 04h`, `4h 12m`, `42s`.
pub fn fmt_duration(secs: i64) -> String {
    if secs < 0 {
        return "-".into();
    }
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3600;
    let minutes = (secs % 3600) / 60;
    let seconds = secs % 60;
    if days > 0 {
        format!("{days}d {hours:02}h")
    } else if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds:02}s")
    } else {
        format!("{seconds}s")
    }
}

/// Redis TTL semantics: -1 no expiry, -2 key missing.
pub fn fmt_ttl(ttl: i64) -> String {
    match ttl {
        -1 => "no expiry".into(),
        -2 => "missing".into(),
        secs => fmt_duration(secs),
    }
}

pub fn fmt_ms(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{:.2} s", ms / 1000.0)
    } else if ms >= 1.0 {
        format!("{ms:.1} ms")
    } else {
        format!("{:.0} us", ms * 1000.0)
    }
}

pub fn fmt_percent(fraction: f64) -> String {
    format!("{:.1}%", fraction * 100.0)
}

pub fn fmt_time(ts: chrono::DateTime<chrono::Local>) -> String {
    ts.format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Unix seconds to a local wall-clock string.
pub fn fmt_unix(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| "-".into())
}

pub fn ago(ts: chrono::DateTime<chrono::Local>) -> String {
    let secs = (chrono::Local::now() - ts).num_seconds();
    format!("{} ago", fmt_duration(secs.max(0)))
}

/// Shortens a long key or value for a table cell.
pub fn ellipsize(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max.saturating_sub(3)).collect();
    format!("{head}...")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_scale() {
        assert_eq!(fmt_bytes(512.0), "512 B");
        assert_eq!(fmt_bytes(2048.0), "2.00 KB");
        assert_eq!(fmt_bytes(3.0 * 1024.0 * 1024.0 * 1024.0), "3.00 GB");
    }

    #[test]
    fn counts_group() {
        assert_eq!(fmt_count(8421.0), "8,421");
        assert_eq!(fmt_count(184_291.0), "184,291");
        assert_eq!(fmt_count(0.0), "0");
    }

    #[test]
    fn durations_read_like_the_spec() {
        assert_eq!(fmt_duration(18 * 86_400 + 4 * 3600), "18d 04h");
        assert_eq!(fmt_duration(42), "42s");
        assert_eq!(fmt_ttl(-1), "no expiry");
    }
}
