//! Key providers for age keys: post-quantum (`age1pq1…` recipients,
//! `AGE-SECRET-KEY-PQ-1…` identities) and X25519 (`age1…`, `AGE-SECRET-KEY-1…`).
//! Either kind wraps the data key as a small age file, so both are `@seal age` lines.
// age 0.13 deprecates X25519; existing keys and documents still use it.
#![expect(deprecated, reason = "X25519 keys stay readable and usable")]

use crate::{DataKey, Error, Identity, Recipient, Stanza};
use std::str::FromStr;

/// The stanza kind of keys wrapped with age.
pub const AGE_KIND: &str = "age";

/// An age recipient: wraps the data key as a small age file.
#[derive(Clone)]
pub enum AgeRecipient {
    /// A hybrid ML-KEM-768 + X25519 recipient (`age1pq1…`), safe against future quantum computers.
    PostQuantum(age::pq::Recipient),
    /// A classic X25519 recipient (`age1…`), kept for existing keys.
    X25519(age::x25519::Recipient),
}

impl FromStr for AgeRecipient {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        let s = s.trim();
        let parsed = if s.starts_with("age1pq1") {
            s.parse().map(AgeRecipient::PostQuantum).map_err(ToString::to_string)
        } else {
            s.parse().map(AgeRecipient::X25519).map_err(ToString::to_string)
        };
        parsed.map_err(|e| Error::Provider(format!("not an age recipient: {e}")))
    }
}

impl std::fmt::Display for AgeRecipient {
    /// The `age1…` text of the recipient.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AgeRecipient::PostQuantum(r) => r.fmt(f),
            AgeRecipient::X25519(r) => r.fmt(f),
        }
    }
}

impl Recipient for AgeRecipient {
    fn wrap(&self, key: &DataKey) -> Result<Stanza, Error> {
        let body = match self {
            AgeRecipient::PostQuantum(r) => age::encrypt(r, key.as_bytes()),
            AgeRecipient::X25519(r) => age::encrypt(r, key.as_bytes()),
        }
        .map_err(|e| Error::Provider(e.to_string()))?;
        Ok(Stanza {
            kind: AGE_KIND.to_owned(),
            params: Vec::new(),
            body,
            label: self.to_string(),
        })
    }
}

/// One age identity, of either kind.
enum Key {
    /// `AGE-SECRET-KEY-PQ-1…`
    PostQuantum(age::pq::Identity),
    /// `AGE-SECRET-KEY-1…`
    X25519(age::x25519::Identity),
}

impl Key {
    /// The identity as age uses it.
    fn as_age(&self) -> &dyn age::Identity {
        match self {
            Key::PostQuantum(i) => i,
            Key::X25519(i) => i,
        }
    }

    /// The recipient of the identity.
    fn recipient(&self) -> AgeRecipient {
        match self {
            Key::PostQuantum(i) => AgeRecipient::PostQuantum(i.to_public()),
            Key::X25519(i) => AgeRecipient::X25519(i.to_public()),
        }
    }
}

/// One or more age identities, as in an age identity file.
pub struct AgeIdentity(Vec<Key>);

impl AgeIdentity {
    /// The identities in the text of an age identity file: `AGE-SECRET-KEY-PQ-1…` and
    /// `AGE-SECRET-KEY-1…` lines, with `#` comments and blank lines ignored.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Provider`] for a line that is not an identity, or if there is none.
    pub fn parse(text: &str) -> Result<AgeIdentity, Error> {
        let ids = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| {
                let key = if l.starts_with("AGE-SECRET-KEY-PQ-") {
                    l.parse().map(Key::PostQuantum).map_err(ToString::to_string)
                } else {
                    l.parse().map(Key::X25519).map_err(ToString::to_string)
                };
                // Never the line itself: it is a secret key.
                key.map_err(|e| Error::Provider(format!("not an age identity: {e}")))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if ids.is_empty() {
            return Err(Error::Provider("no age identity found".into()));
        }

        Ok(AgeIdentity(ids))
    }

    /// A new random post-quantum identity, as the text of an age identity file (a
    /// comment with its recipient, then the `AGE-SECRET-KEY-PQ-1…` line), and its recipient.
    #[must_use]
    pub fn generate() -> (String, AgeRecipient) {
        use age::secrecy::ExposeSecret as _;
        let id = age::pq::Identity::generate();
        let public = id.to_public();
        let text = format!("# public key: {public}\n{}\n", id.to_string().expose_secret());
        (text, AgeRecipient::PostQuantum(public))
    }

    /// The recipients of these identities, to seal a new document for them.
    #[must_use]
    pub fn recipients(&self) -> Vec<AgeRecipient> {
        self.0.iter().map(Key::recipient).collect()
    }
}

impl Identity for AgeIdentity {
    fn unwrap(&self, stanza: &Stanza) -> Result<Option<DataKey>, Error> {
        if stanza.kind != AGE_KIND {
            return Ok(None);
        }

        // age keeps its parameters inside the age file; others are not age's.
        if !stanza.params.is_empty() {
            return Err(Error::Format(format!("@seal {}: age takes no parameters", stanza.mechanism())));
        }

        let ids = self.0.iter().map(Key::as_age);
        let decryptor = age::Decryptor::new(&stanza.body[..]).map_err(|e| Error::Provider(e.to_string()))?;
        match decryptor.decrypt(ids) {
            Ok(mut r) => {
                let mut key = Vec::new();
                std::io::Read::read_to_end(&mut r, &mut key).map_err(|e| Error::Provider(e.to_string()))?;
                DataKey::from_bytes(&key).map(Some)
            }
            Err(age::DecryptError::NoMatchingKeys) => Ok(None),
            Err(e) => Err(Error::Provider(e.to_string())),
        }
    }
}

/// The recipients of a recipients file (proposal 0012): age public keys, one per line,
/// `#` starting a comment, each kept once.
///
/// # Errors
///
/// `line N: why` for a line that is not an age recipient, or that holds a secret key:
/// the file is for public keys only. The message never repeats the line.
pub fn parse_recipients(text: &str) -> Result<Vec<AgeRecipient>, String> {
    let mut out: Vec<AgeRecipient> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.contains("AGE-SECRET-KEY-") {
            return Err(format!(
                "line {}: a secret key; the recipients file lists public keys (age1…) only. Remove it, and treat that key as exposed",
                n + 1
            ));
        }

        let key = line.split('#').next().unwrap_or_default().trim();
        if key.is_empty() {
            continue;
        }

        let r: AgeRecipient = key.parse().map_err(|_| format!("line {}: not an age recipient (age1…)", n + 1))?;
        if !out.iter().any(|o| o.to_string() == r.to_string()) {
            out.push(r);
        }
    }

    Ok(out)
}
