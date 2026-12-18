//! The weekly heads-up: one Windows notification when the disk grew noticeably, run by the
//! daily scheduled snapshot. At most once every 6 days.

use crate::{diff, fmt, snapshot};
use chrono::Utc;
use std::fs;
use std::path::Path;

const MIN_GROWTH: i64 = 2 * 1024 * 1024 * 1024;

/// The text of this week's note, or None when there is nothing worth saying.
pub fn weekly_text(home: &Path) -> Option<String> {
    let list = snapshot::list_in(&snapshot::dir_in(home));
    let newest = list.last()?;
    let base = snapshot::pick_base(&list, newest, chrono::Duration::days(7))?;
    if newest.taken_at - base.taken_at < chrono::Duration::days(6) {
        return None;
    }
    let (old, new) = (snapshot::Snapshot::load(&base.path).ok()?, snapshot::Snapshot::load(&newest.path).ok()?);
    let d = diff::diff(&old, &new, 100 * 1024 * 1024);
    let total: i64 = d.roots.iter().map(|r| r.delta).sum();
    if total < MIN_GROWTH {
        return None;
    }
    let top = d.changes.iter().filter(|c| c.delta > 0).max_by_key(|c| c.delta);
    let mostly = top
        .map(|c| format!(", mostly {} (+{})", crate::web::friendly_path(&c.path), fmt::bytes(c.delta as u64)))
        .unwrap_or_default();
    Some(format!("Your disk grew {} this week{mostly}. Open whatgrew to see what can go.", fmt::bytes(total as u64)))
}

pub fn weekly(home: &Path) {
    let stamp = home.join("last_note");
    let recent = fs::metadata(&stamp)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|e| e.as_secs() < 6 * 86400);
    if recent {
        return;
    }
    if let Some(text) = weekly_text(home) {
        show("whatgrew", &text);
        let _ = fs::write(&stamp, Utc::now().to_rfc3339());
    }
}

/// A Windows toast through PowerShell's own app id (no install or registration needed).
/// The text travels in environment variables and is XML-escaped there, never pasted into code.
pub fn show(title: &str, body: &str) {
    #[cfg(windows)]
    {
        const PS: &str = r#"
[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null
[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] > $null
$t = [Security.SecurityElement]::Escape($env:WG_TITLE); $b = [Security.SecurityElement]::Escape($env:WG_BODY)
$x = New-Object Windows.Data.Xml.Dom.XmlDocument
$x.LoadXml("<toast><visual><binding template='ToastGeneric'><text>$t</text><text>$b</text></binding></visual></toast>")
$id = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($id).Show([Windows.UI.Notifications.ToastNotification]::new($x))
"#;
        let _ = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", PS])
            .env("WG_TITLE", title)
            .env("WG_BODY", body)
            .status();
    }
    #[cfg(not(windows))]
    println!("{title}: {body}");
}