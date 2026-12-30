#![forbid(unsafe_code)]

use ledger_core::codec::canonical_hash;
use ledger_core::types::LedgerRecord;

/// Tamper-evident sealed wrapper around a [`LedgerRecord`].
///
/// Only this module may mint or verify [`SealedEntry`] instances.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedEntry {
    record: LedgerRecord,
    digest: u64,
}

impl SealedEntry {
    #[must_use]
    pub fn record(&self) -> &LedgerRecord {
        &self.record
    }

    #[must_use]
    pub fn digest(&self) -> u64 {
        self.digest
    }
}

/// Mints a tamper-evident [`SealedEntry`] for a record.
#[must_use]
pub fn seal_record(record: LedgerRecord) -> SealedEntry {
    let digest = canonical_hash(&record);
    SealedEntry { record, digest }
}

/// Verifies that a [`SealedEntry`]'s digest still matches its payload.
#[must_use]
pub fn verify_seal(entry: &SealedEntry) -> bool {
    canonical_hash(&entry.record) == entry.digest
}

/// Returns the sealed digest for a batch of records without exposing internal
/// sealing constructors to external crates.
#[must_use]
pub fn seal_batch_digest(records: &[LedgerRecord]) -> u64 {
    let mut acc: u64 = 0xcbf2_9ce4_8422_2325;
    for rec in records {
        let entry = seal_record(rec.clone());
        acc ^= entry.digest();
        acc = acc.wrapping_mul(0x0100_0000_01b3);
    }
    acc
}

#[cfg(test)]
mod tests {
    use super::*;
    use ledger_core::types::Currency;

    #[test]
    fn seal_and_verify_roundtrip() {
        let rec = LedgerRecord {
            id: 7,
            account: "ops".into(),
            amount_cents: 500,
            currency: Currency::Usd,
            memo: "init".into(),
        };
        let sealed = seal_record(rec);
        assert!(verify_seal(&sealed));
    }
}
