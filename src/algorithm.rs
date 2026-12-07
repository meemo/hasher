//! The algorithm registry.
//!
//! An [`Algorithm`] is a named recipe for building a [`HashFunction`]. The
//! built-in table below covers fixed-output digests, extendable-output
//! functions (XOFs) and checksums; [`Algorithm::custom`] lets library users
//! add anything else that can consume bytes and produce bytes.
//!
//! Adding a built-in algorithm is one line in [`BUILTIN`].

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use digest::typenum::Unsigned;
use digest::{ExtendableOutputReset, FixedOutputReset, OutputSizeUser, Update};

use crate::Error;

/// Longest output that can be requested from an XOF, in bytes.
pub const MAX_XOF_OUTPUT: usize = 8192;

/// Longest algorithm name. Names double as database column names, and
/// PostgreSQL truncates identifiers longer than 63 bytes.
pub const MAX_NAME_LEN: usize = 63;

/// A streaming hash function: feed it bytes, then take the result.
///
/// This is the only thing an algorithm has to provide, so anything from a
/// CRC to an XOF fits behind it.
pub trait HashFunction: Send {
    /// Feed more input.
    fn update(&mut self, data: &[u8]);

    /// Return the hash of everything fed so far and reset to the initial
    /// state, ready for the next input.
    fn finalize_reset(&mut self) -> Vec<u8>;
}

/// Broad class of an algorithm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Fixed-output hash function designed as a cryptographic digest. Several
    /// of these (MD5, SHA-1, ...) are broken and only useful for
    /// compatibility.
    Digest,
    /// Extendable-output function: the output length is a parameter.
    Xof,
    /// Checksum or fast non-cryptographic hash. Detects accidental
    /// corruption only.
    Checksum,
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Kind::Digest => "digest",
            Kind::Xof => "xof",
            Kind::Checksum => "checksum",
        })
    }
}

type CustomFactory = Arc<dyn Fn() -> Box<dyn HashFunction> + Send + Sync>;

#[derive(Clone)]
enum Factory {
    /// Built-in constructor; the argument is the output length in bytes
    /// (ignored by fixed-output algorithms).
    Builtin(fn(usize) -> Box<dyn HashFunction>),
    Custom(CustomFactory),
}

/// A hash algorithm: a name, an output length and a way to build the hasher.
///
/// Two algorithms are equal when their names are equal.
#[derive(Clone)]
pub struct Algorithm {
    name: Cow<'static, str>,
    output_len: usize,
    kind: Kind,
    factory: Factory,
}

impl Algorithm {
    /// Look up a built-in algorithm by name.
    ///
    /// Names are lowercase identifiers such as `sha256` or `blake2b512`. An
    /// XOF takes an optional output length in bits as a suffix:
    /// `shake256_1024` is SHAKE256 with 1024 bits of output, while plain
    /// `shake256` uses the default length shown by [`Algorithm::builtin`].
    pub fn parse(name: &str) -> Result<Self, Error> {
        if let Some(entry) = BUILTIN.iter().find(|e| e.name == name) {
            return Ok(entry.algorithm(entry.output_len));
        }

        // `<xof>_<bits>`
        if let Some((base, bits)) = name.rsplit_once('_') {
            let entry = BUILTIN
                .iter()
                .find(|e| e.name == base && e.kind == Kind::Xof);
            // Reject signs, leading zeros and the like so that every
            // algorithm has exactly one spelling.
            let canonical = bits.parse::<usize>().ok().filter(|b| b.to_string() == bits);
            if let (Some(entry), Some(bits)) = (entry, canonical) {
                if bits == 0 || bits % 8 != 0 || bits / 8 > MAX_XOF_OUTPUT {
                    return Err(Error::InvalidAlgorithm(format!(
                        "{name}: output length must be a multiple of 8 between 8 and {} bits",
                        MAX_XOF_OUTPUT * 8
                    )));
                }
                return Ok(entry.algorithm(bits / 8));
            }
        }

        Err(Error::UnknownAlgorithm(name.to_string()))
    }

    /// Define an algorithm that is not built in.
    ///
    /// `name` must be a lowercase identifier (`[a-z][a-z0-9_]*`, at most
    /// [`MAX_NAME_LEN`] bytes) because names are used as JSON keys and
    /// database column names. `output_len` is the length in bytes of what
    /// `factory`'s hashers return.
    pub fn custom<F>(name: &str, output_len: usize, kind: Kind, factory: F) -> Result<Self, Error>
    where
        F: Fn() -> Box<dyn HashFunction> + Send + Sync + 'static,
    {
        if !is_valid_name(name) {
            return Err(Error::InvalidAlgorithm(format!(
                "{name:?}: names must match [a-z][a-z0-9_]* and be at most {MAX_NAME_LEN} bytes"
            )));
        }
        Ok(Self {
            name: Cow::Owned(name.to_string()),
            output_len,
            kind,
            factory: Factory::Custom(Arc::new(factory)),
        })
    }

    /// Every built-in algorithm, XOFs at their default output length.
    pub fn builtin() -> impl Iterator<Item = Algorithm> {
        BUILTIN.iter().map(|e| e.algorithm(e.output_len))
    }

    /// The set used when nothing else is configured: CRC32, MD5, SHA-1 and
    /// SHA-256.
    pub fn defaults() -> Vec<Algorithm> {
        ["crc32", "md5", "sha1", "sha256"]
            .iter()
            .map(|n| Algorithm::parse(n).expect("default algorithms are built in"))
            .collect()
    }

    /// Canonical name, e.g. `sha256` or `shake256_1024`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Output length in bytes.
    pub fn output_len(&self) -> usize {
        self.output_len
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// Build a fresh hasher for this algorithm.
    pub fn hasher(&self) -> Box<dyn HashFunction> {
        match &self.factory {
            Factory::Builtin(make) => make(self.output_len),
            Factory::Custom(make) => make(),
        }
    }
}

/// Whether `name` is acceptable as an algorithm name.
pub fn is_valid_name(name: &str) -> bool {
    let mut chars = name.bytes();
    name.len() <= MAX_NAME_LEN
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

impl PartialEq for Algorithm {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl Eq for Algorithm {}

impl std::hash::Hash for Algorithm {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}

impl fmt::Display for Algorithm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

impl fmt::Debug for Algorithm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Algorithm({})", self.name)
    }
}

impl FromStr for Algorithm {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        Algorithm::parse(s)
    }
}

// ─── Adapters ───────────────────────────────────────────────────────────────

/// Any RustCrypto fixed-output digest.
struct Fixed<D>(D);

impl<D: Update + FixedOutputReset + Send> HashFunction for Fixed<D> {
    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    fn finalize_reset(&mut self) -> Vec<u8> {
        self.0.finalize_fixed_reset().to_vec()
    }
}

/// Any RustCrypto XOF, read out to a chosen length.
struct Xof<X> {
    inner: X,
    output_len: usize,
}

impl<X: Update + ExtendableOutputReset + Send> HashFunction for Xof<X> {
    fn update(&mut self, data: &[u8]) {
        self.inner.update(data);
    }

    fn finalize_reset(&mut self) -> Vec<u8> {
        let mut out = vec![0u8; self.output_len];
        self.inner.finalize_xof_reset_into(&mut out);
        out
    }
}

/// CRC32 (IEEE), most significant byte first like every other checksum here.
/// Releases before 0.9 emitted it least significant byte first.
struct Crc32(crc32fast::Hasher);

impl HashFunction for Crc32 {
    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    fn finalize_reset(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.0)
            .finalize()
            .to_be_bytes()
            .to_vec()
    }
}

struct Adler32(adler2::Adler32);

impl HashFunction for Adler32 {
    fn update(&mut self, data: &[u8]) {
        self.0.write_slice(data);
    }

    fn finalize_reset(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.0)
            .checksum()
            .to_be_bytes()
            .to_vec()
    }
}

static CRC32C: crc::Crc<u32> = crc::Crc::<u32>::new(&crc::CRC_32_ISCSI);
static CRC64_XZ: crc::Crc<u64> = crc::Crc::<u64>::new(&crc::CRC_64_XZ);
static CRC64_ECMA: crc::Crc<u64> = crc::Crc::<u64>::new(&crc::CRC_64_ECMA_182);

/// A CRC from the `crc` crate's catalogue.
macro_rules! catalogue_crc {
    ($adapter:ident, $width:ty) => {
        struct $adapter {
            crc: &'static crc::Crc<$width>,
            digest: crc::Digest<'static, $width>,
        }

        impl $adapter {
            fn new(crc: &'static crc::Crc<$width>) -> Self {
                Self {
                    crc,
                    digest: crc.digest(),
                }
            }
        }

        impl HashFunction for $adapter {
            fn update(&mut self, data: &[u8]) {
                self.digest.update(data);
            }

            fn finalize_reset(&mut self) -> Vec<u8> {
                let done = std::mem::replace(&mut self.digest, self.crc.digest());
                done.finalize().to_be_bytes().to_vec()
            }
        }
    };
}

catalogue_crc!(CatalogueCrc32, u32);
catalogue_crc!(CatalogueCrc64, u64);

struct Xxh32(xxhash_rust::xxh32::Xxh32);

impl HashFunction for Xxh32 {
    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    fn finalize_reset(&mut self) -> Vec<u8> {
        let value = self.0.digest();
        self.0.reset(0);
        value.to_be_bytes().to_vec()
    }
}

struct Xxh64(xxhash_rust::xxh64::Xxh64);

impl HashFunction for Xxh64 {
    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    fn finalize_reset(&mut self) -> Vec<u8> {
        let value = self.0.digest();
        self.0.reset(0);
        value.to_be_bytes().to_vec()
    }
}

/// XXH3, in its 64-bit or 128-bit flavour.
struct Xxh3 {
    state: Box<xxhash_rust::xxh3::Xxh3>,
    wide: bool,
}

impl Xxh3 {
    fn new(wide: bool) -> Self {
        Self {
            state: Box::new(xxhash_rust::xxh3::Xxh3::new()),
            wide,
        }
    }
}

impl HashFunction for Xxh3 {
    fn update(&mut self, data: &[u8]) {
        self.state.update(data);
    }

    fn finalize_reset(&mut self) -> Vec<u8> {
        let out = if self.wide {
            self.state.digest128().to_be_bytes().to_vec()
        } else {
            self.state.digest().to_be_bytes().to_vec()
        };
        self.state.reset();
        out
    }
}

// ─── Built-in table ─────────────────────────────────────────────────────────

struct Builtin {
    name: &'static str,
    kind: Kind,
    /// Output length in bytes; for an XOF, the default.
    output_len: usize,
    make: fn(usize) -> Box<dyn HashFunction>,
}

impl Builtin {
    fn algorithm(&self, output_len: usize) -> Algorithm {
        let name = if output_len == self.output_len {
            Cow::Borrowed(self.name)
        } else {
            Cow::Owned(format!("{}_{}", self.name, output_len * 8))
        };
        Algorithm {
            name,
            output_len,
            kind: self.kind,
            factory: Factory::Builtin(self.make),
        }
    }
}

/// A RustCrypto fixed-output digest; the length comes from the type.
macro_rules! fixed {
    ($name:literal, $ty:ty) => {
        Builtin {
            name: $name,
            kind: Kind::Digest,
            output_len: <<$ty as OutputSizeUser>::OutputSize as Unsigned>::USIZE,
            make: |_| Box::new(Fixed(<$ty>::default())),
        }
    };
}

/// A RustCrypto XOF with its default output length in bytes.
macro_rules! xof {
    ($name:literal, $ty:ty, $default_len:literal) => {
        Builtin {
            name: $name,
            kind: Kind::Xof,
            output_len: $default_len,
            make: |output_len| {
                Box::new(Xof {
                    inner: <$ty>::default(),
                    output_len,
                })
            },
        }
    };
}

/// A checksum with a hand-written adapter.
macro_rules! checksum {
    ($name:literal, $len:literal, $make:expr) => {
        Builtin {
            name: $name,
            kind: Kind::Checksum,
            output_len: $len,
            make: |_| Box::new($make),
        }
    };
}

#[rustfmt::skip]
static BUILTIN: &[Builtin] = &[
    // Checksums and fast non-cryptographic hashes
    checksum!("crc32", 4, Crc32(crc32fast::Hasher::new())),
    checksum!("crc32c", 4, CatalogueCrc32::new(&CRC32C)),
    checksum!("crc64", 8, CatalogueCrc64::new(&CRC64_XZ)),
    checksum!("crc64_ecma", 8, CatalogueCrc64::new(&CRC64_ECMA)),
    checksum!("adler32", 4, Adler32(adler2::Adler32::new())),
    checksum!("xxh32", 4, Xxh32(xxhash_rust::xxh32::Xxh32::new(0))),
    checksum!("xxh64", 8, Xxh64(xxhash_rust::xxh64::Xxh64::new(0))),
    checksum!("xxh3_64", 8, Xxh3::new(false)),
    checksum!("xxh3_128", 16, Xxh3::new(true)),

    // MD family
    fixed!("md2", md2::Md2),
    fixed!("md4", md4::Md4),
    fixed!("md5", md5::Md5),

    // SHA-1, SHA-2
    fixed!("sha1", sha1::Sha1),
    fixed!("sha224", sha2::Sha224),
    fixed!("sha256", sha2::Sha256),
    fixed!("sha384", sha2::Sha384),
    fixed!("sha512", sha2::Sha512),
    fixed!("sha512_224", sha2::Sha512_224),
    fixed!("sha512_256", sha2::Sha512_256),

    // SHA-3 and Keccak
    fixed!("sha3_224", sha3::Sha3_224),
    fixed!("sha3_256", sha3::Sha3_256),
    fixed!("sha3_384", sha3::Sha3_384),
    fixed!("sha3_512", sha3::Sha3_512),
    fixed!("keccak224", sha3::Keccak224),
    fixed!("keccak256", sha3::Keccak256),
    fixed!("keccak384", sha3::Keccak384),
    fixed!("keccak512", sha3::Keccak512),

    // BLAKE2
    fixed!("blake2s256", blake2::Blake2s256),
    fixed!("blake2b512", blake2::Blake2b512),

    // National standards
    fixed!("belt_hash", belt_hash::BeltHash),
    fixed!("bash_hash256", bash_hash::BashHash256),
    fixed!("bash_hash384", bash_hash::BashHash384),
    fixed!("bash_hash512", bash_hash::BashHash512),
    fixed!("streebog256", streebog::Streebog256),
    fixed!("streebog512", streebog::Streebog512),
    fixed!("gost94_cryptopro", gost94::Gost94CryptoPro),
    fixed!("gost94_test", gost94::Gost94Test),
    fixed!("gost94_ua", gost94::Gost94UA),
    fixed!("gost94_s2015", gost94::Gost94s2015),
    fixed!("kupyna224", kupyna::Kupyna224),
    fixed!("kupyna256", kupyna::Kupyna256),
    fixed!("kupyna384", kupyna::Kupyna384),
    fixed!("kupyna512", kupyna::Kupyna512),
    fixed!("sm3", sm3::Sm3),

    // Older designs
    fixed!("whirlpool", whirlpool::Whirlpool),
    fixed!("tiger", tiger::Tiger),
    fixed!("tiger2", tiger::Tiger2),
    fixed!("ripemd128", ripemd::Ripemd128),
    fixed!("ripemd160", ripemd::Ripemd160),
    fixed!("ripemd256", ripemd::Ripemd256),
    fixed!("ripemd320", ripemd::Ripemd320),
    fixed!("fsb160", fsb::Fsb160),
    fixed!("fsb224", fsb::Fsb224),
    fixed!("fsb256", fsb::Fsb256),
    fixed!("fsb384", fsb::Fsb384),
    fixed!("fsb512", fsb::Fsb512),

    // SHA-3 competition candidates
    fixed!("groestl224", groestl::Groestl224),
    fixed!("groestl256", groestl::Groestl256),
    fixed!("groestl384", groestl::Groestl384),
    fixed!("groestl512", groestl::Groestl512),
    fixed!("shabal192", shabal::Shabal192),
    fixed!("shabal224", shabal::Shabal224),
    fixed!("shabal256", shabal::Shabal256),
    fixed!("shabal384", shabal::Shabal384),
    fixed!("shabal512", shabal::Shabal512),
    fixed!("jh224", jh::Jh224),
    fixed!("jh256", jh::Jh256),
    fixed!("jh384", jh::Jh384),
    fixed!("jh512", jh::Jh512),
    fixed!("skein256_256", skein::Skein256_256),
    fixed!("skein512_256", skein::Skein512_256),
    fixed!("skein512_512", skein::Skein512_512),
    fixed!("skein1024_256", skein::Skein1024_256),
    fixed!("skein1024_512", skein::Skein1024_512),

    // Ascon (NIST SP 800-232)
    fixed!("ascon_hash256", ascon_hash256::AsconHash256),

    // Extendable-output functions. BLAKE3 at its default length is the
    // ordinary BLAKE3 hash.
    xof!("blake3", blake3::Hasher, 32),
    xof!("shake128", shake::Shake128, 32),
    xof!("shake256", shake::Shake256, 64),
    xof!("turboshake128", turboshake::TurboShake128, 32),
    xof!("turboshake256", turboshake::TurboShake256, 64),
    xof!("kt128", k12::Kt128, 32),
    xof!("kt256", k12::Kt256, 64),
    xof!("ascon_xof128", ascon_xof128::AsconXof128, 32),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_of(name: &str, data: &[u8]) -> String {
        let mut hasher = Algorithm::parse(name).unwrap().hasher();
        hasher.update(data);
        hex::encode(hasher.finalize_reset())
    }

    #[test]
    fn names_are_unique_valid_and_round_trip() {
        let mut seen = std::collections::HashSet::new();
        for algorithm in Algorithm::builtin() {
            assert!(is_valid_name(algorithm.name()), "{algorithm}");
            assert!(
                seen.insert(algorithm.name().to_string()),
                "duplicate {algorithm}"
            );
            assert_eq!(Algorithm::parse(algorithm.name()).unwrap(), algorithm);
        }
    }

    #[test]
    fn output_length_matches_declaration() {
        for algorithm in Algorithm::builtin() {
            let mut hasher = algorithm.hasher();
            hasher.update(b"abc");
            assert_eq!(
                hasher.finalize_reset().len(),
                algorithm.output_len(),
                "{algorithm}"
            );
        }
    }

    #[test]
    fn finalize_resets() {
        for algorithm in Algorithm::builtin() {
            let mut hasher = algorithm.hasher();
            hasher.update(b"first input");
            let first = hasher.finalize_reset();
            hasher.update(b"first input");
            assert_eq!(hasher.finalize_reset(), first, "{algorithm}");
            hasher.update(b"second input");
            assert_ne!(hasher.finalize_reset(), first, "{algorithm}");
        }
    }

    #[test]
    fn split_updates_match_one_shot() {
        let data: Vec<u8> = (0..10_000u32).map(|i| (i * 31 % 251) as u8).collect();
        for algorithm in Algorithm::builtin() {
            let mut whole = algorithm.hasher();
            whole.update(&data);
            let mut parts = algorithm.hasher();
            for chunk in data.chunks(977) {
                parts.update(chunk);
            }
            assert_eq!(
                whole.finalize_reset(),
                parts.finalize_reset(),
                "{algorithm}"
            );
        }
    }

    #[test]
    fn known_digests() {
        let cases: &[(&str, &[u8], &str)] = &[
            ("md5", b"", "d41d8cd98f00b204e9800998ecf8427e"),
            ("sha1", b"abc", "a9993e364706816aba3e25717850c26c9cd0d89d"),
            (
                "sha256",
                b"hello",
                "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
            ),
            (
                "sha3_256",
                b"",
                "a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a",
            ),
            (
                "blake3",
                b"",
                "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
            ),
            (
                "shake128",
                b"",
                "7f9c2ba4e88f827d616045507605853ed73b8093f6efbc88eb1a6eacfa66ef26",
            ),
            (
                "kt128",
                b"",
                "1ac2d450fc3b4205d19da7bfca1b37513c0803577ac7167f06fe2ce1f0ef39e5",
            ),
        ];
        for (name, data, expected) in cases {
            assert_eq!(hex_of(name, data), *expected, "{name}");
        }
    }

    #[test]
    fn known_checksums() {
        // "123456789" is the standard check input for CRCs.
        assert_eq!(hex_of("crc32c", b"123456789"), "e3069283");
        assert_eq!(hex_of("crc64", b"123456789"), "995dc9bbdf1939fa");
        assert_eq!(hex_of("crc64_ecma", b"123456789"), "6c40df5f0b497347");
        assert_eq!(hex_of("adler32", b"Wikipedia"), "11e60398");
        assert_eq!(hex_of("xxh32", b""), "02cc5d05");
        assert_eq!(hex_of("xxh64", b""), "ef46db3751d8e999");
        assert_eq!(hex_of("xxh3_64", b""), "2d06800538d394c2");
        assert_eq!(hex_of("xxh3_128", b""), "99aa06d3014798d86001c324468d497f");
    }

    #[test]
    fn crc32_is_most_significant_byte_first() {
        // The standard check value. Releases before 0.9 produced "2639f4cb".
        assert_eq!(hex_of("crc32", b"123456789"), "cbf43926");
    }

    #[test]
    fn xof_lengths() {
        let short = Algorithm::parse("shake256_128").unwrap();
        assert_eq!(short.name(), "shake256_128");
        assert_eq!(short.output_len(), 16);
        assert_eq!(short.kind(), Kind::Xof);

        // The default length has one name only.
        assert_eq!(Algorithm::parse("shake256_512").unwrap().name(), "shake256");
        assert_eq!(Algorithm::parse("blake3_256").unwrap().name(), "blake3");

        // A longer output extends the shorter one.
        let long = hex_of("blake3_1024", b"abc");
        assert_eq!(long.len(), 256);
        assert!(long.starts_with(&hex_of("blake3", b"abc")));
    }

    #[test]
    fn rejects_bad_names() {
        for name in [
            "",
            "nope",
            "SHA256",
            "sha256_128",
            "shake128_",
            "shake128_0",
            "shake128_12",
            "shake128_0256",
            "shake128_+256",
            "shake128_99999999",
        ] {
            assert!(
                Algorithm::parse(name).is_err(),
                "{name:?} should be rejected"
            );
        }
    }

    #[test]
    fn custom_algorithms() {
        struct Sum(u8);
        impl HashFunction for Sum {
            fn update(&mut self, data: &[u8]) {
                self.0 = data.iter().fold(self.0, |a, b| a.wrapping_add(*b));
            }
            fn finalize_reset(&mut self) -> Vec<u8> {
                vec![std::mem::take(&mut self.0)]
            }
        }

        let sum = Algorithm::custom("sum8", 1, Kind::Checksum, || Box::new(Sum(0))).unwrap();
        let mut hasher = sum.hasher();
        hasher.update(&[1, 2, 3]);
        assert_eq!(hasher.finalize_reset(), [6]);

        assert!(Algorithm::custom("bad name", 1, Kind::Checksum, || Box::new(Sum(0))).is_err());
        assert!(
            Algorithm::custom("x; drop table", 1, Kind::Checksum, || Box::new(Sum(0))).is_err()
        );
    }
}
