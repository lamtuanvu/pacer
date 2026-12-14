//! Chunked results: a result too large for one frame arrives in `$/resultChunk` pieces and
//! ends with `{"_chunkedResult":{"bytes":N}}`.
//!
//! The pieces are held in memory, bounded, never on disk, so there is no path to traverse
//! or to swap. One call owns one [`ResultStaging`]; it dies with the call. The bounds are
//! the TypeScript host's: contiguous offsets, 256 KiB a piece, 16 MiB in all, canonical
//! base64, and a finish that must name exactly the bytes staged.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Map, Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// Most bytes in one piece.
pub const CHUNK: usize = 256 * 1024;
/// Most bytes in one staged result.
pub const MAX_RESULT: usize = 16 * 1024 * 1024;
/// Longest base64 text of one piece.
pub const MAX_BASE64: usize = 349_528;

#[derive(Debug, PartialEq, Eq)]
pub enum StagingError {
    /// A malformed or out-of-order piece, or a bound passed.
    Invalid(&'static str),
    /// The transfer is already finished.
    Done,
}

impl StagingError {
    pub fn message(&self) -> &'static str {
        match self {
            Self::Invalid(m) => m,
            Self::Done => "result transfer is already complete",
        }
    }
}

/// Most bytes all calls of one host may hold staged at once (S2.12 review N3: each call may
/// stage 16 MiB, so many concurrent plugin calls could otherwise take that many times over).
pub const HOST_BUDGET: usize = 64 * 1024 * 1024;

/// What the staged results of every call of a host may hold in all. A piece that would pass
/// it is refused; the bytes come back when the call's staging ends.
#[derive(Debug)]
pub struct StagingBudget {
    used: AtomicUsize,
    limit: usize,
}

impl StagingBudget {
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            used: AtomicUsize::new(0),
            limit,
        })
    }

    /// Take `bytes` from the budget; false when that would pass the limit.
    pub fn try_reserve_bytes(&self, bytes: usize) -> bool {
        self.reserve(bytes)
    }

    /// Give `bytes` back.
    pub fn release_bytes(&self, bytes: usize) {
        self.release(bytes);
    }

    fn reserve(&self, bytes: usize) -> bool {
        self.used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(bytes).filter(|total| *total <= self.limit)
            })
            .is_ok()
    }

    fn release(&self, bytes: usize) {
        let _ = self
            .used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                Some(used.saturating_sub(bytes))
            });
    }

    /// Bytes held now.
    pub fn used(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }
}

#[derive(Default)]
pub struct ResultStaging {
    bytes: Vec<u8>,
    started: bool,
    finished: bool,
    budget: Option<Arc<StagingBudget>>,
    reserved: usize,
}

impl Drop for ResultStaging {
    fn drop(&mut self) {
        if let Some(budget) = &self.budget {
            budget.release(self.reserved);
        }
    }
}

/// The base64 alphabet and padding only, in whole quads (the schema's pattern).
fn canonical_base64(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return false;
    }
    let pad = bytes.iter().rev().take_while(|b| **b == b'=').count();
    pad <= 2
        && bytes[..bytes.len() - pad]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/')
}

impl ResultStaging {
    /// Staging that draws its bytes from a host-wide budget.
    pub fn with_budget(budget: Arc<StagingBudget>) -> Self {
        Self {
            bytes: Vec::new(),
            started: false,
            finished: false,
            budget: Some(budget),
            reserved: 0,
        }
    }

    /// Whether a piece has arrived (a plain result is then refused).
    pub fn started(&self) -> bool {
        self.started
    }

    /// Parse and stage one `$/resultChunk` request. Returns `{bytes: staged so far}`.
    pub fn stage_params(&mut self, params: &Value) -> Result<Value, StagingError> {
        let object = params
            .as_object()
            .ok_or(StagingError::Invalid("malformed result chunk"))?;
        let positive = |name: &str| object.get(name).and_then(Value::as_u64).filter(|n| *n > 0);
        let strict = object
            .keys()
            .all(|k| matches!(k.as_str(), "request" | "offset" | "base64"));
        let (Some(_), Some(offset), Some(text)) = (
            positive("request"),
            object.get("offset").and_then(Value::as_u64),
            object.get("base64").and_then(Value::as_str),
        ) else {
            return Err(StagingError::Invalid("malformed result chunk"));
        };
        if !strict {
            return Err(StagingError::Invalid("malformed result chunk"));
        }
        let staged = self.stage(offset, text)?;
        Ok(json!({"bytes": staged}))
    }

    /// Append the piece at `offset`, which must be where the last one ended.
    pub fn stage(&mut self, offset: u64, base64: &str) -> Result<usize, StagingError> {
        self.started = true;
        if self.finished {
            return Err(StagingError::Done);
        }
        if usize::try_from(offset).ok() != Some(self.bytes.len()) {
            return Err(StagingError::Invalid(
                "result chunk offset must be contiguous",
            ));
        }
        if base64.len() > MAX_BASE64 || !canonical_base64(base64) {
            return Err(StagingError::Invalid("invalid result chunk encoding"));
        }
        let piece = STANDARD
            .decode(base64)
            .map_err(|_| StagingError::Invalid("invalid result chunk encoding"))?;
        if piece.is_empty() || piece.len() > CHUNK || self.bytes.len() + piece.len() > MAX_RESULT {
            return Err(StagingError::Invalid("result exceeds 16 MiB limit"));
        }
        if let Some(budget) = &self.budget {
            if !budget.reserve(piece.len()) {
                return Err(StagingError::Invalid(
                    "too many chunked results are in flight",
                ));
            }
            self.reserved += piece.len();
        }
        self.bytes.extend_from_slice(&piece);
        Ok(self.bytes.len())
    }

    /// The completion envelope's byte count, if `value` is exactly one.
    pub fn completion(value: &Value) -> Option<u64> {
        let object: &Map<String, Value> = value.as_object()?;
        if object.len() != 1 {
            return None;
        }
        let inner = object.get("_chunkedResult")?.as_object()?;
        if inner.len() != 1 {
            return None;
        }
        inner.get("bytes")?.as_u64()
    }

    /// Assemble the result: the staged bytes must be exactly `expected`, and valid JSON.
    pub fn finish(&mut self, expected: u64) -> Result<Value, StagingError> {
        if self.finished {
            return Err(StagingError::Done);
        }
        self.finished = true;
        if expected == 0 || usize::try_from(expected).ok() != Some(self.bytes.len()) {
            return Err(StagingError::Invalid(
                "result completion length does not match staged bytes",
            ));
        }
        let bytes = std::mem::take(&mut self.bytes);
        if let Some(budget) = &self.budget {
            budget.release(std::mem::take(&mut self.reserved));
        }
        serde_json::from_slice(&bytes)
            .map_err(|_| StagingError::Invalid("staged result is not complete valid JSON"))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn b64(bytes: &[u8]) -> String {
        STANDARD.encode(bytes)
    }

    #[test]
    fn pieces_assemble_into_the_result() {
        let mut s = ResultStaging::default();
        assert_eq!(s.stage(0, &b64(b"{\"a\":")).unwrap(), 5);
        assert_eq!(s.stage(5, &b64(b"[1,2]}")).unwrap(), 11);
        assert_eq!(s.finish(11).unwrap(), json!({"a": [1, 2]}));
    }

    #[test]
    fn offsets_must_be_contiguous() {
        let mut s = ResultStaging::default();
        s.stage(0, &b64(b"{}")).unwrap();
        assert!(s.stage(0, &b64(b"{}")).is_err(), "a replayed piece");
        assert!(s.stage(5, &b64(b"{}")).is_err(), "a gap");
    }

    #[test]
    fn a_bad_encoding_is_refused() {
        let mut s = ResultStaging::default();
        for text in [
            "", "abc", "ab=c", "a===", "ab cd", "ab\ncd", "AB!D", "QQ=A", "QR==",
        ] {
            assert!(s.stage(0, text).is_err(), "{text:?}");
        }
        assert!(s.stage(0, "QQ==").is_ok());
    }

    #[test]
    fn a_piece_over_256_kib_is_refused() {
        let mut s = ResultStaging::default();
        assert!(s.stage(0, &b64(&vec![b' '; CHUNK + 1])).is_err());
        assert!(s.stage(0, &b64(&vec![b' '; CHUNK])).is_ok());
    }

    #[test]
    fn the_result_is_capped_at_16_mib() {
        let mut s = ResultStaging::default();
        let piece = b64(&vec![b' '; CHUNK]);
        let mut offset = 0u64;
        for _ in 0..(MAX_RESULT / CHUNK) {
            s.stage(offset, &piece).unwrap();
            offset += CHUNK as u64;
        }
        assert_eq!(
            s.stage(offset, "QQ==").unwrap_err(),
            StagingError::Invalid("result exceeds 16 MiB limit")
        );
    }

    #[test]
    fn finish_must_name_the_staged_length_and_valid_json() {
        let mut s = ResultStaging::default();
        s.stage(0, &b64(b"{\"a\":1}")).unwrap();
        assert!(s.finish(3).is_err());
        let mut s = ResultStaging::default();
        s.stage(0, &b64(b"{\"a\":")).unwrap();
        assert!(s.finish(5).is_err(), "truncated JSON");
        let mut s = ResultStaging::default();
        assert!(s.finish(0).is_err(), "nothing staged");
    }

    #[test]
    fn the_host_budget_is_shared_and_comes_back() {
        let budget = StagingBudget::new(300_000);
        let piece = b64(&vec![b' '; 200_000]);
        let mut a = ResultStaging::with_budget(budget.clone());
        let mut b = ResultStaging::with_budget(budget.clone());
        a.stage(0, &piece).unwrap();
        assert_eq!(
            b.stage(0, &piece).unwrap_err(),
            StagingError::Invalid("too many chunked results are in flight")
        );
        assert_eq!(budget.used(), 200_000);
        drop(a);
        assert_eq!(budget.used(), 0, "a dropped call returns its bytes");
        b.stage(0, &piece).unwrap();
        let _ = b.finish(200_000);
        assert_eq!(budget.used(), 0, "a finished call returns its bytes");
    }

    #[test]
    fn a_finished_transfer_takes_no_more() {
        let mut s = ResultStaging::default();
        s.stage(0, &b64(b"1")).unwrap();
        s.finish(1).unwrap();
        assert_eq!(s.stage(1, "QQ==").unwrap_err(), StagingError::Done);
        assert_eq!(s.finish(1).unwrap_err(), StagingError::Done);
    }

    #[test]
    fn params_are_strict() {
        let mut s = ResultStaging::default();
        for params in [
            json!({"request": 1, "offset": 0, "base64": "QQ==", "extra": 1}),
            json!({"offset": 0, "base64": "QQ=="}),
            json!({"request": 0, "offset": 0, "base64": "QQ=="}),
            json!({"request": 1, "offset": -1, "base64": "QQ=="}),
            json!({"request": 1, "offset": "0", "base64": "QQ=="}),
            json!([]),
        ] {
            assert!(s.stage_params(&params).is_err(), "{params}");
        }
        assert_eq!(
            s.stage_params(&json!({"request": 1, "offset": 0, "base64": "QQ=="}))
                .unwrap(),
            json!({"bytes": 1})
        );
    }

    #[test]
    fn only_the_exact_envelope_is_a_completion() {
        assert_eq!(
            ResultStaging::completion(&json!({"_chunkedResult": {"bytes": 9}})),
            Some(9)
        );
        for v in [
            json!({"_chunkedResult": {"bytes": 9}, "x": 1}),
            json!({"_chunkedResult": {"bytes": 9, "x": 1}}),
            json!({"_chunkedResult": 9}),
            json!({"ok": true}),
            json!([1]),
        ] {
            assert_eq!(ResultStaging::completion(&v), None, "{v}");
        }
    }
}
