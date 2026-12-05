//! Byte encoding for hashes kept across program and toolchain versions.

/// FNV-1a with explicitly framed fields for composite keys.
pub struct StableHash(u64);

impl Default for StableHash {
    fn default() -> Self { Self(0xcbf29ce484222325) }
}

impl StableHash {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
    }

    /// Hash a single byte string without framing.
    pub fn of(bytes: &[u8]) -> u64 {
        let mut hash = Self::default();
        hash.write(bytes);
        hash.finish()
    }

    /// Length-prefixed bytes distinguish adjacent variable-length fields.
    pub fn field(&mut self, bytes: &[u8]) {
        self.write(&(bytes.len() as u64).to_le_bytes());
        self.write(bytes);
    }

    /// A distinct presence byte separates an absent value from an empty one.
    pub fn optional(&mut self, bytes: Option<&[u8]>) {
        self.write(&[u8::from(bytes.is_some())]);
        if let Some(bytes) = bytes {
            self.field(bytes);
        }
    }

    /// The final 64-bit value.
    pub fn finish(self) -> u64 { self.0 }
}
