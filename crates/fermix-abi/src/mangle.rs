//! Deterministic symbol mangler (`fermix_v1__<module>__<name>__<hash>`) supporting
//! multi-version coexistence in the same process.

use std::fmt;

/// Semantic ABI version for a module or symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AbiVersion {
    pub major: u16,
    pub minor: u16,
}

impl AbiVersion {
    pub const V1_0: Self = Self { major: 1, minor: 0 };
    pub const V1_1: Self = Self { major: 1, minor: 1 };
    pub const V2_0: Self = Self { major: 2, minor: 0 };

    pub const fn new(major: u16, minor: u16) -> Self {
        Self { major, minor }
    }
}

impl fmt::Display for AbiVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// Kind of symbol being mangled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymbolKind {
    Function,
    ValueWitnessTable,
    ResilientFieldGetter,
    ResilientFieldSetter,
    ResilientInit,
    ResilientCopy,
    ResilientAssign,
    ResilientDestroy,
    ResilientInitWithTake,
    ResilientAssignWithTake,
    StaticData,
}

impl SymbolKind {
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Function => "fn",
            Self::ValueWitnessTable => "vwt",
            Self::ResilientFieldGetter => "get",
            Self::ResilientFieldSetter => "set",
            Self::ResilientInit => "init",
            Self::ResilientCopy => "copy",
            Self::ResilientAssign => "assign",
            Self::ResilientDestroy => "destroy",
            Self::ResilientInitWithTake => "init_take",
            Self::ResilientAssignWithTake => "assign_take",
            Self::StaticData => "data",
        }
    }
}

/// Input key uniquely identifying an exported or internal ABI symbol.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SymbolKey {
    /// Module path segments (e.g. `["std", "collections"]` or `["bank"]`).
    pub module_path: Vec<String>,
    /// Unqualified symbol name (e.g. `"Account_deposit"`).
    pub name: String,
    /// ABI compatibility version.
    ///
    /// Note: For backward-compatible resilient library evolution (v1.0 -> v1.1),
    /// callers set `abi_epoch` to the major ABI version (e.g. `1`) while
    /// coexisting incompatible versions (v1.x vs v2.x) get distinct epochs and
    /// therefore distinct hashes in the same process.
    pub abi_version: AbiVersion,
    /// If `true`, both `major` and `minor` are hashed (strict exact-version coexistence,
    /// e.g. loading v1.0 and v1.1 side by side in the same process).
    /// If `false`, only `major` is hashed (stable ABI evolution across minor releases v1.0 -> v1.1).
    pub pin_minor_version: bool,
    /// Canonical type/signature fingerprint (e.g. `"(i64,i64)->i64"`).
    pub signature: String,
    /// Kind of ABI entity.
    pub kind: SymbolKind,
}

impl SymbolKey {
    /// Creates a symbol key using major-epoch ABI compatibility (v1.0 and v1.1 share symbols,
    /// while v2.0 gets a distinct hash for multi-version coexistence).
    pub fn stable_v1(
        module_path: impl IntoIterator<Item = impl Into<String>>,
        name: impl Into<String>,
        signature: impl Into<String>,
        kind: SymbolKind,
    ) -> Self {
        Self {
            module_path: module_path.into_iter().map(Into::into).collect(),
            name: name.into(),
            abi_version: AbiVersion::V1_0,
            pin_minor_version: false,
            signature: signature.into(),
            kind,
        }
    }

    /// Creates a symbol key pinned to an exact `(major, minor)` version so multiple
    /// versions of the same module can coexist in the same process simultaneously.
    pub fn exact_version(
        module_path: impl IntoIterator<Item = impl Into<String>>,
        name: impl Into<String>,
        abi_version: AbiVersion,
        signature: impl Into<String>,
        kind: SymbolKind,
    ) -> Self {
        Self {
            module_path: module_path.into_iter().map(Into::into).collect(),
            name: name.into(),
            abi_version,
            pin_minor_version: true,
            signature: signature.into(),
            kind,
        }
    }
}

/// Sanitizes an arbitrary identifier segment into a valid C/ELF identifier fragment
/// without introducing double underscores (`__`), which are reserved as field delimiters.
fn sanitize_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_underscore = false;
    for ch in input.chars() {
        let mapped = if ch.is_ascii_alphanumeric() {
            prev_underscore = false;
            ch
        } else {
            if prev_underscore {
                continue;
            }
            prev_underscore = true;
            '_'
        };
        out.push(mapped);
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "anon".to_string()
    } else if trimmed.as_bytes()[0].is_ascii_digit() {
        format!("n{trimmed}")
    } else {
        trimmed.to_string()
    }
}

/// Mangles a `SymbolKey` into the canonical Fermix v1 ABI format:
///
/// `fermix_v1__<module>__<name>__<hash>`
///
/// where `<hash>` is a deterministic 16-character lowercase hex digest derived
/// via SHA-256 over the full canonical module path, name, ABI version policy,
/// symbol kind, and signature fingerprint.
pub fn mangle_symbol(key: &SymbolKey) -> String {
    let module_joined = if key.module_path.is_empty() {
        "root".to_string()
    } else {
        key.module_path
            .iter()
            .map(|seg| sanitize_component(seg))
            .collect::<Vec<_>>()
            .join("_")
    };
    let name_part = sanitize_component(&key.name);

    let version_discriminant = if key.pin_minor_version {
        format!("exact:{}.{}", key.abi_version.major, key.abi_version.minor)
    } else {
        format!("epoch:{}", key.abi_version.major)
    };

    let canonical_payload = format!(
        "fermix_abi_v1|mod={}|name={}|ver={}|kind={}|sig={}",
        key.module_path.join("::"),
        key.name,
        version_discriminant,
        key.kind.tag(),
        key.signature
    );
    let hash = sha256_hex_16(canonical_payload.as_bytes());

    format!("fermix_v1__{module_joined}__{name_part}__{hash}")
}

/// Parsed components of a mangled `fermix_v1__<module>__<name>__<hash>` symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSymbol<'a> {
    pub module: &'a str,
    pub name: &'a str,
    pub hash: &'a str,
}

/// Parses and validates a mangled symbol matching `fermix_v1__<module>__<name>__<hash>`.
pub fn parse_mangled_symbol(symbol: &str) -> Option<ParsedSymbol<'_>> {
    let rest = symbol.strip_prefix("fermix_v1__")?;
    let mut parts = rest.split("__");
    let module = parts.next()?;
    let name = parts.next()?;
    let hash = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if module.is_empty() || name.is_empty() || hash.len() != 16 {
        return None;
    }
    if !hash
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    Some(ParsedSymbol { module, name, hash })
}

/// Pure-Rust zero-dependency SHA-256 returning the full 64 lowercase hex characters (256 bits).
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = sha256(data);
    let mut out = String::with_capacity(64);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &byte in &digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Pure-Rust zero-dependency SHA-256 returning the first 16 lowercase hex characters (64 bits).
pub fn sha256_hex_16(data: &[u8]) -> String {
    let digest = sha256(data);
    let mut out = String::with_capacity(16);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &byte in &digest[..8] {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Standard FIPS 180-4 SHA-256 implementation (zero external dependencies).
fn sha256(input: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(input.len() + 72);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}
