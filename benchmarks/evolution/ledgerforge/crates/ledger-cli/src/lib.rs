#![forbid(unsafe_code)]

use ledger_core::engine::LedgerState;
use ledger_core::types::{Currency, LedgerEvent};
use ledger_store::storage::{load_journal, save_journal};
use ledger_store::vault::seal_batch_digest;
use std::path::{Path, PathBuf};

/// Supported CLI subcommands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Balance { journal: PathBuf, account: String },
    SealDigest { journal: PathBuf },
    DemoReport,
}

/// Parses CLI arguments (excluding argv[0]).
///
/// # Errors
/// Returns a human-readable error message when arguments are missing or
/// unknown.
pub fn parse_args(args: &[String]) -> Result<Command, String> {
    match args.first().map(String::as_str) {
        Some("balance") => {
            let journal = args
                .get(1)
                .ok_or_else(|| "missing <journal> path".to_string())?;
            let account = args
                .get(2)
                .ok_or_else(|| "missing <account> name".to_string())?;
            Ok(Command::Balance {
                journal: PathBuf::from(journal),
                account: account.clone(),
            })
        }
        Some("seal-digest") => {
            let journal = args
                .get(1)
                .ok_or_else(|| "missing <journal> path".to_string())?;
            Ok(Command::SealDigest {
                journal: PathBuf::from(journal),
            })
        }
        Some("demo-report") => Ok(Command::DemoReport),
        Some(other) => Err(format!("unknown subcommand `{other}`")),
        None => {
            Err("usage: ledger-cli <balance|seal-digest|demo-report>".into())
        }
    }
}

/// Executes a parsed [`Command`] and returns stdout text.
///
/// # Errors
/// Returns an error string when storage or domain execution fails.
pub fn execute_command(cmd: &Command) -> Result<String, String> {
    match cmd {
        Command::Balance { journal, account } => {
            let loaded = load_journal(journal).map_err(|e| e.to_string())?;
            let bal = loaded.balance_index.get(account).copied().unwrap_or(0);
            Ok(format!("{account}: {bal}"))
        }
        Command::SealDigest { journal } => {
            let loaded = load_journal(journal).map_err(|e| e.to_string())?;
            let digest = seal_batch_digest(&loaded.records);
            Ok(format!("{digest:016x}"))
        }
        Command::DemoReport => {
            let mut st = LedgerState::new();
            st.open_account("treasury", Currency::Usd)
                .map_err(|e| e.to_string())?;
            st.apply_event(&LedgerEvent::Deposit {
                id: 1,
                account: "treasury".into(),
                amount_cents: 10_000,
                currency: Currency::Usd,
                memo: "genesis".into(),
            })
            .map_err(|e| e.to_string())?;
            Ok(st.format_status_report())
        }
    }
}

/// Saves a sample journal for CLI integration testing.
///
/// # Errors
/// Returns an error string if writing the journal fails.
pub fn write_demo_journal(path: &Path) -> Result<(), String> {
    let mut st = LedgerState::new();
    st.open_account("treasury", Currency::Usd)
        .map_err(|e| e.to_string())?;
    st.apply_event(&LedgerEvent::Deposit {
        id: 1,
        account: "treasury".into(),
        amount_cents: 5_000,
        currency: Currency::Usd,
        memo: "opening".into(),
    })
    .map_err(|e| e.to_string())?;
    save_journal(path, st.records()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_report_and_seal_digest_work() {
        let out = execute_command(&Command::DemoReport).expect("demo");
        assert!(out.contains("treasury | ACTIVE | 10000 USD"));

        let dir = std::env::temp_dir()
            .join(format!("ledgerforge_cli_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("demo.lfj");
        let _ = std::fs::remove_file(&path);

        write_demo_journal(&path).expect("write");
        let bal = execute_command(&Command::Balance {
            journal: path.clone(),
            account: "treasury".into(),
        })
        .expect("balance");
        assert_eq!(bal, "treasury: 5000");

        let digest = execute_command(&Command::SealDigest { journal: path })
            .expect("digest");
        assert_eq!(digest.len(), 16);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
