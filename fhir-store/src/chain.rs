//! The tamper-evidence hash chain, computed in this process (spec M3.16,
//! M3.16a).
//!
//! # Why not in the database
//!
//! Earlier versions computed these digests in SQL, inside the same statement
//! that inserted the row. That bought two real properties — the hashed
//! timestamp was the database's own `now()`, and the read of the previous
//! digest could not race the insert — and cost something more important.
//!
//! The digests are **unkeyed** and their pre-image format is public. Any
//! party who can write SQL can therefore also produce a correct digest for
//! whatever they wrote. Keeping the computation inside the database puts the
//! means of forgery in the same place as the data being forged, and
//! forecloses the only fix: a **keyed** digest (a MAC) whose key the database
//! never holds. A key stored where the attacker already has write access
//! protects nothing.
//!
//! So the honest statement of what this buys today, unkeyed:
//!
//! - It detects **careless or unaware modification** — a migration, a stray
//!   `UPDATE`, a restored-from-the-wrong-backup row.
//! - It supports an **external witness**: record the chain head somewhere the
//!   database cannot reach, and truncation or wholesale rewriting becomes
//!   detectable even against an attacker who can recompute digests.
//!
//! It does **not** by itself stop an attacker with SQL write access who knows
//! the format. That is what the **keyed** mode below is for.
//!
//! # Keyed mode (the actual fix)
//!
//! With `<prefix>_CHAIN_KEY` set (see [`ChainKey::from_env`]), each link is an HMAC rather than a bare hash:
//! `HMAC-SHA-256` and `HMAC-SHA3-256`, both FIPS-approved constructions
//! (198-1 over 180-4 and 202). The key lives in this process — from the
//! environment, or a file the database role cannot read — and is **never**
//! written to the database, never logged, and never sent in a query.
//!
//! That is the whole point. An attacker with SQL write access can rewrite any
//! row, but cannot produce a digest that verifies, because forging one
//! requires a secret that is not in the place they broke into. Storing the
//! key in the database would return the design to where it started.
//!
//! Each row records the **key id** that signed it, so keys can rotate without
//! invalidating history, and so a verifier can say *"signed with k2, which I
//! do not have"* — which is not the same claim as *"this row was tampered
//! with"*, and must never be reported as if it were.
//!
//! # Keeping the two lost properties
//!
//! Both survive without SQL-side hashing:
//!
//! - The timestamp is still the database's. It is read with `now()` in the
//!   same transaction and written back verbatim, so the value hashed is the
//!   value stored.
//! - The read of the previous digest still cannot race, because the write
//!   path already holds a `SELECT … FOR UPDATE` row lock on the base row for
//!   this resource id before it appends history.

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest as _, Sha256};
use sha3::Sha3_256;
use zeroize::Zeroizing;

/// Encode bytes as lowercase hex.
#[must_use]
pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Decode a hex string into bytes without slicing `&str` on byte indices.
///
/// Slicing `&s[i..i + 2]` panics on even-byte-length non-ASCII input if a
/// multi-byte UTF-8 character straddles `i`; decoding raw ASCII bytes avoids
/// that panic entirely.
///
/// # Errors
/// Returns an error if the length is odd or any byte is not an ASCII hex digit.
pub fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    fn nibble(b: u8) -> Result<u8, String> {
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            _ => Err("invalid hex".into()),
        }
    }
    let bytes = s.as_bytes();
    let (pairs, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err("odd-length hex".into());
    }
    let mut out = Vec::with_capacity(pairs.len());
    for &[hi, lo] in pairs {
        out.push((nibble(hi)? << 4) | nibble(lo)?);
    }
    Ok(out)
}

/// The signing key for keyed mode, and the id recorded alongside each row.
///
/// The secret is zeroed when the key is dropped. Freed memory is not
/// scrubbed by default, so a key would otherwise linger in the heap and be
/// recoverable from a core dump or a crash report — which is a longer life
/// than a secret should have.
#[derive(Clone, zeroize::ZeroizeOnDrop)]
pub struct ChainKey {
    #[zeroize(skip)]
    id: String,
    secret: Vec<u8>,
}

impl std::fmt::Debug for ChainKey {
    /// Never renders the secret. A key that reaches a log is a key that has
    /// left the process, which is the one thing this design promises it does
    /// not do.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChainKey")
            .field("id", &self.id)
            .field("secret", &"<redacted>")
            .finish()
    }
}

impl ChainKey {
    /// Build from hex, rejecting keys too short to be worth having.
    ///
    /// # Errors
    /// If the hex is malformed, shorter than 32 bytes, or the key id is empty
    /// or contains `:` (the separator in `<key-id>:<hex>` tags).
    pub fn from_hex(id: &str, hex: &str) -> Result<Self, String> {
        Self::validate_id(id)?;
        let hex = hex.trim();
        if !hex.len().is_multiple_of(2) {
            return Err("chain key must be hex (even number of digits)".into());
        }
        let secret = hex_decode(hex).map_err(|_| "chain key is not valid hex".to_string())?;
        if secret.len() < 32 {
            return Err(format!(
                "chain key is {} bytes; at least 32 are required",
                secret.len()
            ));
        }
        Ok(Self {
            id: id.to_string(),
            secret,
        })
    }

    fn validate_id(id: &str) -> Result<(), String> {
        if id.is_empty() {
            return Err("chain key id must not be empty".into());
        }
        // `mac()` writes `<key-id>:<hex>` and `KeyRing::check` splits on the
        // first `:`; allowing `:` in an id would sign rows that can never verify.
        if id.contains(':') {
            return Err("chain key id must not contain ':'".into());
        }
        Ok(())
    }

    /// Read a key from a file, rejecting one any other account can read.
    ///
    /// Preferred over the environment. A variable is visible in
    /// `/proc/<pid>/environ`, survives into crash dumps, is reported by
    /// orchestrators and `docker inspect`, and is inherited by every child
    /// process. A file is none of those, is what Kubernetes secrets and
    /// systemd credentials already produce, and can have its permissions
    /// checked — which this does, because a key readable by the whole
    /// machine is not a key.
    ///
    /// # Errors
    /// If the file is missing, group- or world-readable, or not a valid key.
    pub fn from_file(id: &str, path: &std::path::Path) -> Result<Self, String> {
        use std::io::Read as _;
        let mut file =
            std::fs::File::open(path).map_err(|e| format!("chain key {}: {e}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            // Check permissions on the already-open file descriptor rather than
            // re-statting the path (avoids a metadata -> read TOCTOU window).
            let meta = file
                .metadata()
                .map_err(|e| format!("chain key {}: {e}", path.display()))?;
            let mode = meta.permissions().mode() & 0o077;
            if mode != 0 {
                return Err(format!(
                    "chain key {} is readable by group or other (mode {:o}); \
                     chmod 600 it",
                    path.display(),
                    meta.permissions().mode() & 0o777
                ));
            }
        }
        let mut hex = Zeroizing::new(String::new());
        file.read_to_string(&mut hex)
            .map_err(|e| format!("chain key {}: {e}", path.display()))?;
        Self::from_hex(id, &hex)
    }

    /// Generate a fresh 32-byte key and write it to `path` as hex, readable
    /// only by the owner.
    ///
    /// Creating the file with `0600` from the start matters more than it
    /// looks. The obvious shell equivalent, `openssl rand -hex 32 > key`,
    /// applies the process umask — commonly `022`, giving `0644` — which
    /// [`Self::from_file`] then refuses. Worse, the secret exists
    /// world-readable for the moment between creation and `chmod`.
    ///
    /// Refuses to overwrite: silently replacing a signing key would orphan
    /// every row it had signed.
    ///
    /// # Errors
    /// If `id` is invalid, the file exists, or it cannot be created.
    pub fn generate_to_file(id: &str, path: &std::path::Path) -> Result<Self, String> {
        use std::io::Write as _;
        // Validate `id` before creating the file so a bad id never leaves an
        // orphan key file behind on disk.
        Self::validate_id(id)?;
        let mut secret = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *secret).map_err(|e| format!("no entropy available: {e}"))?;
        let hex = Zeroizing::new(hex_encode(&*secret));

        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut f = opts
            .open(path)
            .map_err(|e| format!("chain key {}: {e}", path.display()))?;
        writeln!(f, "{}", *hex).map_err(|e| format!("chain key {}: {e}", path.display()))?;
        Ok(Self {
            id: id.to_string(),
            secret: secret.to_vec(),
        })
    }

    /// Read from `<prefix>_CHAIN_KEY` (hex) and `<prefix>_CHAIN_KEY_ID`.
    ///
    /// `prefix` is the caller's own port name, e.g. `"FHIR_POSTGRESQL"` —
    /// this function is shared, engine-independent code (`X15.1`), so it
    /// cannot know which port it is linked into and must be told. It used to
    /// hardcode `FHIR_SQLITE_CHAIN_KEY` regardless of caller, which meant
    /// every other port's own documented variable name
    /// (`FHIR_POSTGRESQL_CHAIN_KEY` and so on) silently did nothing — found
    /// and fixed as `audit.md` **F-70**.
    ///
    /// Absent means unkeyed, which is a supported but weaker mode: callers
    /// are expected to say so at startup rather than let it pass silently.
    ///
    /// # Errors
    /// If the key is present but unusable.
    pub fn from_env(prefix: &str) -> Result<Option<Self>, String> {
        let key_name = format!("{prefix}_CHAIN_KEY");
        let id_name = format!("{prefix}_CHAIN_KEY_ID");
        Self::from_settings(
            &key_name,
            std::env::var_os(&key_name),
            &id_name,
            std::env::var_os(&id_name),
        )
    }

    /// The settings behind [`Self::from_env`]. A value that is set but not
    /// Unicode is an error, never "absent" (RCA-IN-4): treating an unusable
    /// key as unset would silently weaken the chain to unkeyed.
    fn from_settings(
        key_name: &str,
        key: Option<std::ffi::OsString>,
        id_name: &str,
        id: Option<std::ffi::OsString>,
    ) -> Result<Option<Self>, String> {
        let Some(hex) = key else {
            return Ok(None);
        };
        let hex = Zeroizing::new(
            hex.into_string()
                .map_err(|_| format!("{key_name} is set but is not valid Unicode"))?,
        );
        let id = match id {
            // RCA-IN-3: absent only (the default key id "k1", documented above)
            None => "k1".to_string(),
            Some(v) => v
                .into_string()
                .map_err(|_| format!("{id_name} is set but is not valid Unicode"))?,
        };
        Self::from_hex(&id, &hex).map(Some)
    }

    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
}

/// The zero digest a chain starts from, for both algorithms (32 bytes).
pub const GENESIS: [u8; 32] = [0u8; 32];

/// The algorithms a chain is kept under, in report order.
///
/// Two design families, deliberately: SHA-256 is Merkle–Damgård and SHA3-256
/// is a sponge, so the line of cryptanalysis that took MD5 and SHA-1 — both
/// Merkle–Damgård — cannot take both. Both are FIPS-approved (180-4, 202).
pub const ALGORITHMS: [&str; 2] = ["sha256", "sha3-256"];

/// Who and why, as a history row records it (`M3.15`). An empty string is the
/// same as an absent one: Oracle stores one as the other.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Envelope<'a> {
    pub actor: &'a str,
    pub actor_source: Option<&'a str>,
    pub client: Option<&'a str>,
    pub request_id: Option<&'a str>,
    pub reason: Option<&'a str>,
}

impl<'a> From<&'a crate::Audit> for Envelope<'a> {
    fn from(a: &'a crate::Audit) -> Self {
        Self {
            actor: &a.actor,
            actor_source: a.actor_source.as_deref(),
            client: a.client.as_deref(),
            request_id: a.request_id.as_deref(),
            reason: a.reason.as_deref(),
        }
    }
}

/// What starts a version 2 pre-image. A version 1 pre-image starts with the id,
/// which cannot hold a NUL, so neither can be read as the other.
const PREIMAGE_V2: &[u8] = b"\0fhir-history-2";

/// The bytes a history row commits to (`M3.16`): the row and its whole audit
/// envelope, each field with its length, so that no two rows share them.
///
/// `resource` MUST be the **stored** normalized form (`jsonb::text`), not the
/// submitted text: `jsonb` reorders keys and rewrites number spellings, so
/// hashing the input would make every chain fail the moment it was checked
/// against what was actually saved.
///
/// Defined once, and used by both the writer and the verifier, so the two
/// cannot drift into disagreeing about what was signed.
#[must_use]
pub fn preimage(
    id: &str,
    version_id: i64,
    last_updated: &str,
    op: &str,
    resource: Option<&str>,
    by: Envelope<'_>,
) -> Vec<u8> {
    let version_id = version_id.to_string();
    let mut out = PREIMAGE_V2.to_vec();
    for field in [
        Some(id),
        Some(version_id.as_str()),
        Some(last_updated),
        Some(op),
        resource,
        Some(by.actor),
        by.actor_source,
        by.client,
        by.request_id,
        by.reason,
    ] {
        // Absent is a zero byte; present is a one byte, the length, the bytes.
        match field.filter(|f| !f.is_empty()) {
            None => out.push(0),
            Some(f) => {
                out.push(1);
                out.extend_from_slice(&(f.len() as u64).to_be_bytes());
                out.extend_from_slice(f.as_bytes());
            }
        }
    }
    out
}

/// The version 1 pre-image, which rows written before version 2 carry. It
/// covers the actor but no other audit column. For verification only.
#[must_use]
pub fn preimage_v1(
    id: &str,
    version_id: i64,
    last_updated: &str,
    op: &str,
    resource: Option<&str>,
    actor: &str,
) -> Vec<u8> {
    format!(
        "{id}|{version_id}|{last_updated}|{op}|{}|{actor}",
        resource.unwrap_or("")
    )
    .into_bytes()
}

/// Link one row into both chains.
///
/// Unkeyed: `H(prev || preimage)`. Keyed: `HMAC-H(key, prev || preimage)`.
/// The chained predecessor is inside the MAC, so reordering or truncating
/// rows is as detectable as editing one.
#[must_use]
pub fn link(
    prev_sha256: Option<&[u8]>,
    prev_sha3: Option<&[u8]>,
    preimage: &[u8],
) -> (Vec<u8>, Vec<u8>) {
    let mut a = Sha256::new();
    a.update(prev_sha256.unwrap_or(&GENESIS));
    a.update(preimage);
    let mut b = Sha3_256::new();
    b.update(prev_sha3.unwrap_or(&GENESIS));
    b.update(preimage);
    (a.finalize().to_vec(), b.finalize().to_vec())
}

/// The keyed tag over the same pre-image, rendered `<key-id>:<hex>`.
///
/// HMAC-SHA-256 (FIPS 198-1 over 180-4), so the FIPS story stays clean.
///
/// The key id travels **with** the tag. Without it, rotating a key would
/// invalidate every historical row at once — which is indistinguishable from
/// mass tampering, and is the same trap as silently changing a hash format.
/// Retired keys stay loadable, so rotation is additive rather than a flag day.
#[must_use]
pub fn mac(key: &ChainKey, prev_sha256: Option<&[u8]>, preimage: &[u8]) -> String {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(&key.secret)
        .expect("HMAC accepts any key length");
    m.update(prev_sha256.unwrap_or(&GENESIS));
    m.update(preimage);
    let tag = m.finalize().into_bytes();
    let hex = hex_encode(&tag);
    format!("{}:{hex}", key.id)
}

/// What a stored tag turned out to be. Only [`MacCheck::Mismatch`] is a
/// finding; the rest are reasons a row could not be checked, and reporting
/// any of them as tampering would burn an incident response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacCheck {
    /// Verified against the key it names.
    Ok,
    /// **A finding.** The tag does not match; the row or its chain changed.
    Mismatch,
    /// No tag stored — written unkeyed, or before keying was enabled.
    Absent,
    /// Names a key this process does not hold. Not a verdict on the row.
    Unverifiable { key_id: String },
    /// Stored, but not in `<key-id>:<hex>` form.
    Malformed,
}

/// How many history rows got each [`MacCheck`] verdict (`M3.16d`).
///
/// `resign_history` records every row it verifies here, inside the transaction
/// that signs, then asks [`ResignPolicy::permit`] before it signs anything.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MacCounts {
    /// The row's own tag, or a counter-signature standing in for it, verified.
    pub verified: u64,
    /// No tag stored, and no counter-signature that verifies.
    pub absent: u64,
    /// The tag names a key this process does not hold.
    pub unverifiable: u64,
    /// The tag is not in `<key-id>:<hex>` form.
    pub malformed: u64,
    /// The tag does not match its row.
    pub mismatch: u64,
}

impl MacCounts {
    /// Count one row.
    pub fn record(&mut self, verdict: &MacCheck) {
        let n = match verdict {
            MacCheck::Ok => &mut self.verified,
            MacCheck::Absent => &mut self.absent,
            MacCheck::Unverifiable { .. } => &mut self.unverifiable,
            MacCheck::Malformed => &mut self.malformed,
            MacCheck::Mismatch => &mut self.mismatch,
        };
        *n += 1;
    }
}

/// Which history a re-signing may vouch for (`M3.16d`).
///
/// The digests are unkeyed, so whoever can write SQL can forge a row whose
/// chain verifies and clear its tag. Signing such a row gives the forgery the
/// new key's authority, so a row no held key vouches for is signed only when
/// the operator has said how many there are.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ResignPolicy {
    /// Every row must already verify under a key this process holds.
    #[default]
    Strict,
    /// The operator accepts exactly this many rows that no held key vouches
    /// for, having compared the figures with what they expect: the rows written
    /// before keying was enabled, or signed by a key that is lost. The counts
    /// must match exactly. Also how an unkeyed history is signed the first time.
    AcceptUnsigned { absent: u64, unverifiable: u64 },
}

impl ResignPolicy {
    /// Whether rows with these verdicts may be signed. Chain breaks are the
    /// caller's to refuse first, as before; a mismatch is refused here too.
    ///
    /// # Errors
    /// [`ResignRefused`], carrying the counts, when the policy does not cover
    /// them. A malformed or mismatched tag is refused under every policy.
    pub fn permit(self, found: &MacCounts) -> Result<(), ResignRefused> {
        let (absent, unverifiable) = match self {
            Self::Strict => (0, 0),
            Self::AcceptUnsigned {
                absent,
                unverifiable,
            } => (absent, unverifiable),
        };
        if found.malformed == 0
            && found.mismatch == 0
            && found.absent == absent
            && found.unverifiable == unverifiable
        {
            Ok(())
        } else {
            Err(ResignRefused {
                policy: self,
                found: *found,
            })
        }
    }
}

/// Why [`ResignPolicy::permit`] refused. It names counts, never a row or a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResignRefused {
    pub policy: ResignPolicy,
    pub found: MacCounts,
}

impl std::fmt::Display for ResignRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let MacCounts {
            absent,
            unverifiable,
            malformed,
            mismatch,
            ..
        } = self.found;
        write!(
            f,
            "re-signing refused (M3.16d): {absent} row(s) without a tag, {unverifiable} signed by \
             a key not held, {malformed} with a malformed tag, {mismatch} with a tag that does \
             not match"
        )?;
        if malformed != 0 || mismatch != 0 {
            return write!(f, "; malformed and mismatched tags are never accepted");
        }
        match self.policy {
            ResignPolicy::Strict => write!(
                f,
                "; load the missing keys, or accept exactly these counts after checking them"
            ),
            ResignPolicy::AcceptUnsigned {
                absent,
                unverifiable,
            } => write!(
                f,
                "; the caller accepted {absent} without a tag and {unverifiable} signed by a key \
                 not held, and the counts must match exactly"
            ),
        }
    }
}

impl std::error::Error for ResignRefused {}

/// Every key this process can verify with: an optional active signing key
/// (`has_signing == true`, always at index 0 when present), plus any retired
/// keys kept so that history signed under them still checks out without ever
/// signing new rows under a retired key (**F-162**, `M3.16b`, `M3.16d`).
#[derive(Clone, Debug, Default)]
pub struct KeyRing {
    keys: Vec<ChainKey>,
    has_signing: bool,
}

impl KeyRing {
    /// Build from an explicit ordered list: the first signs, the rest verify.
    #[must_use]
    pub fn new(keys: Vec<ChainKey>) -> Self {
        let has_signing = !keys.is_empty();
        Self { keys, has_signing }
    }

    /// Load from files: one signing key, plus retired keys that verify.
    ///
    /// `retired` entries are `id=path`. Any key whose file cannot be read is
    /// an error rather than a silent omission — a retired key quietly
    /// dropped turns its rows *unverifiable*, and an operator who did not
    /// intend that should hear about it at startup, not from an audit.
    ///
    /// # Errors
    /// If any key is missing, badly permissioned, or malformed.
    pub fn from_files(
        signing: Option<(&str, &std::path::Path)>,
        retired: &[(String, std::path::PathBuf)],
    ) -> Result<Self, String> {
        let mut keys = Vec::new();
        let has_signing = signing.is_some();
        if let Some((id, path)) = signing {
            keys.push(ChainKey::from_file(id, path)?);
        }
        for (id, path) in retired {
            keys.push(ChainKey::from_file(id, path)?);
        }
        Ok(Self { keys, has_signing })
    }

    /// Load from the environment.
    ///
    /// `prefix` is the caller's own port name, e.g. `"FHIR_POSTGRESQL"` —
    /// see [`ChainKey::from_env`] for why this must be passed rather than
    /// assumed. `<prefix>_CHAIN_KEY` (hex) with optional
    /// `<prefix>_CHAIN_KEY_ID` is the signing key.
    /// `<prefix>_CHAIN_KEYS_RETIRED` holds `id=hex` pairs, comma-separated,
    /// which verify but never sign.
    ///
    /// Weaker than [`Self::from_files`]: see [`ChainKey::from_file`].
    ///
    /// # Errors
    /// If any key is present but unusable.
    pub fn from_env(prefix: &str) -> Result<Self, String> {
        let mut keys = Vec::new();
        if let Some(k) = ChainKey::from_env(prefix)? {
            keys.push(k);
        }
        let has_signing = !keys.is_empty();
        let retired_name = format!("{prefix}_CHAIN_KEYS_RETIRED");
        let retired = match std::env::var_os(&retired_name) {
            None => None,
            Some(v) => Some(Zeroizing::new(v.into_string().map_err(|_| {
                format!("{retired_name} is set but is not valid Unicode")
            })?)),
        };
        Self::push_retired(keys, has_signing, retired.as_deref().map(String::as_str))
    }

    /// The retired-key half of [`Self::from_env`]: `id=hex` pairs,
    /// comma-separated, appended after the optional signing key so they verify
    /// but never sign. An entry that is not `id=hex`, or whose hex is
    /// unusable, is an error rather than a skipped key.
    fn push_retired(
        mut keys: Vec<ChainKey>,
        has_signing: bool,
        retired: Option<&str>,
    ) -> Result<Self, String> {
        for entry in retired
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            // Never echo `entry` in the error: an operator who omitted `id=`
            // passed a raw hex signing secret, which must not reach a log.
            let (id, hex) = entry
                .split_once('=')
                .ok_or_else(|| "retired key entry is not id=hex".to_string())?;
            keys.push(ChainKey::from_hex(id, hex)?);
        }
        Ok(Self { keys, has_signing })
    }

    /// The active key that signs new rows, if one was configured (`None` for
    /// unkeyed or verify-only retired-key rings, `F-162`).
    #[must_use]
    pub fn signing(&self) -> Option<&ChainKey> {
        if self.has_signing {
            self.keys.first()
        } else {
            None
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Check a stored tag against a recomputed one.
    #[must_use]
    pub fn check(&self, stored: Option<&str>, prev_sha256: Option<&[u8]>, pre: &[u8]) -> MacCheck {
        let Some(stored) = stored else {
            return MacCheck::Absent;
        };
        let Some((id, _)) = stored.split_once(':') else {
            return MacCheck::Malformed;
        };
        let Some(key) = self.keys.iter().find(|k| k.id == id) else {
            return MacCheck::Unverifiable {
                key_id: id.to_string(),
            };
        };
        let expect = mac(key, prev_sha256, pre);
        if digests_equal(stored.as_bytes(), expect.as_bytes()) {
            MacCheck::Ok
        } else {
            MacCheck::Mismatch
        }
    }

    /// Check a stored tag, falling back to a counter-signature (`M3.16d`) only
    /// when the original tag is absent or signed under an unknown key.
    ///
    /// A mismatch on the original tag stays a mismatch regardless of any
    /// counter-signature — otherwise re-signing would bless forged history.
    /// Checking the counter-signature through [`Self::check`] both supports
    /// counter-signatures made under retired keys in this ring and surfaces a
    /// tampered counter-signature as [`MacCheck::Mismatch`] instead of
    /// silently falling back to `Absent`/`Unverifiable`.
    #[must_use]
    pub fn check_with_countersign(
        &self,
        stored: Option<&str>,
        countersign: Option<&str>,
        prev_sha256: Option<&[u8]>,
        pre: &[u8],
    ) -> MacCheck {
        let own = self.check(stored, prev_sha256, pre);
        match (&own, countersign) {
            (MacCheck::Absent | MacCheck::Unverifiable { .. }, Some(have)) => {
                match self.check(Some(have), prev_sha256, pre) {
                    MacCheck::Ok => MacCheck::Ok,
                    MacCheck::Mismatch => MacCheck::Mismatch,
                    MacCheck::Malformed => MacCheck::Malformed,
                    MacCheck::Absent | MacCheck::Unverifiable { .. } => own,
                }
            }
            _ => own,
        }
    }
}

/// One history row fed to [`ChainVerifier`] in `(rtype, id, version_id)` order.
#[derive(Debug, Clone, Copy)]
pub struct AuditRow<'a> {
    pub rtype: &'a str,
    pub id: &'a str,
    pub version_id: i64,
    pub last_updated: &'a str,
    pub op: &'a str,
    pub resource: Option<&'a str>,
    pub by: Envelope<'a>,
    pub prev_sha256: Option<&'a [u8]>,
    pub row_sha256: Option<&'a [u8]>,
    pub prev_sha3: Option<&'a [u8]>,
    pub row_sha3: Option<&'a [u8]>,
    pub row_mac: Option<&'a str>,
    pub countersign: Option<&'a str>,
}

/// Engine-agnostic hash-chain and MAC verifier (`M3.16`, `M3.16a`, `M3.16b`,
/// `M3.16d`, `M3.18`).
///
/// Feed rows for each resource in `(id, version_id)` order; the verifier
/// resets its running tip whenever `(rtype, id)` changes and appends any
/// [`crate::ChainBreak`] findings into the caller's vector.
pub struct ChainVerifier<'a> {
    keys: &'a KeyRing,
    cur_rtype: String,
    cur_id: String,
    prior_256: Option<Vec<u8>>,
    prior_3: Option<Vec<u8>>,
}

impl<'a> ChainVerifier<'a> {
    #[must_use]
    pub fn new(keys: &'a KeyRing) -> Self {
        Self {
            keys,
            cur_rtype: String::new(),
            cur_id: String::new(),
            prior_256: None,
            prior_3: None,
        }
    }

    /// Whether what the row stores, a digest or its tag, is over `pre`.
    fn written_over(&self, row: &AuditRow<'_>, pre: &[u8]) -> bool {
        let (a, b) = link(row.prev_sha256, row.prev_sha3, pre);
        row.row_sha256
            .is_some_and(|stored| digests_equal(stored, &a))
            || row.row_sha3.is_some_and(|stored| digests_equal(stored, &b))
            || self.keys.check(row.row_mac, row.prev_sha256, pre) == MacCheck::Ok
    }

    /// Verify one row and return its [`MacCheck`] verdict so callers can log
    /// non-finding warnings (`Unverifiable`, `Malformed`) with their own logger.
    pub fn check_row(
        &mut self,
        row: &AuditRow<'_>,
        breaks: &mut Vec<crate::ChainBreak>,
    ) -> MacCheck {
        if row.rtype != self.cur_rtype || row.id != self.cur_id {
            self.cur_rtype.clear();
            self.cur_rtype.push_str(row.rtype);
            self.cur_id.clear();
            self.cur_id.push_str(row.id);
            self.prior_256 = None;
            self.prior_3 = None;
        }

        let current = preimage(
            row.id,
            row.version_id,
            row.last_updated,
            row.op,
            row.resource,
            row.by,
        );
        let old = preimage_v1(
            row.id,
            row.version_id,
            row.last_updated,
            row.op,
            row.resource,
            row.by.actor,
        );
        let written_as_v1 = self.written_over(row, &old);
        let pre = if written_as_v1 { old } else { current.clone() };

        // Check the keyed tag even for tombstones and pre-hash rows, against
        // the row's stored `prev_sha256` (link mismatches are reported
        // independently below; tombstones have no surviving predecessor row
        // in the walk, so their stored `prev_sha256` is the only link they
        // were signed over).
        let mut verdict =
            self.keys
                .check_with_countersign(row.row_mac, row.countersign, row.prev_sha256, &pre);
        // A counter-signature made since covers the whole envelope.
        if written_as_v1 && verdict != MacCheck::Ok && row.countersign.is_some() {
            let resigned = self.keys.check_with_countersign(
                row.row_mac,
                row.countersign,
                row.prev_sha256,
                &current,
            );
            if resigned == MacCheck::Ok {
                verdict = resigned;
            }
        }
        if verdict == MacCheck::Mismatch {
            breaks.push(crate::ChainBreak::new(
                row.rtype,
                row.id,
                row.version_id,
                "hmac-sha256",
                "keyed tag does not match",
            ));
        }

        // An erasure tombstone (`M3.18` — `"X"` on PG/SQLite/MySQL/MariaDB,
        // `"P"` on MSSQL/Oracle) is a deliberate hole: its predecessors were
        // removed on purpose, so checking its `prev_*` link against the walk
        // tip would falsely flag every lawful erasure. Its own digests over
        // `(row.prev_*, pre)` MUST still be present and valid — otherwise
        // tampering with a tombstone or rewriting any row's `op` to `'X'`/`'P'`
        // would silently bypass hash verification.
        if matches!(row.op, "X" | "P") {
            let (want_256, want_3) = link(row.prev_sha256, row.prev_sha3, &pre);
            for (algorithm, stored, want) in [
                ("sha256", row.row_sha256, &want_256),
                ("sha3-256", row.row_sha3, &want_3),
            ] {
                match stored {
                    None => breaks.push(crate::ChainBreak::new(
                        row.rtype,
                        row.id,
                        row.version_id,
                        algorithm,
                        "erasure tombstone hash is missing",
                    )),
                    Some(stored) => {
                        if !digests_equal(stored, want) {
                            breaks.push(crate::ChainBreak::new(
                                row.rtype,
                                row.id,
                                row.version_id,
                                algorithm,
                                "erasure tombstone hash does not match",
                            ));
                        }
                    }
                }
            }
            self.prior_256 = row.row_sha256.map(<[u8]>::to_vec);
            self.prior_3 = row.row_sha3.map(<[u8]>::to_vec);
            return verdict;
        }

        // Rows predating the audit columns carry no digest at the start of a
        // chain. Once a chain has begun (`prior_*` is `Some`), or if only one
        // of the two algorithms is NULL, a missing digest IS a break —
        // otherwise an attacker could NULL out one or both hash columns to
        // bypass verification.
        if row.row_sha256.is_none()
            && row.row_sha3.is_none()
            && self.prior_256.is_none()
            && self.prior_3.is_none()
        {
            return verdict;
        }

        let (want_256, want_3) = link(self.prior_256.as_deref(), self.prior_3.as_deref(), &pre);

        for (algorithm, stored, want, stored_link, prior) in [
            (
                "sha256",
                row.row_sha256,
                &want_256,
                row.prev_sha256,
                &self.prior_256,
            ),
            (
                "sha3-256",
                row.row_sha3,
                &want_3,
                row.prev_sha3,
                &self.prior_3,
            ),
        ] {
            match stored {
                None => breaks.push(crate::ChainBreak::new(
                    row.rtype,
                    row.id,
                    row.version_id,
                    algorithm,
                    "row hash is missing",
                )),
                Some(stored) => {
                    let bad = !digests_equal(stored, want);
                    let unlinked = stored_link != prior.as_deref();
                    if bad || unlinked {
                        breaks.push(crate::ChainBreak::new(
                            row.rtype,
                            row.id,
                            row.version_id,
                            algorithm,
                            match (bad, unlinked) {
                                (true, true) => "row hash and link both differ",
                                (true, false) => "row contents differ from their hash",
                                _ => "link to the previous version differs",
                            },
                        ));
                    }
                }
            }
        }

        self.prior_256 = row.row_sha256.map(<[u8]>::to_vec);
        self.prior_3 = row.row_sha3.map(<[u8]>::to_vec);
        verdict
    }
}

/// Compare digests in constant time.
///
/// Verification compares attacker-influenced bytes against a computed MAC; a
/// short-circuiting `==` leaks how much of a forgery was right.
#[must_use]
pub fn digests_equal(a: &[u8], b: &[u8]) -> bool {
    use subtle::ConstantTimeEq as _;
    a.ct_eq(b).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_envelope_takes_every_column_from_the_audit() {
        let audit = crate::Audit {
            actor: "a".into(),
            actor_source: Some("s".into()),
            client: Some("c".into()),
            request_id: Some("r".into()),
            reason: Some("why".into()),
        };
        let by = Envelope::from(&audit);
        assert_eq!(
            (
                by.actor,
                by.actor_source,
                by.client,
                by.request_id,
                by.reason
            ),
            ("a", Some("s"), Some("c"), Some("r"), Some("why"))
        );
    }

    fn by(actor: &str) -> Envelope<'_> {
        Envelope {
            actor,
            ..Envelope::default()
        }
    }

    #[test]
    fn from_settings_absent_is_unkeyed_and_unusable_is_an_error() {
        use std::ffi::OsString;
        assert!(
            ChainKey::from_settings("K", None, "I", None)
                .unwrap()
                .is_none()
        );
        let key = Some(OsString::from("11".repeat(32)));
        let ok = ChainKey::from_settings("K", key.clone(), "I", None)
            .unwrap()
            .expect("key");
        assert_eq!(ok.id(), "k1");
        assert!(ChainKey::from_settings("K", Some("zz".into()), "I", None).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let bad = OsString::from_vec(vec![0x66, 0xff]);
            let e = ChainKey::from_settings("K", Some(bad.clone()), "I", None).unwrap_err();
            assert_eq!(e, "K is set but is not valid Unicode");
            let e = ChainKey::from_settings("K", key, "I", Some(bad)).unwrap_err();
            assert_eq!(e, "I is set but is not valid Unicode");
        }
    }

    #[test]
    fn the_two_algorithms_disagree_on_the_same_input() {
        let (a, b) = link(None, None, b"x");
        assert_ne!(a, b, "two families must not produce one digest");
        assert_eq!(a.len(), 32);
        assert_eq!(b.len(), 32);
    }

    #[test]
    fn a_changed_preimage_changes_both() {
        let (a1, b1) = link(
            None,
            None,
            &preimage("p", 1, "t", "C", Some("{}"), by("who")),
        );
        let (a2, b2) = link(
            None,
            None,
            &preimage("p", 1, "t", "C", Some("{}"), by("other")),
        );
        assert_ne!(a1, a2, "sha256 must notice the actor");
        assert_ne!(b1, b2, "sha3 must notice the actor");
    }

    #[test]
    fn a_changed_predecessor_changes_both() {
        let pre = preimage("p", 2, "t", "U", Some("{}"), by("who"));
        let (a1, b1) = link(Some(&[1u8; 32]), Some(&[1u8; 32]), &pre);
        let (a2, b2) = link(Some(&[2u8; 32]), Some(&[2u8; 32]), &pre);
        assert_ne!(a1, a2);
        assert_ne!(b1, b2);
    }

    /// The genesis link is explicit, not "no bytes": a first version must
    /// commit to *something* fixed, or an attacker could truncate a chain to
    /// one row and have it verify.
    #[test]
    fn genesis_is_thirty_two_zero_bytes() {
        assert_eq!(GENESIS.len(), 32);
        assert_eq!(
            link(None, None, b"x"),
            link(Some(&GENESIS), Some(&GENESIS), b"x")
        );
    }

    #[test]
    fn a_resign_refusal_says_what_was_found_and_what_would_help() {
        let refuse = |policy: ResignPolicy, found| policy.permit(&found).unwrap_err().to_string();
        let accept = ResignPolicy::AcceptUnsigned {
            absent: 5,
            unverifiable: 6,
        };
        let e = refuse(ResignPolicy::Strict, counts(1, 2, 0, 0));
        assert!(e.contains("1 row(s) without a tag, 2 signed by"), "{e}");
        assert!(e.contains("load the missing keys"), "{e}");
        let e = refuse(accept, counts(1, 2, 0, 0));
        assert!(e.contains("accepted 5 without a tag and 6 signed"), "{e}");
        // No advice to accept what no policy accepts.
        for (policy, found) in [
            (ResignPolicy::Strict, counts(0, 0, 3, 0)),
            (accept, counts(5, 6, 0, 4)),
        ] {
            let e = refuse(policy, found);
            assert!(e.ends_with("tags are never accepted"), "{e}");
        }
    }

    fn counts(absent: u64, unverifiable: u64, malformed: u64, mismatch: u64) -> MacCounts {
        MacCounts {
            verified: 3,
            absent,
            unverifiable,
            malformed,
            mismatch,
        }
    }

    #[test]
    fn strict_resigning_refuses_every_row_no_held_key_vouches_for() {
        assert_eq!(ResignPolicy::default(), ResignPolicy::Strict);
        assert_eq!(ResignPolicy::Strict.permit(&counts(0, 0, 0, 0)), Ok(()));
        for bad in [
            counts(1, 0, 0, 0),
            counts(0, 1, 0, 0),
            counts(0, 0, 1, 0),
            counts(0, 0, 0, 1),
        ] {
            let e = ResignPolicy::Strict.permit(&bad).expect_err("refused");
            assert_eq!(e.found, bad);
        }
    }

    #[test]
    fn accepting_unsigned_rows_needs_the_exact_counts() {
        let accept = |absent, unverifiable| ResignPolicy::AcceptUnsigned {
            absent,
            unverifiable,
        };
        assert_eq!(accept(2, 1).permit(&counts(2, 1, 0, 0)), Ok(()));
        // The first signing of a history that was never keyed.
        let unkeyed = MacCounts {
            absent: 5,
            ..MacCounts::default()
        };
        assert_eq!(accept(5, 0).permit(&unkeyed), Ok(()));
        // One more or one fewer than the operator saw is not what they saw.
        for (policy, found) in [
            (accept(2, 1), counts(3, 1, 0, 0)),
            (accept(2, 1), counts(1, 1, 0, 0)),
            (accept(2, 1), counts(2, 2, 0, 0)),
            (accept(2, 1), counts(2, 0, 0, 0)),
            (accept(1, 2), counts(2, 1, 0, 0)),
            // Never accepted, whatever the other counts say.
            (accept(2, 1), counts(2, 1, 1, 0)),
            (accept(2, 1), counts(2, 1, 0, 1)),
        ] {
            assert!(policy.permit(&found).is_err(), "{policy:?} {found:?}");
        }
        let e = accept(2, 1).permit(&counts(3, 1, 0, 0)).unwrap_err();
        let text = e.to_string();
        assert!(
            text.contains("3 row(s) without a tag") && text.contains("accepted 2 without"),
            "{text}"
        );
    }

    /// The attack `M3.16d` must stop: a forged row, its public digests
    /// recomputed and its tag cleared, breaks no chain. Only the count shows it.
    #[test]
    fn a_forged_row_with_its_tag_cleared_is_counted_and_refused() {
        let ring = KeyRing::new(vec![key()]);
        let resource = r#"{"resourceType":"Patient","id":"p"}"#;
        let pre = preimage("p", 1, "t", "C", Some(resource), by("who"));
        let (h256, h3) = link(None, None, &pre);
        let tag = mac(&key(), None, &pre);
        let verdicts = |tag: Option<&str>| {
            let (mut breaks, mut found) = (Vec::new(), MacCounts::default());
            let row = AuditRow {
                rtype: "Patient",
                id: "p",
                version_id: 1,
                last_updated: "t",
                op: "C",
                resource: Some(resource),
                by: by("who"),
                prev_sha256: None,
                row_sha256: Some(&h256),
                prev_sha3: None,
                row_sha3: Some(&h3),
                row_mac: tag,
                countersign: None,
            };
            found.record(&ChainVerifier::new(&ring).check_row(&row, &mut breaks));
            (breaks.len(), found)
        };
        let (breaks, found) = verdicts(Some(&tag));
        assert_eq!((breaks, found.verified), (0, 1));
        assert_eq!(ResignPolicy::Strict.permit(&found), Ok(()));

        let (breaks, found) = verdicts(None);
        assert_eq!((breaks, found.absent), (0, 1), "no break shows the forgery");
        assert!(ResignPolicy::Strict.permit(&found).is_err());

        for (tag, field) in [
            (
                "other:00",
                MacCounts {
                    unverifiable: 1,
                    ..Default::default()
                },
            ),
            (
                "no-colon",
                MacCounts {
                    malformed: 1,
                    ..Default::default()
                },
            ),
            (
                "kt:00",
                MacCounts {
                    mismatch: 1,
                    ..Default::default()
                },
            ),
        ] {
            assert_eq!(verdicts(Some(tag)).1, field, "{tag}");
        }
    }

    fn key() -> ChainKey {
        ChainKey::from_hex("kt", &"ab".repeat(32)).expect("test key")
    }

    /// The property the keyed layer exists for, stated directly: the
    /// unkeyed digests are reproducible by anyone holding the data, and the
    /// MAC is not.
    #[test]
    fn digests_are_reproducible_but_the_mac_is_not() {
        let pre = preimage("p", 1, "t", "C", Some("{}"), by("who"));

        // Anyone with the row can recompute the digests. That is by design:
        // it is what lets an outside auditor check the chain unaided.
        assert_eq!(link(None, None, &pre), link(None, None, &pre));

        // The tag needs the secret. Guessing the format does not help, and
        // neither does guessing a plausible key.
        let real = mac(&key(), None, &pre);
        let guess = ChainKey::from_hex("kt", &"00".repeat(32)).expect("guess key");
        assert_ne!(mac(&guess, None, &pre), real, "an all-zero key matched");
        assert!(real.starts_with("kt:"), "the tag names its key: {real}");
    }

    /// Three non-findings, each distinct from a mismatch. Reporting a
    /// key-distribution problem as tampering would burn an incident response.
    #[test]
    fn absent_unverifiable_and_malformed_are_not_findings() {
        let pre = preimage("p", 1, "t", "C", Some("{}"), by("who"));
        let ring = KeyRing::new(vec![key()]);
        assert_eq!(ring.check(None, None, &pre), MacCheck::Absent);
        assert_eq!(
            ring.check(Some("k9:abcd"), None, &pre),
            MacCheck::Unverifiable {
                key_id: "k9".into()
            }
        );
        assert_eq!(
            ring.check(Some("no-colon"), None, &pre),
            MacCheck::Malformed
        );
        assert_eq!(
            ring.check(Some(&mac(&key(), None, &pre)), None, &pre),
            MacCheck::Ok
        );
        assert_eq!(
            ring.check(Some("kt:00"), None, &pre),
            MacCheck::Mismatch,
            "a wrong tag under a key we hold is the one real finding"
        );
    }

    /// Rotation is additive: a retired key still verifies its own rows, so
    /// rotating does not invalidate history all at once.
    #[test]
    fn a_retired_key_still_verifies_its_rows() {
        let old = ChainKey::from_hex("k1", &"11".repeat(32)).expect("key");
        let new = ChainKey::from_hex("k2", &"22".repeat(32)).expect("key");
        let pre = preimage("p", 1, "t", "C", Some("{}"), by("who"));
        let signed_with_old = mac(&old, None, &pre);
        let ring = KeyRing::new(vec![new, old]);
        assert_eq!(ring.signing().map(ChainKey::id), Some("k2"), "newest signs");
        assert_eq!(ring.check(Some(&signed_with_old), None, &pre), MacCheck::Ok);
    }

    #[test]
    fn a_different_key_yields_a_different_digest() {
        let pre = preimage("p", 1, "t", "C", Some("{}"), by("who"));
        let other = ChainKey::from_hex("kt", &"cd".repeat(32)).expect("key");
        assert_ne!(mac(&key(), None, &pre), mac(&other, None, &pre));
    }

    #[test]
    fn short_and_malformed_keys_are_refused() {
        assert!(
            ChainKey::from_hex("k", &"ab".repeat(16)).is_err(),
            "16 bytes is too short"
        );
        assert!(ChainKey::from_hex("k", "not-hex").is_err());
        assert!(
            ChainKey::from_hex("", &"ab".repeat(32)).is_err(),
            "id is required"
        );
        assert!(ChainKey::from_hex("k", &"ab".repeat(32)).is_ok());
    }

    /// A secret that reaches a log has left the process.
    #[test]
    fn debug_never_renders_the_secret() {
        let rendered = format!("{:?}", key());
        assert!(!rendered.contains("abab"), "secret leaked: {rendered}");
        assert!(rendered.contains("redacted"));
        assert!(rendered.contains("kt"), "the id is safe and useful to show");
    }

    #[test]
    fn digest_comparison_is_available_and_correct() {
        assert!(digests_equal(&[1, 2, 3], &[1, 2, 3]));
        assert!(!digests_equal(&[1, 2, 3], &[1, 2, 4]));
        assert!(!digests_equal(&[1, 2, 3], &[1, 2]));
    }

    /// A key file the rest of the machine can read is not a key. Refusing
    /// is better than warning: a warning at startup is read once, and the
    /// file stays readable for the life of the deployment.
    #[test]
    #[cfg(unix)]
    fn a_group_readable_key_file_is_refused() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!("fhir-sqlite-keytest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("chain.key");
        let mut f = std::fs::File::create(&path).expect("create");
        f.write_all(&b"ab".repeat(32)).expect("write");
        drop(f);

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("chmod");
        let err = ChainKey::from_file("k", &path).expect_err("0640 must be refused");
        assert!(err.contains("group or other"), "unhelpful message: {err}");

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        let key = ChainKey::from_file("k", &path).expect("0600 is fine");
        assert_eq!(key.id(), "k");

        // Trailing newline is what every editor and `openssl rand ... >` adds.
        std::fs::write(&path, format!("{}\n", "ab".repeat(32))).expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        assert!(
            ChainKey::from_file("k", &path).is_ok(),
            "a trailing newline must not break a key file"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A key path that passes the permission check but cannot be read as
    /// text (here, a directory) is an error naming the path.
    #[test]
    #[cfg(unix)]
    fn an_unreadable_key_path_is_an_error() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("fhir-store-keydir-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        let err = ChainKey::from_file("k", &dir).expect_err("a directory is not a key");
        assert!(err.contains("fhir-store-keydir"), "names the path: {err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// An unset prefix is unkeyed: no signing key, no retired keys. A
    /// process-unique prefix keeps this independent of the real environment.
    #[test]
    fn an_unset_environment_is_unkeyed() {
        let prefix = format!("FHIR_STORE_TEST_UNSET_{}", std::process::id());
        assert!(
            ChainKey::from_env(&prefix)
                .expect("absent is fine")
                .is_none()
        );
        let ring = KeyRing::from_env(&prefix).expect("absent is fine");
        assert!(ring.signing().is_none());
    }

    /// Retired keys follow the signer in order, blank entries are ignored,
    /// and a malformed entry is refused rather than skipped.
    #[test]
    fn retired_keys_parse_and_refuse_malformed_entries() {
        let a = "aa".repeat(32);
        let b = "bb".repeat(32);
        let ring = KeyRing::push_retired(vec![key()], true, Some(&format!(" r1={a}, ,r2={b} ,")))
            .expect("well-formed");
        assert_eq!(ring.signing().map(ChainKey::id), Some("kt"));
        let ids: Vec<&str> = ring.keys.iter().map(ChainKey::id).collect();
        assert_eq!(ids, ["kt", "r1", "r2"]);

        assert!(
            KeyRing::push_retired(Vec::new(), false, None)
                .expect("none")
                .keys
                .is_empty()
        );

        let err = KeyRing::push_retired(Vec::new(), false, Some(&a)).expect_err("no id=");
        assert!(err.contains("not id=hex"), "{err}");
        assert!(
            !err.contains(&a),
            "malformed retired key error must never echo raw key material: {err}"
        );
        assert!(KeyRing::push_retired(Vec::new(), false, Some("r1=zz")).is_err());

        // F-162: a verify-only ring carrying retired keys must verify old rows
        // without promoting a retired key to active signer.
        let r1 = ChainKey::from_hex("r1", &a).expect("r1");
        let pre = preimage("p", 1, "t", "C", Some("{}"), by("who"));
        let old_tag = mac(&r1, None, &pre);
        let retired_only =
            KeyRing::push_retired(Vec::new(), false, Some(&format!("r1={a}"))).expect("retired");
        assert!(!retired_only.is_empty());
        assert!(retired_only.signing().is_none());
        assert_eq!(retired_only.check(Some(&old_tag), None, &pre), MacCheck::Ok);

        let dir = std::env::temp_dir().join(format!("fhir-store-f162-{}", std::process::id()));
        let key_path = dir.join("r1.key");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(&key_path, &a).expect("write retired key");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600))
                .expect("chmod");
        }
        let file_ring = KeyRing::from_files(None, &[("r1".to_string(), key_path)])
            .expect("from_files retired only");
        assert!(file_ring.signing().is_none());
        assert_eq!(file_ring.check(Some(&old_tag), None, &pre), MacCheck::Ok);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hex_decode_is_panic_free_on_non_ascii_and_rejects_colon_in_key_id() {
        assert_eq!(hex_decode("0a1Bff").unwrap(), vec![0x0a, 0x1b, 0xff]);
        assert!(hex_decode("abc").is_err());
        assert!(hex_decode("zz").is_err());
        // Even byte length (4 bytes) with a multi-byte UTF-8 char straddling index 2:
        // previously panicked with byte-index char-boundary error.
        assert!(hex_decode("aéa").is_err());
        assert!(ChainKey::from_hex("k1", &"aé".repeat(22)).is_err());
        assert!(
            ChainKey::from_hex("k:1", &"ab".repeat(32)).is_err(),
            "colon in key id would make tags unverifiable"
        );
    }

    #[test]
    fn generate_to_file_validates_id_before_creating_file() {
        let path = std::env::temp_dir().join(format!(
            "fhir-store-orphan-check-{}.key",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        assert!(ChainKey::generate_to_file("bad:id", &path).is_err());
        assert!(
            !path.exists(),
            "invalid key id must not leave an orphan key file on disk"
        );
    }

    #[test]
    fn check_with_countersign_verifies_retired_keys_and_catches_tampering() {
        let k1 = ChainKey::from_hex("k1", &"11".repeat(32)).unwrap();
        let k2 = ChainKey::from_hex("k2", &"22".repeat(32)).unwrap();
        let k3 = ChainKey::from_hex("k3", &"33".repeat(32)).unwrap();
        let pre = preimage("p", 1, "t", "C", Some("{}"), by("who"));
        let cs_k2 = mac(&k2, None, &pre);

        // Ring rotated twice (k1 -> k2 -> k3): k3 signs, k2 is retired, k1 is gone.
        let ring = KeyRing::new(vec![k3, k2]);
        let old_k1_tag = mac(&k1, None, &pre);

        // Counter-signature under retired k2 must verify even though k3 is signing().
        assert_eq!(
            ring.check_with_countersign(Some(&old_k1_tag), Some(&cs_k2), None, &pre),
            MacCheck::Ok
        );
        // A tampered counter-signature under a key we hold must report Mismatch, not fall back.
        assert_eq!(
            ring.check_with_countersign(None, Some("k2:0000"), None, &pre),
            MacCheck::Mismatch
        );
        assert_eq!(
            ring.check_with_countersign(Some(&old_k1_tag), Some("k2:0000"), None, &pre),
            MacCheck::Mismatch
        );
        // A mismatch on the row's own tag is NEVER masked by a valid counter-signature.
        assert_eq!(
            ring.check_with_countersign(Some("k2:0000"), Some(&cs_k2), None, &pre),
            MacCheck::Mismatch
        );
    }

    #[test]
    fn chain_verifier_catches_partial_and_mid_chain_null_hashes() {
        let ring = KeyRing::new(vec![key()]);
        let pre1 = preimage("p1", 1, "t1", "C", Some("{}"), by("who"));
        let (h1_256, h1_3) = link(None, None, &pre1);
        let mac1 = mac(&key(), None, &pre1);

        // Partial NULL (only sha3 NULLed out) must be flagged as a break.
        let mut verifier = ChainVerifier::new(&ring);
        let mut breaks = Vec::new();
        verifier.check_row(
            &AuditRow {
                rtype: "Patient",
                id: "p1",
                version_id: 1,
                last_updated: "t1",
                op: "C",
                resource: Some("{}"),
                by: by("who"),
                prev_sha256: None,
                row_sha256: Some(&h1_256),
                prev_sha3: None,
                row_sha3: None,
                row_mac: Some(&mac1),
                countersign: None,
            },
            &mut breaks,
        );
        assert_eq!(breaks.len(), 1);
        assert_eq!(breaks[0].algorithm, "sha3-256");

        // Mid-chain NULL (both hashes NULLed after a hashed row) must report both breaks.
        let mut verifier = ChainVerifier::new(&ring);
        let mut breaks = Vec::new();
        verifier.check_row(
            &AuditRow {
                rtype: "Patient",
                id: "p1",
                version_id: 1,
                last_updated: "t1",
                op: "C",
                resource: Some("{}"),
                by: by("who"),
                prev_sha256: None,
                row_sha256: Some(&h1_256),
                prev_sha3: None,
                row_sha3: Some(&h1_3),
                row_mac: Some(&mac1),
                countersign: None,
            },
            &mut breaks,
        );
        assert!(breaks.is_empty());
        verifier.check_row(
            &AuditRow {
                rtype: "Patient",
                id: "p1",
                version_id: 2,
                last_updated: "t2",
                op: "U",
                resource: Some("{}"),
                by: by("who"),
                prev_sha256: None,
                row_sha256: None,
                prev_sha3: None,
                row_sha3: None,
                row_mac: None,
                countersign: None,
            },
            &mut breaks,
        );
        assert_eq!(breaks.len(), 2);
    }

    /// A retired key that cannot be read is an error, not a silent omission.
    /// Dropping one turns its rows unverifiable, and an operator who did not
    /// intend that should hear about it at startup rather than from an audit.
    #[test]
    fn an_unreadable_retired_key_is_an_error() {
        let missing = std::path::PathBuf::from("/nonexistent/fhir-sqlite/retired.key");
        let err = KeyRing::from_files(None, &[("k1".to_string(), missing)])
            .expect_err("must not silently skip");
        assert!(err.contains("k1") || err.contains("retired.key"), "{err}");
    }

    /// Pins the exact bytes committed to. If this changes, every stored chain
    /// stops verifying — which is precisely why it should be hard to change
    /// by accident.
    #[test]
    fn preimage_format_is_stable() {
        assert_eq!(
            preimage_v1(
                "p1",
                3,
                "2026-01-01 00:00:00+00",
                "U",
                Some("{\"a\": 1}"),
                "clinician"
            ),
            b"p1|3|2026-01-01 00:00:00+00|U|{\"a\": 1}|clinician".to_vec()
        );
        assert_eq!(
            preimage_v1("p1", 1, "t", "D", None, "who"),
            b"p1|1|t|D||who".to_vec()
        );
        let mut want = b"\0fhir-history-2".to_vec();
        for field in [
            Some("p1"),
            Some("1"),
            Some("t"),
            Some("D"),
            None,
            Some("who"),
            None,
            None,
            Some("r|1"),
            None,
        ] {
            match field {
                None => want.push(0),
                Some(f) => {
                    want.push(1);
                    want.extend_from_slice(&(f.len() as u64).to_be_bytes());
                    want.extend_from_slice(f.as_bytes());
                }
            }
        }
        let envelope = Envelope {
            actor: "who",
            actor_source: Some(""),
            request_id: Some("r|1"),
            ..Envelope::default()
        };
        assert_eq!(preimage("p1", 1, "t", "D", None, envelope), want);
    }

    /// Every audit column of a row is covered, and a row written in version 1
    /// still verifies.
    #[test]
    fn a_change_to_any_audit_column_breaks_the_row() {
        let ring = KeyRing::new(vec![
            ChainKey::from_hex("k1", &"11".repeat(32)).expect("key"),
        ]);
        let written = Envelope {
            actor: "who",
            actor_source: Some("cli"),
            client: Some("10.0.0.1"),
            request_id: Some("r1"),
            reason: Some("asked"),
        };
        let pre = preimage("p", 1, "t", "C", Some("{}"), written);
        let (h256, h3) = link(None, None, &pre);
        let tag = mac(ring.signing().expect("key"), None, &pre);
        let row = AuditRow {
            rtype: "Patient",
            id: "p",
            version_id: 1,
            last_updated: "t",
            op: "C",
            resource: Some("{}"),
            by: written,
            prev_sha256: None,
            row_sha256: Some(&h256),
            prev_sha3: None,
            row_sha3: Some(&h3),
            row_mac: Some(&tag),
            countersign: None,
        };
        let breaks_of = |row: &AuditRow<'_>| {
            let mut breaks = Vec::new();
            ChainVerifier::new(&ring).check_row(row, &mut breaks);
            breaks
        };
        assert!(breaks_of(&row).is_empty());
        for by in [
            Envelope {
                actor: "x",
                ..written
            },
            Envelope {
                actor_source: Some("x"),
                ..written
            },
            Envelope {
                client: Some("x"),
                ..written
            },
            Envelope {
                request_id: Some("x"),
                ..written
            },
            Envelope {
                reason: Some("x"),
                ..written
            },
            Envelope {
                reason: None,
                ..written
            },
        ] {
            assert!(!breaks_of(&AuditRow { by, ..row }).is_empty(), "{by:?}");
        }

        let old = preimage_v1("p", 1, "t", "C", Some("{}"), "who");
        let (h256, h3) = link(None, None, &old);
        let tag = mac(ring.signing().expect("key"), None, &old);
        let row = AuditRow {
            row_sha256: Some(&h256),
            row_sha3: Some(&h3),
            row_mac: Some(&tag),
            ..row
        };
        assert!(breaks_of(&row).is_empty());
        // Once counter-signed over every column, an old row is covered too.
        let countersign = mac(ring.signing().expect("key"), None, &pre);
        let resigned = AuditRow {
            row_mac: None,
            countersign: Some(&countersign),
            ..row
        };
        assert!(breaks_of(&resigned).is_empty());
        let changed = Envelope {
            reason: Some("x"),
            ..written
        };
        assert!(
            !breaks_of(&AuditRow {
                by: changed,
                ..resigned
            })
            .is_empty()
        );
    }

    #[test]
    fn erasure_tombstones_still_verify_their_own_digests() {
        let ring = KeyRing::new(vec![]);
        let prev256 = [0xaa_u8; 32];
        let prev3 = [0xbb_u8; 32];
        let pre = preimage("p1", 5, "t5", "X", None, by("dpo"));
        let (h256, h3) = link(Some(&prev256), Some(&prev3), &pre);

        // Lawful erasure tombstone: its `prev_*` points to an erased row not
        // in the walk, so link continuity is skipped, while its own digests pass.
        let mut verifier = ChainVerifier::new(&ring);
        let mut breaks = Vec::new();
        verifier.check_row(
            &AuditRow {
                rtype: "Patient",
                id: "p1",
                version_id: 5,
                last_updated: "t5",
                op: "X",
                resource: None,
                by: by("dpo"),
                prev_sha256: Some(&prev256),
                row_sha256: Some(&h256),
                prev_sha3: Some(&prev3),
                row_sha3: Some(&h3),
                row_mac: None,
                countersign: None,
            },
            &mut breaks,
        );
        assert!(breaks.is_empty(), "valid tombstone must pass: {breaks:?}");

        // Tampering with the tombstone's actor must break BOTH sha256 and sha3-256.
        let mut verifier = ChainVerifier::new(&ring);
        let mut breaks = Vec::new();
        verifier.check_row(
            &AuditRow {
                rtype: "Patient",
                id: "p1",
                version_id: 5,
                last_updated: "t5",
                op: "X",
                resource: None,
                by: by("attacker"),
                prev_sha256: Some(&prev256),
                row_sha256: Some(&h256),
                prev_sha3: Some(&prev3),
                row_sha3: Some(&h3),
                row_mac: None,
                countersign: None,
            },
            &mut breaks,
        );
        assert_eq!(breaks.len(), 2, "tampered tombstone must break both hashes");

        // NULLing a tombstone's row digests must also be flagged.
        let mut verifier = ChainVerifier::new(&ring);
        let mut breaks = Vec::new();
        verifier.check_row(
            &AuditRow {
                rtype: "Patient",
                id: "p1",
                version_id: 0,
                last_updated: "t5",
                op: "P",
                resource: None,
                by: by("dpo"),
                prev_sha256: None,
                row_sha256: None,
                prev_sha3: None,
                row_sha3: None,
                row_mac: None,
                countersign: None,
            },
            &mut breaks,
        );
        assert_eq!(breaks.len(), 2, "NULL tombstone digests must be flagged");
    }

    #[test]
    fn chain_verifier_reports_mac_mismatch_legacy_rows_and_link_or_content_breaks() {
        let key = ChainKey::from_hex("k1", &"11".repeat(32)).unwrap();
        let ring = KeyRing::new(vec![key.clone()]);

        // 1. Pre-hash legacy row at chain start passes cleanly; MAC mismatch is flagged.
        let mut verifier = ChainVerifier::new(&ring);
        let mut breaks = Vec::new();
        let v = verifier.check_row(
            &AuditRow {
                rtype: "Patient",
                id: "legacy",
                version_id: 1,
                last_updated: "t1",
                op: "C",
                resource: Some("{}"),
                by: by("a"),
                prev_sha256: None,
                row_sha256: None,
                prev_sha3: None,
                row_sha3: None,
                row_mac: Some("k1:00"),
                countersign: None,
            },
            &mut breaks,
        );
        assert_eq!(v, MacCheck::Mismatch);
        assert_eq!(breaks.len(), 1);
        assert_eq!(breaks[0].algorithm, "hmac-sha256");

        // 2. Normal row: content-only mismatch, link-only mismatch, and both.
        let pre1 = preimage("p1", 1, "t1", "C", Some("{}"), by("a"));
        let (h1_256, h1_3) = link(None, None, &pre1);
        let pre2 = preimage("p1", 2, "t2", "U", Some(r#"{"a":1}"#), by("a"));
        let (h2_256, h2_3) = link(Some(&h1_256), Some(&h1_3), &pre2);

        // 2a. Both hash and prev link differ.
        let mut verifier = ChainVerifier::new(&ring);
        let mut breaks = Vec::new();
        verifier.check_row(
            &AuditRow {
                rtype: "Patient",
                id: "p1",
                version_id: 1,
                last_updated: "t1",
                op: "C",
                resource: Some("{}"),
                by: by("a"),
                prev_sha256: None,
                row_sha256: Some(&h1_256),
                prev_sha3: None,
                row_sha3: Some(&h1_3),
                row_mac: None,
                countersign: None,
            },
            &mut breaks,
        );
        assert!(breaks.is_empty());
        let bogus_prev = [0xAAu8; 32];
        let bogus_hash = [0xBBu8; 32];
        verifier.check_row(
            &AuditRow {
                rtype: "Patient",
                id: "p1",
                version_id: 2,
                last_updated: "t2",
                op: "U",
                resource: Some(r#"{"a":1}"#),
                by: by("a"),
                prev_sha256: Some(&bogus_prev),
                row_sha256: Some(&bogus_hash),
                prev_sha3: Some(&bogus_prev),
                row_sha3: Some(&bogus_hash),
                row_mac: None,
                countersign: None,
            },
            &mut breaks,
        );
        assert_eq!(breaks.len(), 2);
        assert!(breaks[0].detail.contains("both"));

        // 2b. Content differs while prev link matches.
        let mut verifier = ChainVerifier::new(&ring);
        let mut breaks = Vec::new();
        verifier.check_row(
            &AuditRow {
                rtype: "Patient",
                id: "p1",
                version_id: 1,
                last_updated: "t1",
                op: "C",
                resource: Some("{}"),
                by: by("a"),
                prev_sha256: None,
                row_sha256: Some(&h1_256),
                prev_sha3: None,
                row_sha3: Some(&h1_3),
                row_mac: None,
                countersign: None,
            },
            &mut breaks,
        );
        verifier.check_row(
            &AuditRow {
                rtype: "Patient",
                id: "p1",
                version_id: 2,
                last_updated: "t2",
                op: "U",
                resource: Some(r#"{"a":2}"#),
                by: by("a"),
                prev_sha256: Some(&h1_256),
                row_sha256: Some(&h2_256),
                prev_sha3: Some(&h1_3),
                row_sha3: Some(&h2_3),
                row_mac: None,
                countersign: None,
            },
            &mut breaks,
        );
        assert_eq!(breaks.len(), 2);
        assert!(breaks[0].detail.contains("contents"));

        // 2c. Link differs while row hash matches.
        let mut verifier = ChainVerifier::new(&ring);
        let mut breaks = Vec::new();
        verifier.check_row(
            &AuditRow {
                rtype: "Patient",
                id: "p1",
                version_id: 1,
                last_updated: "t1",
                op: "C",
                resource: Some("{}"),
                by: by("a"),
                prev_sha256: None,
                row_sha256: Some(&h1_256),
                prev_sha3: None,
                row_sha3: Some(&h1_3),
                row_mac: None,
                countersign: None,
            },
            &mut breaks,
        );
        verifier.check_row(
            &AuditRow {
                rtype: "Patient",
                id: "p1",
                version_id: 2,
                last_updated: "t2",
                op: "U",
                resource: Some(r#"{"a":1}"#),
                by: by("a"),
                prev_sha256: Some(&bogus_prev),
                row_sha256: Some(&h2_256),
                prev_sha3: Some(&bogus_prev),
                row_sha3: Some(&h2_3),
                row_mac: None,
                countersign: None,
            },
            &mut breaks,
        );
        assert_eq!(breaks.len(), 2);
        assert!(breaks[0].detail.contains("previous"));

        // 3. Countersign fallback edges: malformed countersign and unknown-key countersign.
        assert_eq!(
            ring.check_with_countersign(None, Some("malformed-no-colon"), None, &pre1),
            MacCheck::Malformed
        );
        assert_eq!(
            ring.check_with_countersign(None, Some("unknown-key:abcd"), None, &pre1),
            MacCheck::Absent
        );
    }
}
