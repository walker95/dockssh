//! Persistent tunnel records in `redb`. Only the daemon opens this file.

use std::path::Path;

use anyhow::{bail, Context, Result};
use dockssh_core::TunnelRecord;
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};

/// Bump this when the record layout changes. The daemon refuses unknown versions.
pub const SCHEMA_VERSION: u32 = 1;

const TUNNELS: TableDefinition<&str, &[u8]> = TableDefinition::new("tunnels");
const META: TableDefinition<&str, u32> = TableDefinition::new("meta");
const SCHEMA_KEY: &str = "schema_version";

/// What repair found in one stored entry.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Finding {
    pub key: String,
    pub problem: String,
    /// `delete` for entries that cannot be read at all; `report` for everything
    /// else, because only the operator can decide what a mismatched or invalid record should become.
    pub action: &'static str,
}

/// Classifies stored entries. Pure, so it can be tested without a database.
pub fn plan_repair(raw: &[(String, Vec<u8>)]) -> Vec<Finding> {
    let mut findings = Vec::new();
    for (key, bytes) in raw {
        match serde_json::from_slice::<TunnelRecord>(bytes) {
            Err(e) => findings.push(Finding {
                key: key.clone(),
                problem: format!("unreadable record: {e}"),
                action: "delete",
            }),
            Ok(rec) if rec.name != *key => findings.push(Finding {
                key: key.clone(),
                problem: format!("stored under key {key:?} but named {:?}", rec.name),
                action: "report",
            }),
            Ok(rec) => {
                if let Err(e) = dockssh_core::validate_record(&rec) {
                    findings.push(Finding {
                        key: key.clone(),
                        problem: format!("record fails validation: {e}"),
                        action: "report",
                    });
                }
            }
        }
    }
    // Keep the order stable for output and tests.
    findings.sort_by(|a, b| a.key.cmp(&b.key));
    findings
}

pub struct Store {
    db: Database,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let db = Database::create(path)
            .with_context(|| format!("opening state db {}", path.display()))?;

        let txn = db.begin_write()?;
        {
            let mut meta = txn.open_table(META)?;
            let found = meta.get(SCHEMA_KEY)?.map(|g| g.value());
            match found {
                None => {
                    meta.insert(SCHEMA_KEY, SCHEMA_VERSION)?;
                }
                Some(v) if v == SCHEMA_VERSION => {}
                Some(v) => bail!(
                    "state db schema version {v} is not supported (expected {SCHEMA_VERSION})"
                ),
            }
            txn.open_table(TUNNELS)?;
        }
        txn.commit()?;
        Ok(Store { db })
    }

    /// Every readable record. Unreadable entries are skipped and their keys
    /// returned, so one bad row cannot stop the daemon from starting.
    pub fn list(&self) -> Result<(Vec<TunnelRecord>, Vec<String>)> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(TUNNELS)?;
        let mut out = Vec::new();
        let mut corrupt = Vec::new();
        for entry in table.iter()? {
            let (k, v) = entry?;
            match serde_json::from_slice::<TunnelRecord>(v.value()) {
                Ok(rec) => out.push(rec),
                Err(_) => corrupt.push(k.value().to_string()),
            }
        }
        Ok((out, corrupt))
    }

    /// Every raw entry, exactly as stored. Used for backups and repair planning.
    pub fn scan(&self) -> Result<Vec<(String, Vec<u8>)>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(TUNNELS)?;
        let mut out = Vec::new();
        for entry in table.iter()? {
            let (k, v) = entry?;
            out.push((k.value().to_string(), v.value().to_vec()));
        }
        Ok(out)
    }

    /// Deletes the given keys in one transaction. Returns how many were present.
    pub fn delete_keys(&self, keys: &[String]) -> Result<usize> {
        let txn = self.db.begin_write()?;
        let removed = {
            let mut table = txn.open_table(TUNNELS)?;
            let mut n = 0;
            for k in keys {
                if table.remove(k.as_str())?.is_some() {
                    n += 1;
                }
            }
            n
        };
        txn.commit()?;
        Ok(removed)
    }

    /// Test helper: stores bytes under a key without validation, to simulate damage.
    #[cfg(test)]
    pub fn insert_raw(&self, key: &str, bytes: &[u8]) -> Result<()> {
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(TUNNELS)?;
            table.insert(key, bytes)?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn get(&self, name: &str) -> Result<Option<TunnelRecord>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(TUNNELS)?;
        let found = match table.get(name)? {
            Some(v) => Some(serde_json::from_slice(v.value()).context("corrupt tunnel record")?),
            None => None,
        };
        Ok(found)
    }

    /// Inserts only if the name is free. The check and the write share one
    /// transaction, so concurrent callers cannot both succeed.
    /// Returns `Ok(false)` when the name already exists.
    pub fn insert_if_absent(&self, rec: &TunnelRecord) -> Result<bool> {
        let bytes = serde_json::to_vec(rec)?;
        let txn = self.db.begin_write()?;
        let inserted = {
            let mut table = txn.open_table(TUNNELS)?;
            if table.get(rec.name.as_str())?.is_some() {
                false
            } else {
                table.insert(rec.name.as_str(), bytes.as_slice())?;
                true
            }
        };
        txn.commit()?;
        Ok(inserted)
    }

    pub fn remove(&self, name: &str) -> Result<bool> {
        let txn = self.db.begin_write()?;
        let removed = {
            let mut table = txn.open_table(TUNNELS)?;
            // Bound first so the removed value is dropped before the table.
            let was_present = table.remove(name)?.is_some();
            was_present
        };
        txn.commit()?;
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use dockssh_core::{HostKeyPolicy, TargetHost};

    use super::*;

    fn good(name: &str) -> TunnelRecord {
        TunnelRecord {
            name: name.into(),
            target_hosts: vec![TargetHost {
                host: "10.0.0.5".into(),
                port: 22,
                user: "root".into(),
                key_path: "/etc/dockssh/id".into(),
            }],
            remote_sock: "/var/run/docker.sock".into(),
            idle_ttl_secs: 600,
            max_streams: 64,
            host_key_policy: HostKeyPolicy::Strict,
            owner_uid: 0,
            created_at: 1,
            updated_at: 1,
        }
    }

    #[test]
    fn plan_flags_only_unreadable_entries_for_deletion() {
        let raw = vec![
            (
                "good".to_string(),
                serde_json::to_vec(&good("good")).unwrap(),
            ),
            ("junk".to_string(), b"{not json".to_vec()),
            (
                "wrongkey".to_string(),
                serde_json::to_vec(&good("other")).unwrap(),
            ),
            (
                "Bad_Name".to_string(),
                serde_json::to_vec(&good("Bad_Name")).unwrap(),
            ),
        ];
        let findings = plan_repair(&raw);
        let by_key = |k: &str| findings.iter().find(|f| f.key == k).unwrap();

        assert_eq!(findings.len(), 3, "the good record has no finding");
        assert_eq!(by_key("junk").action, "delete");
        assert_eq!(by_key("wrongkey").action, "report");
        assert_eq!(
            by_key("Bad_Name").action,
            "report",
            "invalid names are reported, not deleted"
        );
    }

    #[test]
    fn plan_on_clean_database_is_empty() {
        let raw = vec![("ci".to_string(), serde_json::to_vec(&good("ci")).unwrap())];
        assert!(plan_repair(&raw).is_empty());
    }

    #[test]
    fn list_skips_unreadable_rows_and_reports_their_keys() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("t.redb")).unwrap();
        store
            .insert_raw("good", &serde_json::to_vec(&good("good")).unwrap())
            .unwrap();
        store.insert_raw("junk", b"\x00garbage").unwrap();

        let (records, corrupt) = store.list().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].name, "good");
        assert_eq!(corrupt, vec!["junk".to_string()]);
    }

    #[test]
    fn delete_keys_removes_only_the_given_rows() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("t.redb")).unwrap();
        store
            .insert_raw("keep", &serde_json::to_vec(&good("keep")).unwrap())
            .unwrap();
        store.insert_raw("drop", b"junk").unwrap();

        assert_eq!(store.delete_keys(&["drop".to_string()]).unwrap(), 1);
        let keys: Vec<String> = store.scan().unwrap().into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys, vec!["keep".to_string()]);
    }
}
