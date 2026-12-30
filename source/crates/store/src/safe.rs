//! looney.db after a power cut or a bad disk: is it still a database, a daily copy of it, and the copy put back.
//! Writes themselves are power safe already: SQLite's defaults (rollback journal, synchronous=FULL), which nothing changes.
use anyhow::Result;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use std::{path::{Path, PathBuf}, time::{Duration, SystemTime}};

pub fn bak(db: &Path) -> PathBuf { with(db, ".bak") }
/// Written by the app when the background check finds damage: the next start puts the copy back.
pub fn marker(db: &Path) -> PathBuf { with(db, ".restore") }
fn with(db: &Path, more: &str) -> PathBuf { let mut s = db.as_os_str().to_os_string(); s.push(more); s.into() }

/// False only for a file that is damaged or not a database. Busy, locked or unreadable for now is not damage.
/// `full` reads every page (SQLite's quick_check), else the schema alone.
pub fn sound(db: &Path, full: bool) -> bool {
    let read = || -> rusqlite::Result<bool> {
        // read-write: a hot journal left by a power cut has to be rolled back before the check
        let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        c.busy_timeout(Duration::from_secs(5))?;
        if full { return Ok(c.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))? == "ok"); }
        c.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)).map(|n| n > 0)
    };
    match read() {
        Ok(ok) => ok,
        Err(rusqlite::Error::SqliteFailure(e, _)) => !matches!(e.code, ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt),
        Err(_) => true,
    }
}

/// `<db>.bak`, renewed when it is older than `every`. Call it on a database `sound` just passed.
pub fn backup(db: &Path, every: Duration) -> Result<bool> {
    let to = bak(db);
    let age = std::fs::metadata(&to).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok());
    if age.is_some_and(|a| a < every) { return Ok(false); }
    let tmp = with(db, ".bak.tmp");
    let _ = std::fs::remove_file(&tmp);
    let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    c.busy_timeout(Duration::from_secs(5))?;
    c.execute("VACUUM INTO ?1", [tmp.to_string_lossy()])?;
    std::fs::File::options().write(true).open(&tmp)?.sync_all()?;
    std::fs::rename(&tmp, &to)?;
    Ok(true)
}

/// Put the first sound one of `from` in the damaged (or missing) database's place; the damaged one stays as `<db>.damaged`.
/// None: no usable copy, nothing is touched.
pub fn restore(db: &Path, from: &[PathBuf]) -> Result<Option<PathBuf>> {
    let Some(src) = from.iter().find(|p| p.exists() && sound(p, true)) else { return Ok(None) };
    let tmp = with(db, ".tmp");
    std::fs::copy(src, &tmp)?;
    std::fs::File::options().write(true).open(&tmp)?.sync_all()?;
    if db.exists() { std::fs::rename(db, with(db, ".damaged"))?; }
    // the damaged file's journal must never be replayed into the copy
    for j in ["-journal", "-wal", "-shm"] { let _ = std::fs::remove_file(with(db, j)); }
    std::fs::rename(&tmp, db)?;
    Ok(Some(src.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_database_comes_back_from_its_copy() {
        let dir = std::env::temp_dir().join(format!("ltv-safe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("looney.db");
        let c = crate::open(&db).unwrap();
        for i in 0..500 { c.execute("INSERT INTO raw VALUES (1, 'f', ?1, ?2)", rusqlite::params![i.to_string(), "x".repeat(500)]).unwrap(); }
        drop(c);
        assert!(sound(&db, true) && sound(&db, false));
        assert!(backup(&db, Duration::from_secs(60)).unwrap());
        assert!(!backup(&db, Duration::from_secs(60)).unwrap(), "a fresh copy is left alone");
        let good = std::fs::read(&db).unwrap();
        // cut short, as a power cut might leave it
        std::fs::write(&db, &good[..good.len() / 2]).unwrap();
        assert!(!sound(&db, true));
        assert_eq!(restore(&db, &[bak(&db)]).unwrap(), Some(bak(&db)));
        assert!(sound(&db, true));
        // not a database at all, and gone altogether
        std::fs::write(&db, vec![7u8; 8192]).unwrap();
        assert!(!sound(&db, false));
        assert!(restore(&db, &[bak(&db)]).unwrap().is_some());
        std::fs::remove_file(&db).unwrap();
        assert!(restore(&db, &[bak(&db)]).unwrap().is_some() && sound(&db, true));
        // a bad copy is not used and the database is left as it is
        std::fs::write(bak(&db), b"junk junk junk").unwrap();
        std::fs::write(&db, b"also junk").unwrap();
        assert_eq!(restore(&db, &[bak(&db)]).unwrap(), None);
        assert_eq!(std::fs::read(&db).unwrap(), b"also junk");
        let _ = std::fs::remove_dir_all(dir);
    }
}
