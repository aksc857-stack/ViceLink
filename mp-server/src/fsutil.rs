// SPDX-License-Identifier: GPL-3.0-or-later
//! Crash-safe file writes and dated backups for the dedicated server's saved files
//! (`bans.txt`, `economy.txt`, `server.id`).

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Writes `bytes` to `path` so a crash or power cut leaves either the old or the new file, never
/// half of one: a temp file in the same folder, flushed to disk, then renamed over `path`.
/// On Unix the file is readable by the owner only (it may hold a secret or player IPs).
/// Callers log the error.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = path.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    let mut tmp_name = name.to_os_string();
    tmp_name.push(format!(".{}.tmp", std::process::id()));
    let tmp = path.with_file_name(tmp_name);
    let result = (|| {
        let mut opts = OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return result;
    }
    // The rename itself is only durable once the folder is flushed (Unix; Windows has no such call).
    #[cfg(unix)]
    {
        let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    Ok(())
}

/// Backups kept by `backup` and before a planned restart or shutdown.
pub const BACKUPS_KEPT: usize = 14;

/// Backup folder names are `YYYY-MM-DD_HHMM` (UTC), so name order is time order.
fn is_backup_name(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() == 15
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'_',
            _ => c.is_ascii_digit(),
        })
}

/// Which backup folders to delete so only the newest `keep` remain.
pub fn backups_to_prune(mut names: Vec<String>, keep: usize) -> Vec<String> {
    names.retain(|n| is_backup_name(n));
    names.sort();
    let extra = names.len().saturating_sub(keep);
    names.truncate(extra);
    names
}

/// Copies each existing file in `files` into `<data_dir>/backups/<stamp>/`, then deletes all but
/// the newest `keep` backups. Returns the folder and how many files were copied.
pub fn backup(data_dir: &Path, files: &[PathBuf], stamp: &str, keep: usize) -> io::Result<(PathBuf, usize)> {
    let root = data_dir.join("backups");
    let dest = root.join(stamp);
    std::fs::create_dir_all(&dest)?;
    let mut copied = 0;
    for f in files.iter().filter(|f| f.is_file()) {
        if let Some(name) = f.file_name() {
            std::fs::copy(f, dest.join(name))?;
            copied += 1;
        }
    }
    let names = std::fs::read_dir(&root)?
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    for old in backups_to_prune(names, keep) {
        let _ = std::fs::remove_dir_all(root.join(old));
    }
    Ok((dest, copied))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("g2mp_fsutil_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn write_atomic_replaces_and_leaves_no_temp() {
        let d = temp_dir("atomic");
        let f = d.join("bans.txt");
        write_atomic(&f, b"one").unwrap();
        write_atomic(&f, b"two").unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "two");
        let names: Vec<_> = std::fs::read_dir(&d).unwrap().filter_map(Result::ok).map(|e| e.file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("bans.txt")]);
        assert!(write_atomic(&d.join("missing").join("x.txt"), b"x").is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn backup_prune_keeps_newest() {
        let names = vec!["2026-12-01_0900".into(), "notes".into(), "2026-12-03_0100".into(), "2026-12-02_2359".into()];
        assert_eq!(backups_to_prune(names.clone(), 2), vec!["2026-12-01_0900".to_owned()]);
        assert!(backups_to_prune(names, 14).is_empty());
    }

    #[test]
    fn backup_copies_existing_files_and_prunes() {
        let d = temp_dir("backup");
        std::fs::write(d.join("server.ini"), "x").unwrap();
        for old in ["2020-01-01_0000", "2020-01-02_0000"] {
            std::fs::create_dir_all(d.join("backups").join(old)).unwrap();
        }
        let files = [d.join("server.ini"), d.join("economy.txt")];
        let (dest, n) = backup(&d, &files, "2026-12-13_1200", 2).unwrap();
        assert_eq!(n, 1);
        assert!(dest.join("server.ini").is_file());
        assert!(!d.join("backups").join("2020-01-01_0000").exists());
        assert!(d.join("backups").join("2020-01-02_0000").exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
