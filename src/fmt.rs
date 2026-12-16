//! Human-friendly sizes, ages and duration parsing.

use anyhow::{bail, Result};
use std::time::{Duration, SystemTime};

/// Binary units with the labels Windows Explorer uses, so numbers match what people see.
pub fn bytes(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else if v >= 100.0 {
        format!("{v:.0} {}", U[i])
    } else {
        format!("{v:.1} {}", U[i])
    }
}

pub fn signed(d: i64) -> String {
    if d >= 0 {
        format!("+{}", bytes(d as u64))
    } else {
        format!("-{}", bytes(d.unsigned_abs()))
    }
}

pub fn days_since(t: SystemTime) -> f64 {
    SystemTime::now()
        .duration_since(t)
        .map(|d| d.as_secs_f64() / 86400.0)
        .unwrap_or(0.0)
}

pub fn ago(t: Option<SystemTime>) -> String {
    let Some(t) = t else { return "-".into() };
    span(days_since(t)) + " ago"
}

pub fn span(days: f64) -> String {
    if days < 1.0 / 24.0 {
        "<1 h".into()
    } else if days < 1.0 {
        format!("{:.0} h", days * 24.0)
    } else if days < 60.0 {
        format!("{days:.0} d")
    } else if days < 730.0 {
        format!("{:.0} mo", days / 30.4)
    } else {
        format!("{:.1} y", days / 365.25)
    }
}

/// Parse "90m", "12h", "7d", "2w".
pub fn parse_duration(s: &str) -> Result<Duration> {
    let s = s.trim();
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(s.len()));
    let n: f64 = num.parse().map_err(|_| anyhow::anyhow!("bad duration '{s}', try 7d or 12h"))?;
    let secs = match unit {
        "m" => 60.0,
        "h" => 3600.0,
        "" | "d" => 86400.0,
        "w" => 7.0 * 86400.0,
        _ => bail!("bad duration unit in '{s}', use m, h, d or w"),
    };
    Ok(Duration::from_secs_f64(n * secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(1536), "1.5 KB");
        assert_eq!(bytes(5 * 1024 * 1024 * 1024), "5.0 GB");
        assert_eq!(signed(-2048), "-2.0 KB");
        assert_eq!(parse_duration("7d").unwrap(), Duration::from_secs(7 * 86400));
        assert_eq!(parse_duration("12h").unwrap(), Duration::from_secs(12 * 3600));
        assert!(parse_duration("7x").is_err());
    }
}
