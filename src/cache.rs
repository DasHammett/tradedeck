//! On-disk cache of historical bars (SQLite), so switching back to a symbol does not download it again.
//!
//! Layout: `bars(symbol, tf, ext, t, o, h, l, c, v)` plus `covered(symbol, tf, ext, from_t)`, which records
//! how far back a complete download reached. A connection is opened per call: calls are rare and short,
//! and several history threads write at the same time.

use crate::market::Tf;
use crate::model::Candle;
use rusqlite::{params, Connection};
use std::path::PathBuf;

pub fn path() -> Option<PathBuf> {
    dirs::data_dir().map(|d| d.join("tradedeck").join("bars.db"))
}

pub struct Cache(Connection);

impl Cache {
    pub fn open() -> Result<Self, String> {
        let p = path().ok_or("no data directory")?;
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        Self::open_at(&p)
    }

    pub fn open_at(p: &std::path::Path) -> Result<Self, String> {
        let c = Connection::open(p).map_err(|e| e.to_string())?;
        Self::init(c)
    }

    #[cfg(test)]
    pub fn memory() -> Self {
        Self::init(Connection::open_in_memory().unwrap()).unwrap()
    }

    fn init(c: Connection) -> Result<Self, String> {
        c.busy_timeout(std::time::Duration::from_secs(5)).map_err(|e| e.to_string())?;
        let _ = c.pragma_update(None, "journal_mode", "WAL");
        c.execute_batch(
            "CREATE TABLE IF NOT EXISTS bars (
                symbol TEXT NOT NULL, tf TEXT NOT NULL, ext INTEGER NOT NULL, t INTEGER NOT NULL,
                o REAL NOT NULL, h REAL NOT NULL, l REAL NOT NULL, c REAL NOT NULL, v REAL NOT NULL,
                PRIMARY KEY (symbol, tf, ext, t)) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS covered (
                symbol TEXT NOT NULL, tf TEXT NOT NULL, ext INTEGER NOT NULL, from_t INTEGER NOT NULL,
                PRIMARY KEY (symbol, tf, ext));",
        )
        .map_err(|e| e.to_string())?;
        Ok(Cache(c))
    }

    /// Bars at or after `since`, oldest first.
    pub fn load(&self, symbol: &str, tf: Tf, ext: bool, since: u64) -> Vec<Candle> {
        let Ok(mut st) = self.0.prepare_cached("SELECT t,o,h,l,c,v FROM bars WHERE symbol=?1 AND tf=?2 AND ext=?3 AND t>=?4 ORDER BY t") else { return vec![] };
        st.query_map(params![symbol, tf.label(), ext as i64, since as i64], |r| {
            Ok(Candle { t: r.get::<_, i64>(0)? as u64, o: r.get(1)?, h: r.get(2)?, l: r.get(3)?, c: r.get(4)?, v: r.get(5)? })
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }

    /// Insert or replace bars (the newest cached bar may have been incomplete).
    pub fn store(&mut self, symbol: &str, tf: Tf, ext: bool, bars: &[Candle]) -> Result<(), String> {
        let tx = self.0.transaction().map_err(|e| e.to_string())?;
        {
            let mut st = tx.prepare_cached("INSERT OR REPLACE INTO bars VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)").map_err(|e| e.to_string())?;
            for b in bars {
                st.execute(params![symbol, tf.label(), ext as i64, b.t as i64, b.o, b.h, b.l, b.c, b.v]).map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())
    }

    /// Earliest time a complete download is known to reach back to.
    pub fn covered_from(&self, symbol: &str, tf: Tf, ext: bool) -> Option<u64> {
        self.0
            .query_row("SELECT from_t FROM covered WHERE symbol=?1 AND tf=?2 AND ext=?3", params![symbol, tf.label(), ext as i64], |r| r.get::<_, i64>(0))
            .ok()
            .map(|v| v as u64)
    }

    pub fn set_covered(&self, symbol: &str, tf: Tf, ext: bool, from_t: u64) {
        let _ = self.0.execute("INSERT OR REPLACE INTO covered VALUES (?1,?2,?3,?4)", params![symbol, tf.label(), ext as i64, from_t as i64]);
    }

    /// Drop bars older than `before` for this series.
    pub fn prune(&self, symbol: &str, tf: Tf, ext: bool, before: u64) {
        let _ = self.0.execute("DELETE FROM bars WHERE symbol=?1 AND tf=?2 AND ext=?3 AND t<?4", params![symbol, tf.label(), ext as i64, before as i64]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(t: u64, c: f64) -> Candle {
        Candle { t, o: c, h: c, l: c, c, v: 1.0 }
    }

    #[test]
    fn store_replace_and_load() {
        let mut db = Cache::memory();
        db.store("ABC", Tf::M1, true, &[bar(60, 1.0), bar(120, 2.0)]).unwrap();
        db.store("ABC", Tf::M1, true, &[bar(120, 2.5), bar(180, 3.0)]).unwrap(); // 120 replaced
        let v = db.load("ABC", Tf::M1, true, 0);
        assert_eq!(v.iter().map(|b| (b.t, b.c)).collect::<Vec<_>>(), vec![(60, 1.0), (120, 2.5), (180, 3.0)]);
        assert_eq!(db.load("ABC", Tf::M1, true, 150).len(), 1);
        assert!(db.load("ABC", Tf::M5, true, 0).is_empty());
        assert!(db.load("ABC", Tf::M1, false, 0).is_empty()); // regular-hours series is separate
        assert!(db.load("XYZ", Tf::M1, true, 0).is_empty());
    }

    #[test]
    fn coverage_and_prune() {
        let mut db = Cache::memory();
        assert_eq!(db.covered_from("ABC", Tf::D1, true), None);
        db.set_covered("ABC", Tf::D1, true, 1000);
        assert_eq!(db.covered_from("ABC", Tf::D1, true), Some(1000));
        db.store("ABC", Tf::D1, true, &[bar(10, 1.0), bar(20, 1.0)]).unwrap();
        db.prune("ABC", Tf::D1, true, 15);
        assert_eq!(db.load("ABC", Tf::D1, true, 0).len(), 1);
    }
}
