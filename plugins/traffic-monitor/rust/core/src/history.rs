use crate::Bytes;
use rusqlite::{Connection, Result, params};
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path};

const SCHEMA: &str = "
        PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS usage(minute INTEGER,name TEXT,up INTEGER,down INTEGER,PRIMARY KEY(minute,name)) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS alerts(minute INTEGER PRIMARY KEY,name TEXT,amount INTEGER,threshold INTEGER);
        CREATE TABLE IF NOT EXISTS prefs(id INTEGER PRIMARY KEY,threshold INTEGER);
        INSERT OR IGNORE INTO prefs VALUES(1,1024);";

pub fn init(db: &Connection) -> Result<()> {
    db.execute_batch(SCHEMA)
}

pub fn threshold(db: &Connection) -> Result<i64> {
    db.query_row("SELECT threshold FROM prefs WHERE id=1", [], |r| r.get(0))
}

pub fn write(
    db: &mut Connection,
    minute: i64,
    apps: &HashMap<String, Bytes>,
) -> Result<Option<i64>> {
    let tx = db.transaction()?;
    let cutoff = minute - 30 * 1440;
    tx.execute("DELETE FROM usage WHERE minute<=?1", [cutoff])?;
    tx.execute("DELETE FROM alerts WHERE minute<=?1", [cutoff])?;
    for (name, b) in apps {
        tx.execute("INSERT INTO usage VALUES(?1,?2,?3,?4) ON CONFLICT(minute,name) DO UPDATE SET up=up+excluded.up,down=down+excluded.down",
            params![minute,name,b.up,b.down])?;
    }
    let limit = threshold(&tx)?;
    let mut amount = None;
    if !apps.is_empty() && limit > 0 {
        let changed = tx.execute(
            "INSERT INTO alerts
            SELECT ?1,name,sum(up+down),?2 FROM usage
            WHERE minute BETWEEN ?1-4 AND ?1
            AND NOT EXISTS(SELECT 1 FROM alerts WHERE minute BETWEEN ?1-14 AND ?1)
            GROUP BY name HAVING sum(up+down)>=?2*1048576 ORDER BY sum(up+down) DESC,name LIMIT 1",
            params![minute, limit],
        )?;
        if changed > 0 {
            amount = Some(tx.query_row(
                "SELECT amount FROM alerts WHERE minute=?1",
                [minute],
                |r| r.get(0),
            )?);
        }
    }
    tx.commit()?;
    Ok(amount)
}

pub fn report(db: &Connection, start: i64, end: i64) -> Result<Value> {
    let apps = db
        .prepare(
            "SELECT name,sum(up),sum(down) FROM usage WHERE minute BETWEEN ?1 AND ?2
         GROUP BY name ORDER BY sum(up+down) DESC,name",
        )?
        .query_map([start, end], |r| {
            Ok(json!({
                "name": r.get::<_,String>(0)?,
                "up": r.get::<_,i64>(1)?,
                "down": r.get::<_,i64>(2)?
            }))
        })?
        .collect::<Result<Vec<_>>>()?;
    let alerts = db
        .prepare("SELECT minute,name,amount,threshold FROM alerts ORDER BY minute DESC LIMIT 100")?
        .query_map([], |r| {
            Ok(json!({
                "minute": r.get::<_,i64>(0)?,
                "name": r.get::<_,String>(1)?,
                "amount": r.get::<_,i64>(2)?,
                "threshold": r.get::<_,i64>(3)?
            }))
        })?
        .collect::<Result<Vec<_>>>()?;
    let step = if end - start < 1440 { 1 } else { 60 };
    let timeline = db
        .prepare(
            "SELECT minute/?3*?3,sum(up+down) FROM usage WHERE minute BETWEEN ?1 AND ?2
         GROUP BY 1 ORDER BY 1 DESC",
        )?
        .query_map([start, end, step], |r| {
            Ok([r.get::<_, i64>(0)?, r.get::<_, i64>(1)?])
        })?
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({
        "apps": apps, "alerts": alerts, "timeline": timeline,
        "step": step, "threshold": threshold(db)?
    }))
}

/// Concrete SQLite history sink shared by the host UI adapter and Worker.
pub struct HistorySink {
    db: Connection,
}

impl HistorySink {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::from_connection(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    pub fn from_connection(db: Connection) -> Result<Self> {
        init(&db)?;
        Ok(Self { db })
    }

    pub fn write(&mut self, minute: i64, apps: &HashMap<String, Bytes>) -> Result<Option<i64>> {
        write(&mut self.db, minute, apps)
    }

    pub fn report(&self, start: i64, end: i64) -> Result<Value> {
        report(&self.db, start, end)
    }

    pub fn threshold(&self) -> Result<i64> {
        threshold(&self.db)
    }

    pub fn set_threshold(&mut self, threshold: i64) -> Result<usize> {
        self.db
            .execute("UPDATE prefs SET threshold=?1", [threshold])
    }

    pub fn clear(&mut self) -> Result<()> {
        self.db
            .execute_batch("DELETE FROM usage; DELETE FROM alerts;")
    }

    pub fn connection(&self) -> &Connection {
        &self.db
    }

    pub fn connection_mut(&mut self) -> &mut Connection {
        &mut self.db
    }

    pub fn into_connection(self) -> Connection {
        self.db
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separate_apps_do_not_trigger_combined_budget_and_zero_mutes() {
        let mut db = Connection::open_in_memory().unwrap();
        init(&db).unwrap();
        db.execute("UPDATE prefs SET threshold=1", []).unwrap();
        let apps = HashMap::from([
            (
                "first".into(),
                Bytes {
                    up: 800000,
                    down: 0,
                },
            ),
            (
                "second".into(),
                Bytes {
                    up: 0,
                    down: 800000,
                },
            ),
        ]);
        assert_eq!(write(&mut db, 1, &apps).unwrap(), None);
        db.execute("UPDATE prefs SET threshold=0", []).unwrap();
        assert_eq!(write(&mut db, 2, &apps).unwrap(), None);
        let r = report(&db, 0, 1440).unwrap();
        assert_eq!(r["timeline"], json!([[0, 3200000]]));
        assert_eq!(r["alerts"], json!([]));
    }

    #[test]
    fn minutes_merge_alerts_cool_down_and_expire() {
        let mut db = Connection::open_in_memory().unwrap();
        init(&db).unwrap();
        db.execute("UPDATE prefs SET threshold=1", []).unwrap();
        let apps = HashMap::from([(
            "test.exe".into(),
            Bytes {
                up: 0,
                down: 524288,
            },
        )]);
        assert_eq!(write(&mut db, 100, &apps).unwrap(), None);
        assert_eq!(write(&mut db, 100, &apps).unwrap(), Some(1048576));
        assert_eq!(write(&mut db, 101, &apps).unwrap(), None);
        let report1 = report(&db, 100, 100).unwrap();
        assert_eq!(report1["apps"][0]["down"], 1048576);
        assert_eq!(report1["alerts"].as_array().unwrap().len(), 1);
        assert_eq!(write(&mut db, 115, &apps).unwrap(), None);
        assert_eq!(write(&mut db, 119, &apps).unwrap(), Some(1048576));
        write(&mut db, 119 + 43200, &HashMap::new()).unwrap();
        assert_eq!(report(&db, 0, 119).unwrap()["apps"], json!([]));
        assert_eq!(report(&db, 0, 119).unwrap()["alerts"], json!([]));
    }
}
