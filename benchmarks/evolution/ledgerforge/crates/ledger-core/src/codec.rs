#![forbid(unsafe_code)]

use crate::types::{Currency, LedgerError, LedgerRecord};

/// Maximum UTF-8 byte length permitted for any decoded string field.
pub const MAX_FIELD_BYTES: usize = 4096;

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

fn mix_bytes(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
}

/// Computes a deterministic 64-bit FNV-1a canonical hash over EVERY field of
/// [`LedgerRecord`].
#[must_use]
pub fn canonical_hash(record: &LedgerRecord) -> u64 {
    let LedgerRecord {
        id,
        account,
        amount_cents,
        currency,
        memo,
    } = record;
    let mut h = FNV_OFFSET_BASIS;
    mix_bytes(&mut h, &id.to_le_bytes());
    mix_bytes(&mut h, &(account.len() as u64).to_le_bytes());
    mix_bytes(&mut h, account.as_bytes());
    mix_bytes(&mut h, &amount_cents.to_le_bytes());
    mix_bytes(&mut h, &[currency.tag()]);
    mix_bytes(&mut h, &(memo.len() as u64).to_le_bytes());
    mix_bytes(&mut h, memo.as_bytes());
    h
}

/// Serializes one [`LedgerRecord`] into a deterministic length-prefixed binary
/// frame.
///
/// # Errors
/// Returns [`LedgerError::InvalidCodec`] if any string field exceeds
/// [`MAX_FIELD_BYTES`].
pub fn encode_record(record: &LedgerRecord) -> Result<Vec<u8>, LedgerError> {
    let LedgerRecord {
        id,
        account,
        amount_cents,
        currency,
        memo,
    } = record;
    let acct_bytes = account.as_bytes();
    let memo_bytes = memo.as_bytes();
    if acct_bytes.len() > MAX_FIELD_BYTES || memo_bytes.len() > MAX_FIELD_BYTES
    {
        return Err(LedgerError::InvalidCodec(
            "string field exceeds MAX_FIELD_BYTES".into(),
        ));
    }
    let acct_len = u32::try_from(acct_bytes.len()).map_err(|_| {
        LedgerError::InvalidCodec("account length overflow".into())
    })?;
    let memo_len = u32::try_from(memo_bytes.len()).map_err(|_| {
        LedgerError::InvalidCodec("memo length overflow".into())
    })?;

    let mut out = Vec::with_capacity(
        8 + 8 + 1 + 4 + acct_bytes.len() + 4 + memo_bytes.len(),
    );
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&amount_cents.to_le_bytes());
    out.push(currency.tag());
    out.extend_from_slice(&acct_len.to_le_bytes());
    out.extend_from_slice(acct_bytes);
    out.extend_from_slice(&memo_len.to_le_bytes());
    out.extend_from_slice(memo_bytes);
    Ok(out)
}

/// Decodes one [`LedgerRecord`] from a binary frame with strict length bounds.
///
/// # Errors
/// Returns [`LedgerError::InvalidCodec`] if the input is truncated, corrupt, or
/// exceeds [`MAX_FIELD_BYTES`].
pub fn decode_record(
    bytes: &[u8],
) -> Result<(LedgerRecord, usize), LedgerError> {
    let mut cursor = 0usize;
    let id = read_u64(bytes, &mut cursor)?;
    let amount_cents = read_i64(bytes, &mut cursor)?;
    let tag = read_u8(bytes, &mut cursor)?;
    let currency = Currency::from_tag(tag)?;
    let account = read_bounded_str(bytes, &mut cursor)?;
    let memo = read_bounded_str(bytes, &mut cursor)?;
    Ok((
        LedgerRecord {
            id,
            account,
            amount_cents,
            currency,
            memo,
        },
        cursor,
    ))
}

fn read_u8(buf: &[u8], cur: &mut usize) -> Result<u8, LedgerError> {
    let b = *buf
        .get(*cur)
        .ok_or_else(|| LedgerError::InvalidCodec("unexpected EOF".into()))?;
    *cur += 1;
    Ok(b)
}

fn read_u32(buf: &[u8], cur: &mut usize) -> Result<u32, LedgerError> {
    let end = cur
        .checked_add(4)
        .ok_or_else(|| LedgerError::InvalidCodec("cursor overflow".into()))?;
    let slice = buf
        .get(*cur..end)
        .ok_or_else(|| LedgerError::InvalidCodec("unexpected EOF".into()))?;
    let arr: [u8; 4] = slice
        .try_into()
        .map_err(|_| LedgerError::InvalidCodec("bad u32 slice".into()))?;
    *cur = end;
    Ok(u32::from_le_bytes(arr))
}

fn read_u64(buf: &[u8], cur: &mut usize) -> Result<u64, LedgerError> {
    let end = cur
        .checked_add(8)
        .ok_or_else(|| LedgerError::InvalidCodec("cursor overflow".into()))?;
    let slice = buf
        .get(*cur..end)
        .ok_or_else(|| LedgerError::InvalidCodec("unexpected EOF".into()))?;
    let arr: [u8; 8] = slice
        .try_into()
        .map_err(|_| LedgerError::InvalidCodec("bad u64 slice".into()))?;
    *cur = end;
    Ok(u64::from_le_bytes(arr))
}

fn read_i64(buf: &[u8], cur: &mut usize) -> Result<i64, LedgerError> {
    let end = cur
        .checked_add(8)
        .ok_or_else(|| LedgerError::InvalidCodec("cursor overflow".into()))?;
    let slice = buf
        .get(*cur..end)
        .ok_or_else(|| LedgerError::InvalidCodec("unexpected EOF".into()))?;
    let arr: [u8; 8] = slice
        .try_into()
        .map_err(|_| LedgerError::InvalidCodec("bad i64 slice".into()))?;
    *cur = end;
    Ok(i64::from_le_bytes(arr))
}

fn read_bounded_str(
    buf: &[u8],
    cur: &mut usize,
) -> Result<String, LedgerError> {
    let raw_len = read_u32(buf, cur)?;
    let len = usize::try_from(raw_len)
        .map_err(|_| LedgerError::InvalidCodec("length overflow".into()))?;
    if len > MAX_FIELD_BYTES {
        return Err(LedgerError::InvalidCodec(format!(
            "field length {len} exceeds limit {MAX_FIELD_BYTES}"
        )));
    }
    let end = cur
        .checked_add(len)
        .ok_or_else(|| LedgerError::InvalidCodec("cursor overflow".into()))?;
    let slice = buf
        .get(*cur..end)
        .ok_or_else(|| LedgerError::InvalidCodec("truncated string".into()))?;
    let s = std::str::from_utf8(slice)
        .map_err(|_| LedgerError::InvalidCodec("invalid UTF-8".into()))?;
    *cur = end;
    Ok(s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_hash_stability() {
        let rec = LedgerRecord {
            id: 42,
            account: "treasury".into(),
            amount_cents: 12_500,
            currency: Currency::Eur,
            memo: "wire".into(),
        };
        let encoded = encode_record(&rec).expect("encode");
        let (decoded, used) = decode_record(&encoded).expect("decode");
        assert_eq!(used, encoded.len());
        assert_eq!(decoded, rec);
        assert_eq!(canonical_hash(&decoded), canonical_hash(&rec));
    }
}
