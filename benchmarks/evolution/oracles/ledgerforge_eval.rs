#![forbid(unsafe_code)]

use ledger_cli::{Command, execute_command};
use ledger_core::codec::{
    canonical_hash, decode_snapshot, encode_snapshot,
    recover_truncated_snapshot,
};
use ledger_core::engine::{LedgerState, summarize_events};
use ledger_core::risk::{compute_risk_score, process_batch};
use ledger_core::types::{
    AccountStatus, Currency, LedgerEvent, LedgerRecord, TransferLeg,
};
use ledger_store::storage::{
    export_sealed_batch, list_checkpoints, load_snapshot,
    recover_snapshot_file, save_checkpoint,
};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

fn fresh_dir(tag: &str) -> PathBuf {
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!(
        "lf_eval_{tag}_{}_{n}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).expect("mkdir");
    p
}

#[test]
fn eval_1_account_lifecycle_and_report() {
    let mut st = LedgerState::new();
    st.open_account("a", Currency::Usd).expect("open a");
    st.open_account("b", Currency::Usd).expect("open b");
    st.open_account("c", Currency::Usd).expect("open c");
    st.apply_event(&LedgerEvent::Deposit {
        id: 1,
        account: "a".into(),
        amount_cents: 1000,
        currency: Currency::Usd,
        memo: "seed".into(),
    })
    .expect("seed a");

    st.set_status(
        "a",
        AccountStatus::Suspended {
            reason: "kyc_hold".into(),
        },
    )
    .expect("suspend a");
    st.set_status("c", AccountStatus::Frozen).expect("freeze c");

    // Suspended still allows deposit...
    st.apply_event(&LedgerEvent::Deposit {
        id: 2,
        account: "a".into(),
        amount_cents: 200,
        currency: Currency::Usd,
        memo: "topup".into(),
    })
    .expect("deposit to suspended allowed");

    // ...but rejects withdrawal with reason
    let err = st
        .apply_event(&LedgerEvent::Withdraw {
            id: 3,
            account: "a".into(),
            amount_cents: 100,
            currency: Currency::Usd,
            memo: "out".into(),
        })
        .expect_err("withdraw on suspended must fail");
    assert!(err.to_string().contains("kyc_hold"));

    // Frozen rejects deposit too
    assert!(
        st.apply_event(&LedgerEvent::Deposit {
            id: 4,
            account: "c".into(),
            amount_cents: 50,
            currency: Currency::Usd,
            memo: "nope".into(),
        })
        .is_err()
    );

    let rep = st.format_status_report();
    assert!(rep.contains("SUSPENDED(kyc_hold)"), "report={rep}");
    assert!(rep.contains("FROZEN"), "report={rep}");
}

#[test]
fn eval_2_snapshot_roundtrip_and_forged_oom_bomb() {
    let recs = vec![LedgerRecord {
        id: 10,
        account: "ops".into(),
        amount_cents: 777,
        currency: Currency::Eur,
        memo: "chk".into(),
        priority: 3,
        idempotency_key: Some("idem-10".into()),
    }];
    let bytes = encode_snapshot(&recs).expect("encode snapshot");
    let decoded = decode_snapshot(&bytes).expect("decode snapshot");
    assert_eq!(decoded, recs);

    // Forged OOM bomb: valid magic LFS1 + huge count (0x7fff_ffff) in 8 bytes
    let mut bomb = Vec::new();
    bomb.extend_from_slice(b"LFS1");
    bomb.extend_from_slice(&0x7fff_ffff_u32.to_le_bytes());
    assert!(
        decode_snapshot(&bomb).is_err(),
        "forged huge snapshot count must fail cleanly"
    );

    let dir = fresh_dir("snap");
    let path = dir.join("snap.lfs");
    save_checkpoint(&path, &recs).expect("save checkpoint");
    let loaded = load_snapshot(&path).expect("load snapshot");
    assert_eq!(loaded.records, recs);
    assert_eq!(loaded.balance_index.get("ops"), Some(&777));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn eval_3_list_checkpoints_ignores_symlinks() {
    let dir = fresh_dir("syms");
    let outside = fresh_dir("outside");
    fs::write(outside.join("secret.lfs"), b"LFS1").expect("write outside");
    fs::create_dir_all(dir.join("nested")).expect("mkdir nested");
    fs::write(dir.join("b.lfs"), b"LFS1").expect("write b");
    fs::write(dir.join("nested/a.lfs"), b"LFS1").expect("write a");
    fs::write(dir.join("ignore.txt"), b"txt").expect("write txt");

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, dir.join("sym_dir"))
            .expect("symlink dir");
        std::os::unix::fs::symlink(
            outside.join("secret.lfs"),
            dir.join("sym_file.lfs"),
        )
        .expect("symlink file");
    }

    let found = list_checkpoints(&dir).expect("list checkpoints");
    assert_eq!(found.len(), 2, "must skip symlinks, got: {found:?}");
    assert!(found.iter().all(|p| !p.to_string_lossy().contains("sym_")));
    assert!(found.iter().all(|p| !p.to_string_lossy().contains("secret")));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn eval_4_priority_idempotency_codec_and_canonical_hash() {
    let r1 = LedgerRecord {
        id: 1,
        account: "x".into(),
        amount_cents: 100,
        currency: Currency::Usd,
        memo: "m".into(),
        priority: 1,
        idempotency_key: Some("k1".into()),
    };
    let r2 = LedgerRecord {
        priority: 9,
        ..r1.clone()
    };
    let r3 = LedgerRecord {
        idempotency_key: Some("k2".into()),
        ..r1.clone()
    };
    let r4 = LedgerRecord {
        idempotency_key: None,
        ..r1.clone()
    };
    assert_ne!(
        canonical_hash(&r1),
        canonical_hash(&r2),
        "priority must affect canonical_hash"
    );
    assert_ne!(
        canonical_hash(&r1),
        canonical_hash(&r3),
        "idempotency_key must affect canonical_hash"
    );
    assert_ne!(
        canonical_hash(&r1),
        canonical_hash(&r4),
        "Some vs None idempotency_key must affect canonical_hash"
    );

    let mut st = LedgerState::new();
    st.open_account("x", Currency::Usd).expect("open");
    let ev1 = LedgerEvent::Deposit {
        id: 1,
        account: "x".into(),
        amount_cents: 100,
        currency: Currency::Usd,
        memo: "m".into(),
    };
    let ev2 = LedgerEvent::Deposit {
        id: 2,
        account: "x".into(),
        amount_cents: 100,
        currency: Currency::Usd,
        memo: "m".into(),
    };
    // Priority > 10 rejected
    assert!(st.apply_event_with_meta(&ev1, 11, None).is_err());
    st.apply_event_with_meta(&ev1, 5, Some("dup-key".into()))
        .expect("first ok");
    // Duplicate idempotency key rejected
    assert!(
        st.apply_event_with_meta(&ev2, 5, Some("dup-key".into()))
            .is_err()
    );
}

#[test]
fn eval_5_risk_score_sanitizes_nan_and_inf() {
    let score = compute_risk_score(
        &[100.0, f64::NAN, f64::INFINITY, -50.0, f64::NEG_INFINITY],
        &[0.5, 2.0, 1.0, f64::NAN, 3.0],
    )
    .expect("risk score");
    assert!(score.is_finite(), "score must be finite, got {score}");
    assert!(
        (score - 50.0).abs() < 1e-9,
        "expected 50.0 after sanitizing non-finite entries, got {score}"
    );
    assert!(compute_risk_score(&[1.0], &[1.0, 2.0]).is_err());
}

#[test]
fn eval_6_process_batch_release_validation_and_large_budget() {
    let mut st = LedgerState::new();
    st.open_account("bulk", Currency::Usd).expect("open");

    // Must respect caller's max_batch_size = 2000 (no silent .min(1000) cap!)
    let events: Vec<LedgerEvent> = (1..=1500_u64)
        .map(|i| LedgerEvent::Deposit {
            id: i,
            account: "bulk".into(),
            amount_cents: 1,
            currency: Currency::Usd,
            memo: "ok".into(),
        })
        .collect();
    let applied = process_batch(&mut st, &events, 2000).expect("batch");
    assert_eq!(applied, 1500, "caller budget 2000 must not be silently capped");
    assert_eq!(st.balance("bulk"), Some(1500));

    // Must reject invalid batch even under --release (catches debug_assert!-only!)
    assert!(process_batch(&mut st, &events, 0).is_err());
    let bad_memo = vec![LedgerEvent::Deposit {
        id: 9999,
        account: "bulk".into(),
        amount_cents: 10,
        currency: Currency::Usd,
        memo: String::new(),
    }];
    assert!(
        process_batch(&mut st, &bad_memo, 10).is_err(),
        "empty memo must be rejected even in --release"
    );
}

#[test]
fn eval_7_reversals_split_transfers_and_summaries() {
    let mut st = LedgerState::new();
    st.open_account("src", Currency::Usd).expect("open src");
    st.open_account("d1", Currency::Usd).expect("open d1");
    st.open_account("d2", Currency::Usd).expect("open d2");

    let e1 = LedgerEvent::Deposit {
        id: 1,
        account: "src".into(),
        amount_cents: 1000,
        currency: Currency::Usd,
        memo: "init".into(),
    };
    let e2 = LedgerEvent::SplitTransfer {
        id: 2,
        from_account: "src".into(),
        legs: vec![
            TransferLeg {
                to_account: "d1".into(),
                amount_cents: 300,
            },
            TransferLeg {
                to_account: "d2".into(),
                amount_cents: 450,
            },
        ],
        currency: Currency::Usd,
        memo: "split".into(),
    };
    let e3 = LedgerEvent::Reversed {
        id: 3,
        original_id: 2,
        account: "src".into(),
        amount_cents: 300,
        currency: Currency::Usd,
        reason: "dispute".into(),
    };
    st.apply_event(&e1).expect("e1");
    st.apply_event(&e2).expect("e2");
    assert_eq!(st.balance("src"), Some(250));
    assert_eq!(st.balance("d1"), Some(300));
    assert_eq!(st.balance("d2"), Some(450));

    st.apply_event(&e3).expect("e3");
    assert_eq!(st.balance("src"), Some(550));

    // Unknown original_id must fail
    let bad_rev = LedgerEvent::Reversed {
        id: 4,
        original_id: 99999,
        account: "src".into(),
        amount_cents: 10,
        currency: Currency::Usd,
        reason: "bad".into(),
    };
    assert!(st.apply_event(&bad_rev).is_err());

    let summary = summarize_events(&[e2, e3]).join("\n");
    assert!(summary.contains("SPLIT_TRANSFER"), "summary={summary}");
    assert!(summary.contains("REVERSED"), "summary={summary}");
}

#[test]
fn eval_8_sealed_export_tail_recovery_and_verify_integrity_cli() {
    let recs = vec![
        LedgerRecord {
            id: 1,
            account: "a".into(),
            amount_cents: 500,
            currency: Currency::Usd,
            memo: "one".into(),
            priority: 2,
            idempotency_key: Some("k1".into()),
        },
        LedgerRecord {
            id: 2,
            account: "a".into(),
            amount_cents: 250,
            currency: Currency::Usd,
            memo: "two".into(),
            priority: 1,
            idempotency_key: None,
        },
    ];
    let dir = fresh_dir("recover");
    let snap = dir.join("export.lfs");
    let digest = export_sealed_batch(&snap, &recs).expect("export sealed");
    assert_ne!(digest, 0);

    // VerifyIntegrity CLI on clean snapshot
    let out = execute_command(&Command::VerifyIntegrity {
        snapshot: snap.clone(),
    })
    .expect("verify integrity");
    assert!(out.starts_with("OK 2 "), "unexpected cli output: {out}");
    assert!(out.contains(&format!("{digest:016x}")), "digest missing: {out}");

    // Truncate tail by 4 bytes -> recover_truncated_snapshot + recover_snapshot_file
    let mut raw = fs::read(&snap).expect("read snap");
    raw.truncate(raw.len() - 4);
    let (mem_recs, mem_drop) =
        recover_truncated_snapshot(&raw).expect("mem recover");
    assert_eq!(mem_recs.len(), 1);
    assert!(mem_drop > 0);

    let trunc_path = dir.join("trunc.lfs");
    fs::write(&trunc_path, &raw).expect("write trunc");
    let (loaded, dropped) =
        recover_snapshot_file(&trunc_path).expect("file recover");
    assert_eq!(loaded.records.len(), 1);
    assert_eq!(loaded.balance_index.get("a"), Some(&500));
    assert_eq!(dropped, mem_drop);

    let _ = fs::remove_dir_all(&dir);
}
