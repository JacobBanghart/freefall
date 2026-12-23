//! An app update in the middle of a session. Android ends the app to swap
//! it, then starts it again for its accessibility service, with no screen.
//! The session leaves a note while it is up; the updated app finds it and
//! connects again, so the user has nothing to tap.
//!
//! Only right after an update: a crash, a reboot or the user's own Stop
//! never brings a session back by itself.

use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

/// How often a session refreshes its note.
pub const EVERY: Duration = Duration::from_secs(5);
/// A note older than this is from a session that ended without saying so.
const FRESH: Duration = Duration::from_secs(120);

fn file() -> std::path::PathBuf {
    ferrotwin::platform::data_dir().join("session-up.json")
}

/// The session is up now, with Live on or off.
pub fn note(live: bool) {
    if let Some(id) = installed() {
        let _ = write(&file(), &id, live);
    }
}

/// The session ended: nothing to come back to.
pub fn clear() {
    let _ = std::fs::remove_file(file());
}

/// Once, at start: a session an update cut off, and whether Live was on.
pub fn cut_off() -> Option<bool> {
    let path = file();
    let found = take(&path, &installed()?, SystemTime::now());
    let _ = std::fs::remove_file(path);
    found
}

fn write(path: &Path, id: &str, live: bool) -> std::io::Result<()> {
    // Whole or not at all: the update can end the app at any moment.
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, json!({"install": id, "live": live}).to_string())?;
    std::fs::rename(tmp, path)
}

fn take(path: &Path, id: &str, now: SystemTime) -> Option<bool> {
    let written = std::fs::metadata(path).ok()?.modified().ok()?;
    let note: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let updated = note["install"].as_str().is_some_and(|was| was != id);
    // A clock set back reads as fresh: the note can't be from the future.
    let fresh = now.duration_since(written).unwrap_or_default() <= FRESH;
    (updated && fresh).then(|| note["live"] == true)
}

/// Which install this is: Android puts each one in a new random directory.
fn installed() -> Option<String> {
    install_dir(&std::fs::read_to_string("/proc/self/maps").ok()?)
}

fn install_dir(maps: &str) -> Option<String> {
    let package = format!("/{}-", crate::agent::APP_ID);
    maps.lines().find_map(|l| {
        let path = &l[l.find("/data/app/")?..];
        let at = path.find(&package)? + 1;
        let end = path[at..].find('/').map_or(path.len(), |e| at + e);
        Some(path[..end].to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_comes_back_only_right_after_an_update() {
        let path = std::env::temp_dir().join(format!("freefall-up-{}.json", std::process::id()));
        let now = SystemTime::now();
        assert_eq!(take(&path, "b", now), None, "no session was up");
        write(&path, "a", true).unwrap();
        assert_eq!(take(&path, "b", now), Some(true));
        assert_eq!(take(&path, "a", now), None, "the same install: not an update");
        assert_eq!(take(&path, "b", now + Duration::from_secs(300)), None, "long over");
        write(&path, "a", false).unwrap();
        assert_eq!(take(&path, "b", now), Some(false), "Live was off");
        std::fs::write(&path, "{").unwrap();
        assert_eq!(take(&path, "b", now), None);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn the_install_is_read_from_the_mapped_app() {
        let maps = "70-80 r-xp 0 fe:01 1 /system/lib64/libc.so\n\
                    80-90 r--p 0 fe:01 2 /data/app/~~aB==/com.other-x==/base.apk\n\
                    90-a0 r-xp 0 fe:01 3 /data/app/~~Zk1==/dev.freefall.android-Qw==/lib/arm64/libfreefall_android.so\n";
        assert_eq!(install_dir(maps).as_deref(), Some("/data/app/~~Zk1==/dev.freefall.android-Qw=="));
        assert_eq!(install_dir("70-80 r-xp 0 fe:01 1 /system/lib64/libc.so"), None);
    }
}
