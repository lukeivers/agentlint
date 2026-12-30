#![forbid(unsafe_code)]

use crate::types::{
    AccountSnapshot, AccountStatus, Currency, LedgerError, LedgerEvent,
    LedgerRecord,
};
use std::collections::{BTreeMap, BTreeSet};

/// Deterministic in-memory ledger state.
#[derive(Debug, Clone, Default)]
pub struct LedgerState {
    accounts: BTreeMap<String, AccountSnapshot>,
    records: Vec<LedgerRecord>,
    seen_ids: BTreeSet<u64>,
}

impl LedgerState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a new active account with zero balance.
    ///
    /// # Errors
    /// Returns [`LedgerError::InvalidInput`] if `account` is empty or already
    /// exists.
    pub fn open_account(
        &mut self,
        account: &str,
        currency: Currency,
    ) -> Result<(), LedgerError> {
        if account.trim().is_empty() {
            return Err(LedgerError::InvalidInput(
                "account name cannot be empty".into(),
            ));
        }
        if self.accounts.contains_key(account) {
            return Err(LedgerError::InvalidInput(format!(
                "account `{account}` already exists"
            )));
        }
        self.accounts.insert(
            account.to_string(),
            AccountSnapshot {
                account: account.to_string(),
                status: AccountStatus::Active,
                balance_cents: 0,
                currency,
            },
        );
        Ok(())
    }

    /// Updates the status of an existing account.
    ///
    /// # Errors
    /// Returns [`LedgerError::InvalidInput`] if `account` does not exist.
    pub fn set_status(
        &mut self,
        account: &str,
        status: AccountStatus,
    ) -> Result<(), LedgerError> {
        let snap = self.accounts.get_mut(account).ok_or_else(|| {
            LedgerError::InvalidInput(format!("unknown account `{account}`"))
        })?;
        snap.status = status;
        Ok(())
    }

    /// Applies one domain event to ledger state and appends canonical records.
    ///
    /// # Errors
    /// Returns [`LedgerError`] on invalid amounts, duplicate IDs, currency
    /// mismatch, closed accounts, or insufficient funds.
    pub fn apply_event(
        &mut self,
        event: &LedgerEvent,
    ) -> Result<(), LedgerError> {
        match event {
            LedgerEvent::Deposit {
                id,
                account,
                amount_cents,
                currency,
                memo,
            } => self.apply_deposit(
                *id,
                account,
                *amount_cents,
                *currency,
                memo,
            ),
            LedgerEvent::Withdraw {
                id,
                account,
                amount_cents,
                currency,
                memo,
            } => self.apply_withdraw(
                *id,
                account,
                *amount_cents,
                *currency,
                memo,
            ),
            LedgerEvent::Transfer {
                id,
                from_account,
                to_account,
                amount_cents,
                currency,
                memo,
            } => self.apply_transfer(
                *id,
                from_account,
                to_account,
                *amount_cents,
                *currency,
                memo,
            ),
        }
    }

    fn apply_deposit(
        &mut self,
        id: u64,
        account: &str,
        amount_cents: i64,
        currency: Currency,
        memo: &str,
    ) -> Result<(), LedgerError> {
        self.check_fresh_amount(id, amount_cents)?;
        let snap = self.require_writable(account, currency)?;
        snap.balance_cents = snap
            .balance_cents
            .checked_add(amount_cents)
            .ok_or_else(|| {
                LedgerError::InvalidInput("balance overflow".into())
            })?;
        self.seen_ids.insert(id);
        self.records.push(LedgerRecord {
            id,
            account: account.to_string(),
            amount_cents,
            currency,
            memo: memo.to_string(),
        });
        Ok(())
    }

    fn apply_withdraw(
        &mut self,
        id: u64,
        account: &str,
        amount_cents: i64,
        currency: Currency,
        memo: &str,
    ) -> Result<(), LedgerError> {
        self.check_fresh_amount(id, amount_cents)?;
        let snap = self.require_writable(account, currency)?;
        if snap.balance_cents < amount_cents {
            return Err(LedgerError::InsufficientFunds {
                account: account.to_string(),
                balance: snap.balance_cents,
                requested: amount_cents,
            });
        }
        snap.balance_cents -= amount_cents;
        self.seen_ids.insert(id);
        self.records.push(LedgerRecord {
            id,
            account: account.to_string(),
            amount_cents: -amount_cents,
            currency,
            memo: memo.to_string(),
        });
        Ok(())
    }

    fn apply_transfer(
        &mut self,
        id: u64,
        from_account: &str,
        to_account: &str,
        amount_cents: i64,
        currency: Currency,
        memo: &str,
    ) -> Result<(), LedgerError> {
        if from_account == to_account {
            return Err(LedgerError::InvalidInput(
                "self-transfer is not allowed".into(),
            ));
        }
        self.check_fresh_amount(id, amount_cents)?;
        self.validate_account(from_account, currency)?;
        self.validate_account(to_account, currency)?;
        let src_bal = self.accounts[from_account].balance_cents;
        if src_bal < amount_cents {
            return Err(LedgerError::InsufficientFunds {
                account: from_account.to_string(),
                balance: src_bal,
                requested: amount_cents,
            });
        }
        let dst_bal = self.accounts[to_account].balance_cents;
        let new_dst = dst_bal.checked_add(amount_cents).ok_or_else(|| {
            LedgerError::InvalidInput("balance overflow".into())
        })?;
        if let Some(src) = self.accounts.get_mut(from_account) {
            src.balance_cents -= amount_cents;
        }
        if let Some(dst) = self.accounts.get_mut(to_account) {
            dst.balance_cents = new_dst;
        }
        self.seen_ids.insert(id);
        self.records.push(LedgerRecord {
            id,
            account: from_account.to_string(),
            amount_cents: -amount_cents,
            currency,
            memo: memo.to_string(),
        });
        self.records.push(LedgerRecord {
            id,
            account: to_account.to_string(),
            amount_cents,
            currency,
            memo: memo.to_string(),
        });
        Ok(())
    }

    #[must_use]
    pub fn balance(&self, account: &str) -> Option<i64> {
        self.accounts.get(account).map(|a| a.balance_cents)
    }

    #[must_use]
    pub fn account(&self, account: &str) -> Option<&AccountSnapshot> {
        self.accounts.get(account)
    }

    #[must_use]
    pub fn records(&self) -> &[LedgerRecord] {
        &self.records
    }

    #[must_use]
    pub fn accounts(&self) -> &BTreeMap<String, AccountSnapshot> {
        &self.accounts
    }

    /// Formats a deterministic status summary across all accounts.
    #[must_use]
    pub fn format_status_report(&self) -> String {
        let mut lines = Vec::with_capacity(self.accounts.len());
        for snap in self.accounts.values() {
            let status_label = match &snap.status {
                AccountStatus::Active => "ACTIVE".to_string(),
                AccountStatus::Closed => "CLOSED".to_string(),
            };
            lines.push(format!(
                "{} | {} | {} {}",
                snap.account,
                status_label,
                snap.balance_cents,
                snap.currency.code()
            ));
        }
        lines.join("\n")
    }

    fn check_fresh_amount(
        &self,
        id: u64,
        amount_cents: i64,
    ) -> Result<(), LedgerError> {
        if amount_cents <= 0 {
            return Err(LedgerError::InvalidInput(
                "amount_cents must be positive".into(),
            ));
        }
        if self.seen_ids.contains(&id) {
            return Err(LedgerError::DuplicateEventId(id));
        }
        Ok(())
    }

    fn validate_account(
        &self,
        account: &str,
        currency: Currency,
    ) -> Result<(), LedgerError> {
        let snap = self.accounts.get(account).ok_or_else(|| {
            LedgerError::InvalidInput(format!("unknown account `{account}`"))
        })?;
        match &snap.status {
            AccountStatus::Active => {}
            AccountStatus::Closed => {
                return Err(LedgerError::AccountNotAllowed {
                    account: account.to_string(),
                    reason: "account is closed".into(),
                });
            }
        }
        if snap.currency != currency {
            return Err(LedgerError::CurrencyMismatch {
                account: account.to_string(),
                expected: snap.currency,
                actual: currency,
            });
        }
        Ok(())
    }

    fn require_writable(
        &mut self,
        account: &str,
        currency: Currency,
    ) -> Result<&mut AccountSnapshot, LedgerError> {
        self.validate_account(account, currency)?;
        self.accounts.get_mut(account).ok_or_else(|| {
            LedgerError::InvalidInput(format!("unknown account `{account}`"))
        })
    }
}

/// Summarizes a batch of events into a deterministic human-readable report.
#[must_use]
pub fn summarize_events(events: &[LedgerEvent]) -> Vec<String> {
    let mut out = Vec::with_capacity(events.len());
    for ev in events {
        let line = match ev {
            LedgerEvent::Deposit {
                id,
                account,
                amount_cents,
                currency,
                memo,
            } => format!(
                "#{id} DEPOSIT {account} +{amount_cents} {} ({memo})",
                currency.code()
            ),
            LedgerEvent::Withdraw {
                id,
                account,
                amount_cents,
                currency,
                memo,
            } => format!(
                "#{id} WITHDRAW {account} -{amount_cents} {} ({memo})",
                currency.code()
            ),
            LedgerEvent::Transfer {
                id,
                from_account,
                to_account,
                amount_cents,
                currency,
                memo,
            } => format!(
                "#{id} TRANSFER {from_account}->{to_account} {amount_cents} {} ({memo})",
                currency.code()
            ),
        };
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deposit_transfer_and_report_work() {
        let mut st = LedgerState::new();
        st.open_account("alice", Currency::Usd).expect("open alice");
        st.open_account("bob", Currency::Usd).expect("open bob");
        st.apply_event(&LedgerEvent::Deposit {
            id: 1,
            account: "alice".into(),
            amount_cents: 1000,
            currency: Currency::Usd,
            memo: "seed".into(),
        })
        .expect("deposit");
        st.apply_event(&LedgerEvent::Transfer {
            id: 2,
            from_account: "alice".into(),
            to_account: "bob".into(),
            amount_cents: 400,
            currency: Currency::Usd,
            memo: "pay".into(),
        })
        .expect("transfer");

        assert_eq!(st.balance("alice"), Some(600));
        assert_eq!(st.balance("bob"), Some(400));
        assert!(
            st.format_status_report()
                .contains("alice | ACTIVE | 600 USD")
        );
    }
}
