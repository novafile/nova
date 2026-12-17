//! Key providers for age X25519 keys (`age1…` recipients, `AGE-SECRET-KEY-1…` identities).
// age 0.13 deprecates X25519 for post-quantum recipients; `@seal age` lines are X25519.
#![expect(deprecated, reason = "the `age` stanza kind is X25519; a post-quantum kind is a format change")]

use crate::{DataKey, Error, Identity, Recipient, Stanza};
use std::str::FromStr;

/// The stanza kind of keys wrapped with age.
pub const AGE_KIND: &str = "age";

/// An age X25519 recipient (`age1…`): wraps the data key as a small age file.
#[derive(Clone)]
pub struct AgeRecipient(age::x25519::Recipient);

impl FromStr for AgeRecipient {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        s.trim()
            .parse()
            .map(AgeRecipient)
            .map_err(|e| Error::Provider(format!("not an age recipient: {e}")))
    }
}

impl std::fmt::Display for AgeRecipient {
    /// The `age1…` text of the recipient.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl Recipient for AgeRecipient {
    fn wrap(&self, key: &DataKey) -> Result<Stanza, Error> {
        let body = age::encrypt(&self.0, key.as_bytes()).map_err(|e| Error::Provider(e.to_string()))?;
        Ok(Stanza {
            kind: AGE_KIND.to_owned(),
            params: Vec::new(),
            body,
            label: self.0.to_string(),
        })
    }
}

/// One or more age X25519 identities, as in an age identity file.
pub struct AgeIdentity(Vec<age::x25519::Identity>);

impl AgeIdentity {
    /// The identities in the text of an age identity file: `AGE-SECRET-KEY-1…`
    /// lines, with `#` comments and blank lines ignored.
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
                l.parse::<age::x25519::Identity>()
                    .map_err(|e| Error::Provider(format!("not an age identity: {e}")))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if ids.is_empty() {
            return Err(Error::Provider("no age identity found".into()));
        }

        Ok(AgeIdentity(ids))
    }

    /// A new random identity, as the text of an age identity file (a comment with
    /// its recipient, then the `AGE-SECRET-KEY-1…` line), and its recipient.
    #[must_use]
    pub fn generate() -> (String, AgeRecipient) {
        use age::secrecy::ExposeSecret as _;
        let id = age::x25519::Identity::generate();
        let public = id.to_public();
        let text = format!("# public key: {public}\n{}\n", id.to_string().expose_secret());
        (text, AgeRecipient(public))
    }

    /// The recipients of these identities, to seal a new document for them.
    #[must_use]
    pub fn recipients(&self) -> Vec<AgeRecipient> {
        self.0.iter().map(|i| AgeRecipient(i.to_public())).collect()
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

        let ids = self.0.iter().map(|i| i as &dyn age::Identity);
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
