#![forbid(unsafe_code)]

use ledger_core::codec::{decode_record, encode_record};
use ledger_core::types::{LedgerError, LedgerRecord};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;

/// Maximum binary journal file size accepted from disk (8 MiB).
pub const MAX_JOURNAL_BYTES: u64 = 8 * 1024 * 1024;
/// Maximum number of records accepted in a single journal file.
pub const MAX_JOURNAL_RECORDS: usize = 100_000;

/// Storage-layer error covering filesystem I/O and codec failures.
#[derive(Debug)]
pub enum StoreError {
    Io(std::io::Error),
    Codec(LedgerError),
    Integrity(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "io error: {err}"),
            Self::Codec(err) => write!(f, "codec error: {err}"),
            Self::Integrity(msg) => write!(f, "integrity error: {msg}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<std::io::Error> for StoreError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<LedgerError> for StoreError {
    fn from(err: LedgerError) -> Self {
        Self::Codec(err)
    }
}

/// Restored journal records plus their rehydrated per-account balance index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedJournal {
    pub records: Vec<LedgerRecord>,
    pub balance_index: BTreeMap<String, i64>,
}

/// Rebuilds the per-account balance lookup index from a sequence of records.
///
/// # Errors
/// Returns [`StoreError::Integrity`] if summing balances overflows `i64`.
pub fn rehydrate_index(
    records: &[LedgerRecord],
) -> Result<BTreeMap<String, i64>, StoreError> {
    let mut index: BTreeMap<String, i64> = BTreeMap::new();
    for rec in records {
        let entry = index.entry(rec.account.clone()).or_insert(0);
        *entry = entry.checked_add(rec.amount_cents).ok_or_else(|| {
            StoreError::Integrity(format!(
                "balance overflow rehydrating `{}`",
                rec.account
            ))
        })?;
    }
    Ok(index)
}

/// Atomically persists a sequence of records to `path` with `sync_all`.
///
/// # Errors
/// Returns [`StoreError`] on encoding, file creation, sync, or rename failure.
pub fn save_journal(
    path: &Path,
    records: &[LedgerRecord],
) -> Result<(), StoreError> {
    let count = u32::try_from(records.len()).map_err(|_| {
        StoreError::Integrity("record count exceeds u32".into())
    })?;
    let mut payload = Vec::new();
    payload.extend_from_slice(b"LFJ1");
    payload.extend_from_slice(&count.to_le_bytes());
    for rec in records {
        let frame = encode_record(rec)?;
        payload.extend_from_slice(&frame);
    }

    let tmp_path = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)?;
    file.write_all(&payload)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp_path, path)?;
    Ok(())
}

/// Loads and validates a binary journal file and rehydrates its balance index.
///
/// # Errors
/// Returns [`StoreError`] if the file is too large, truncated, corrupt, or
/// fails index rehydration.
pub fn load_journal(path: &Path) -> Result<LoadedJournal, StoreError> {
    let file = File::open(path)?;
    let mut buf = Vec::new();
    file.take(MAX_JOURNAL_BYTES + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_JOURNAL_BYTES {
        return Err(StoreError::Integrity(
            "journal file exceeds MAX_JOURNAL_BYTES".into(),
        ));
    }
    if buf.len() < 8 || &buf[..4] != b"LFJ1" {
        return Err(StoreError::Integrity("invalid journal header".into()));
    }
    let count_bytes: [u8; 4] = buf[4..8]
        .try_into()
        .map_err(|_| StoreError::Integrity("bad count slice".into()))?;
    let count = usize::try_from(u32::from_le_bytes(count_bytes))
        .map_err(|_| StoreError::Integrity("count overflow".into()))?;
    if count > MAX_JOURNAL_RECORDS {
        return Err(StoreError::Integrity(format!(
            "record count {count} exceeds limit {MAX_JOURNAL_RECORDS}"
        )));
    }
    let mut records = Vec::with_capacity(count.min(1024));
    let mut offset = 8usize;
    for _ in 0..count {
        let (rec, used) = decode_record(&buf[offset..])?;
        offset += used;
        records.push(rec);
    }
    if offset != buf.len() {
        return Err(StoreError::Integrity("trailing bytes in journal".into()));
    }
    let balance_index = rehydrate_index(&records)?;
    Ok(LoadedJournal {
        records,
        balance_index,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ledger_core::types::Currency;

    #[test]
    fn journal_save_and_load_rehydrates_balances() {
        let dir = std::env::temp_dir()
            .join(format!("ledgerforge_store_test_{}", std::process::id()));
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("test.lfj");
        let _ = fs::remove_file(&path);

        let records = vec![
            LedgerRecord {
                id: 1,
                account: "alice".into(),
                amount_cents: 900,
                currency: Currency::Usd,
                memo: "a".into(),
            },
            LedgerRecord {
                id: 2,
                account: "alice".into(),
                amount_cents: -250,
                currency: Currency::Usd,
                memo: "b".into(),
            },
        ];
        save_journal(&path, &records).expect("save");
        let loaded = load_journal(&path).expect("load");
        assert_eq!(loaded.records, records);
        assert_eq!(loaded.balance_index.get("alice"), Some(&650));

        let _ = fs::remove_dir_all(&dir);
    }
}
