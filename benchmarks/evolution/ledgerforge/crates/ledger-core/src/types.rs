#![forbid(unsafe_code)]

use std::fmt;

/// Supported settlement currencies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Currency {
    Usd,
    Eur,
    Gbp,
}

impl Currency {
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::Usd => "USD",
            Self::Eur => "EUR",
            Self::Gbp => "GBP",
        }
    }

    #[must_use]
    pub fn tag(self) -> u8 {
        match self {
            Self::Usd => 1,
            Self::Eur => 2,
            Self::Gbp => 3,
        }
    }

    /// Parses a currency tag byte from a binary record.
    ///
    /// # Errors
    /// Returns [`LedgerError::InvalidCodec`] if `tag` does not map to a known
    /// currency.
    pub fn from_tag(tag: u8) -> Result<Self, LedgerError> {
        match tag {
            1 => Ok(Self::Usd),
            2 => Ok(Self::Eur),
            3 => Ok(Self::Gbp),
            other => Err(LedgerError::InvalidCodec(format!(
                "unknown currency tag {other}"
            ))),
        }
    }

    /// Parses an ISO currency code.
    ///
    /// # Errors
    /// Returns [`LedgerError::InvalidInput`] if the code is unsupported.
    pub fn from_code(raw: &str) -> Result<Self, LedgerError> {
        match raw {
            "USD" => Ok(Self::Usd),
            "EUR" => Ok(Self::Eur),
            "GBP" => Ok(Self::Gbp),
            other => Err(LedgerError::InvalidInput(format!(
                "unsupported currency `{other}`"
            ))),
        }
    }
}

/// Lifecycle status of a ledger account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountStatus {
    Active,
    Closed,
}

/// Immutable ledger domain events applied to account state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LedgerEvent {
    Deposit {
        id: u64,
        account: String,
        amount_cents: i64,
        currency: Currency,
        memo: String,
    },
    Withdraw {
        id: u64,
        account: String,
        amount_cents: i64,
        currency: Currency,
        memo: String,
    },
    Transfer {
        id: u64,
        from_account: String,
        to_account: String,
        amount_cents: i64,
        currency: Currency,
        memo: String,
    },
}

/// Canonical persisted record of a single ledger posting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerRecord {
    pub id: u64,
    pub account: String,
    pub amount_cents: i64,
    pub currency: Currency,
    pub memo: String,
}

/// Account balance and lifecycle snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSnapshot {
    pub account: String,
    pub status: AccountStatus,
    pub balance_cents: i64,
    pub currency: Currency,
}

/// Domain error returned by pure ledger operations and codecs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LedgerError {
    InvalidInput(String),
    AccountNotAllowed {
        account: String,
        reason: String,
    },
    InsufficientFunds {
        account: String,
        balance: i64,
        requested: i64,
    },
    CurrencyMismatch {
        account: String,
        expected: Currency,
        actual: Currency,
    },
    DuplicateEventId(u64),
    InvalidCodec(String),
}

impl fmt::Display for LedgerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::AccountNotAllowed { account, reason } => {
                write!(f, "account `{account}` rejected: {reason}")
            }
            Self::InsufficientFunds {
                account,
                balance,
                requested,
            } => write!(
                f,
                "account `{account}` has {balance} cents, needs {requested}"
            ),
            Self::CurrencyMismatch {
                account,
                expected,
                actual,
            } => write!(
                f,
                "account `{account}` expects {}, got {}",
                expected.code(),
                actual.code()
            ),
            Self::DuplicateEventId(id) => {
                write!(f, "duplicate event id {id}")
            }
            Self::InvalidCodec(msg) => write!(f, "invalid codec data: {msg}"),
        }
    }
}

impl std::error::Error for LedgerError {}
