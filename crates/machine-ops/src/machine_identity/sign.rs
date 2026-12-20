//! The one signer: `sign(purpose, payload)` under `pacer-machine-sig/v1` (SEC-15, `src/identity/sign.ts`).
//! Every signature and every refusal is recorded in the identity audit log.
use super::{
    CoreError, Ctx, Env, IDENTITY_DIR, Key, Value,
    audit::{Entry, Outcome, audit_signature},
    base32, internal, invalid, io_error, load_locked, with_identity_lock, write_private_file,
};
use ring::signature::{ED25519, UnparsedPublicKey};
use serde_json::Map;
use std::fs;

pub const SIG_DOMAIN: &str = "pacer-machine-sig/v1";
const TK_PREFIX: &[u8] = b"transport-key/v1\0";

#[derive(Debug)]
pub struct Signed {
    pub signature: Vec<u8>,
    pub machine_id: String,
}

/// `^[a-z0-9][a-z0-9-]{1,63}$`
fn valid_purpose(purpose: &str) -> bool {
    let b = purpose.as_bytes();
    (2..=64).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// The host's own plugin id: only rotation signs under it, never a caller of `sign`.
const HOST_ID: &str = "pacer";

/// The exact bytes a signature covers: domain, plugin id, purpose, then the payload.
pub fn signed_message(plugin_id: &str, purpose: &str, payload: &[u8]) -> Vec<u8> {
    let mut message = format!("{SIG_DOMAIN}\0{plugin_id}\0{purpose}\0").into_bytes();
    message.extend_from_slice(payload);
    message
}

/// The payload a `transport-key` signature covers: a fixed prefix and the 32-byte key.
pub fn transport_key_payload(key: &[u8]) -> Result<Vec<u8>, CoreError> {
    if key.len() != 32 {
        return Err(invalid("Transport keys are 32 bytes"));
    }
    let mut out = TK_PREFIX.to_vec();
    out.extend_from_slice(key);
    Ok(out)
}

fn tk_path(ctx: &Ctx) -> std::path::PathBuf {
    ctx.pacer_home
        .join(IDENTITY_DIR)
        .join("transport-keys.json")
}

fn read_tks(ctx: &Ctx) -> Result<Map<String, Value>, CoreError> {
    let path = tk_path(ctx);
    if !path.exists() {
        return Ok(Map::new());
    }
    match serde_json::from_slice::<Value>(&fs::read(path).map_err(io_error)?).map_err(io_error)? {
        Value::Object(map) => Ok(map),
        _ => Err(internal("transport-keys.json is not an object")),
    }
}

/// The transport key (base32) last signed for `plugin_id`, if any.
pub fn current_transport_key(ctx: &Ctx, plugin_id: &str) -> Result<Option<String>, CoreError> {
    Ok(read_tks(ctx)?
        .get(plugin_id)
        .and_then(Value::as_str)
        .map(str::to_owned))
}

fn refuse(
    ctx: &Ctx,
    plugin_id: &str,
    purpose: &str,
    payload: &[u8],
    reason: &str,
    message: &str,
) -> CoreError {
    if let Err(e) = audit_signature(
        ctx,
        &Entry {
            plugin_id,
            purpose,
            payload: Some(payload),
            outcome: Outcome::Refused,
            reason: Some(reason),
            machine_id: None,
        },
    ) {
        eprintln!(
            "pacer: could not audit a refused signing request: {}",
            e.message
        );
    }
    invalid(message)
}

fn check_request(
    ctx: &Ctx,
    plugin_id: &str,
    purpose: &str,
    payload: &[u8],
) -> Result<(), CoreError> {
    if !valid_purpose(purpose) {
        return Err(refuse(
            ctx,
            plugin_id,
            purpose,
            payload,
            "invalid purpose",
            "Signing purpose must be 2-64 lowercase letters, digits and hyphens",
        ));
    }
    if purpose == "transport-key"
        && (payload.len() != TK_PREFIX.len() + 32 || !payload.starts_with(TK_PREFIX))
    {
        return Err(refuse(
            ctx,
            plugin_id,
            purpose,
            payload,
            "invalid transport-key payload",
            "transport-key payload must be \"transport-key/v1\" 0x00 followed by a 32-byte key",
        ));
    }
    Ok(())
}

/// Record a signing request an outside plugin made and the host refused before signing (an
/// undeclared capability or purpose, a malformed request), as the TS broker does with
/// `auditSignature`. `payload` is absent when the request carried none that decoded.
pub fn audit_refusal(
    ctx: &Ctx,
    plugin_id: &str,
    purpose: &str,
    payload: Option<&[u8]>,
    reason: &str,
) {
    let result = audit_signature(
        ctx,
        &Entry {
            plugin_id,
            purpose,
            payload,
            outcome: Outcome::Refused,
            reason: Some(reason),
            machine_id: None,
        },
    );
    if let Err(e) = result {
        eprintln!(
            "pacer: could not audit a refused signing request: {}",
            e.message
        );
    }
}

/// Why `sign_plugin` signed nothing.
#[derive(Debug)]
pub enum SignRefusal {
    /// The home looks copied from another machine (SEC-15): it signs nothing until rotated.
    /// Already audited.
    CopiedHome,
    /// Any other refusal or failure, as `sign` reports it.
    Other(CoreError),
}

/// `sign`, telling the caller a copied-home refusal apart from the rest without reading text.
pub fn sign_plugin(
    ctx: &Ctx,
    env: &Env<'_>,
    plugin_id: &str,
    purpose: &str,
    payload: &[u8],
) -> Result<Signed, SignRefusal> {
    let copied = std::cell::Cell::new(false);
    sign_flagged(ctx, env, plugin_id, purpose, payload, &copied).map_err(|error| {
        if copied.get() {
            SignRefusal::CopiedHome
        } else {
            SignRefusal::Other(error)
        }
    })
}

/// Sign with the machine key under the identity lock. Refusals (bad purpose, bad transport-key
/// payload) are audited and returned as `invalid_input`.
pub fn sign(
    ctx: &Ctx,
    env: &Env<'_>,
    plugin_id: &str,
    purpose: &str,
    payload: &[u8],
) -> Result<Signed, CoreError> {
    sign_flagged(
        ctx,
        env,
        plugin_id,
        purpose,
        payload,
        &std::cell::Cell::new(false),
    )
}

fn sign_flagged(
    ctx: &Ctx,
    env: &Env<'_>,
    plugin_id: &str,
    purpose: &str,
    payload: &[u8],
    copied: &std::cell::Cell<bool>,
) -> Result<Signed, CoreError> {
    if !valid_purpose(plugin_id) {
        return Err(refuse(
            ctx,
            plugin_id,
            purpose,
            payload,
            "invalid plugin id",
            "Plugin id must be 2-64 lowercase letters, digits and hyphens",
        ));
    }
    if plugin_id == HOST_ID {
        return Err(refuse(
            ctx,
            plugin_id,
            purpose,
            payload,
            "reserved plugin id",
            "The plugin id \"pacer\" is reserved for the host",
        ));
    }
    check_request(ctx, plugin_id, purpose, payload)?;
    with_identity_lock(ctx, || {
        let (identity, key) = load_locked(ctx, env)?;
        if identity.clone_suspected {
            copied.set(true);
            // Deliberate change from TS: a copied home must not sign as the original machine.
            return Err(refuse(
                ctx,
                plugin_id,
                purpose,
                payload,
                "home looks copied",
                "This home looks copied from another machine, so it cannot sign. Run machine.rotate (pacer machine rotate --yes) to give it its own identity.",
            ));
        }
        sign_with_key(ctx, &key, plugin_id, purpose, payload)
    })
}

/// `sign` with a loaded key; rotation uses it under the identity lock, where `sign` would wait on itself.
pub(super) fn sign_with_key(
    ctx: &Ctx,
    key: &Key,
    plugin_id: &str,
    purpose: &str,
    payload: &[u8],
) -> Result<Signed, CoreError> {
    check_request(ctx, plugin_id, purpose, payload)?;
    let signature = key.sign(&signed_message(plugin_id, purpose, payload));
    audit_signature(
        ctx,
        &Entry {
            plugin_id,
            purpose,
            payload: Some(payload),
            outcome: Outcome::Signed,
            reason: None,
            machine_id: Some(&key.id),
        },
    )?;
    if purpose == "transport-key" {
        let mut tks = read_tks(ctx)?;
        tks.insert(
            plugin_id.to_owned(),
            Value::String(base32(&payload[TK_PREFIX.len()..])),
        );
        let mut text = serde_json::to_string_pretty(&tks).map_err(io_error)?;
        text.push('\n');
        write_private_file(&tk_path(ctx), text.as_bytes())?;
    }
    Ok(Signed {
        signature,
        machine_id: key.id.clone(),
    })
}

/// Strict base32: a length no byte count produces, or non-zero trailing bits, is refused.
fn from_base32(text: &str) -> Option<Vec<u8>> {
    const ALPHABET: &str = "abcdefghijklmnopqrstuvwxyz234567";
    let (mut out, mut bits, mut value) = (Vec::new(), 0u32, 0u32);
    for ch in text.chars() {
        let i = ALPHABET.find(ch)? as u32;
        value = ((value << 5) | i) & 0xffff;
        bits += 5;
        if bits >= 8 {
            out.push(((value >> (bits - 8)) & 255) as u8);
            bits -= 8;
        }
    }
    (bits < 5 && value & ((1 << bits) - 1) == 0).then_some(out)
}

/// True when `signature` is `machine_id`'s signature over the domain-separated message.
pub fn verify_from(
    machine_id: &str,
    plugin_id: &str,
    purpose: &str,
    payload: &[u8],
    signature: &[u8],
) -> bool {
    if machine_id.len() != 52 {
        return false;
    }
    let Some(public) = from_base32(machine_id) else {
        return false;
    };
    UnparsedPublicKey::new(&ED25519, public)
        .verify(&signed_message(plugin_id, purpose, payload), signature)
        .is_ok()
}
