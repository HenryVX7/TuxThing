use std::fmt;

use anyhow::{Result, anyhow};
use ring::{
    digest, hmac,
    rand::{SecureRandom, SystemRandom},
};

pub const KEY_BYTES: usize = 32;
const ID_BYTES: usize = 16;

#[derive(Clone, PartialEq, Eq)]
pub struct Secret([u8; KEY_BYTES]);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Secret(id {})", self.id())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2)
        || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

pub fn fingerprint(bytes: &[u8]) -> String {
    hex(&digest::digest(&digest::SHA256, bytes).as_ref()[..ID_BYTES])
}

impl Secret {
    pub fn generate() -> Result<Self> {
        let mut bytes = [0; KEY_BYTES];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| anyhow!("the system random generator failed"))?;
        Ok(Self(bytes))
    }

    pub fn from_hex(text: &str) -> Option<Self> {
        unhex(text)?.try_into().ok().map(Self)
    }

    pub fn hex(&self) -> String {
        hex(&self.0)
    }

    pub fn id(&self) -> String {
        fingerprint(&self.0)
    }
}

pub struct Verifier {
    key: hmac::Key,
}

#[derive(Clone)]
pub struct Tag(hmac::Tag);

impl Verifier {
    pub fn new() -> Self {
        let key =
            hmac::Key::generate(hmac::HMAC_SHA256, &SystemRandom::new()).unwrap_or_else(|_| {
                let seed = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos());
                hmac::Key::new(hmac::HMAC_SHA256, &seed.to_le_bytes())
            });
        Self { key }
    }

    pub fn tag(&self, secret: &Secret) -> Tag {
        Tag(hmac::sign(&self.key, &secret.0))
    }

    pub fn matches(&self, presented: &str, tag: &Tag) -> bool {
        let bytes = unhex(presented).unwrap_or_default();
        hmac::verify(&self.key, &bytes, tag.0.as_ref()).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_random_hex_and_never_printed() {
        let one = Secret::generate().unwrap();
        let two = Secret::generate().unwrap();
        assert_ne!(one, two);
        assert_eq!(one.hex().len(), KEY_BYTES * 2);
        assert_eq!(Secret::from_hex(&one.hex()), Some(one.clone()));
        assert_eq!(one.id().len(), ID_BYTES * 2);
        assert!(!one.hex().contains(&one.id()));
        assert!(!format!("{one:?}").contains(&one.hex()));
        for bad in ["", "00", &"g".repeat(64), &"A".repeat(64), &"0".repeat(66)] {
            assert_eq!(Secret::from_hex(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_the_exact_secret_matches() {
        let verifier = Verifier::new();
        let secret = Secret::generate().unwrap();
        let tag = verifier.tag(&secret);
        assert!(verifier.matches(&secret.hex(), &tag));
        let mut flipped = secret.0;
        flipped[KEY_BYTES - 1] ^= 1;
        let near = Secret(flipped).hex();
        for wrong in [
            near.as_str(),
            &secret.hex()[..62],
            &(secret.hex() + "00"),
            &secret.hex().to_uppercase(),
            "",
            "zz",
        ] {
            assert!(!verifier.matches(wrong, &tag), "{wrong}");
        }
        let other = Verifier::new();
        assert!(!other.matches(&secret.hex(), &tag));
    }
}
