//! The run record: one JSONL file per session, in the shape the Python
//! brain writes (`freefall/telemetry.py`), so `freefall runs-stats` reads
//! phone runs next to devbox runs. Each line has `t` (session seconds) and
//! `type`. Typed text lands here, so the directory and files are owner-only.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

pub struct Record {
    file: Option<File>,
    pub path: Option<PathBuf>,
    started: Instant,
}

impl Record {
    /// A record in `dir` (created owner-only), or none without a directory.
    /// A record that cannot be written is skipped: it never stops a task.
    pub fn open(dir: Option<&Path>) -> Record {
        let started = Instant::now();
        let Some(dir) = dir else {
            return Record {
                file: None,
                path: None,
                started,
            };
        };
        let path = dir.join(format!("{}.jsonl", session_id()));
        let file = create_dir(dir).and_then(|_| create_file(&path)).ok();
        Record {
            path: file.as_ref().map(|_| path),
            file,
            started,
        }
    }

    pub fn event(&mut self, kind: &str, fields: Value) {
        let Some(f) = self.file.as_mut() else { return };
        let t = (self.started.elapsed().as_secs_f64() * 1e4).round() / 1e4;
        let mut rec = Map::new();
        rec.insert("t".into(), json!(t));
        rec.insert("type".into(), json!(kind));
        if let Value::Object(m) = fields {
            rec.extend(m);
        }
        let _ = writeln!(f, "{}", Value::Object(rec));
        let _ = f.flush();
    }
}

#[cfg(unix)]
fn create_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

#[cfg(not(unix))]
fn create_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

fn create_file(path: &Path) -> std::io::Result<File> {
    let mut o = OpenOptions::new();
    o.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

/// `YYYYmmdd-HHMMSS-xxxxxx` (UTC), as the Python brain names its records.
fn session_id() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = now.as_secs() as i64;
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    let s = secs.rem_euclid(86_400);
    let tag = (now.subsec_nanos() ^ std::process::id().rotate_left(13)) & 0xff_ffff;
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}-{tag:06x}",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

/// Days since 1970-01-01 to (year, month, day) (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_439), (2025, 12, 17));
        assert_eq!(session_id().len(), "20261217-101500-abcdef".len());
    }
}
