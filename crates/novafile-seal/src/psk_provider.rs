//! The `psk` key provider: the data key wrapped under a static pre-shared 256-bit key,
//! named by an `id` parameter (`@seal psk(id=deploy-2026) <body>`). For machines that
//! hold one shared secret, such as a CI system or a deploy target.

use crate::{DataKey, Error, Identity, NONCE_LEN, Recipient, Stanza};
use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};

/// The stanza kind of keys wrapped under a pre-shared key.
pub const PSK_KIND: &str = "psk";

/// Prefix of the associated data of a wrapped key, followed by the stanza's mechanism.
const PSK_AAD: &[u8] = b"nova-seal-psk/1\0";

/// A pre-shared 256-bit key with its id: both wraps and unwraps.
pub struct PskKey {
    /// Names the key in `@seal psk(id=…)`, so a reader picks the right one.
    id: String,
    /// The shared key.
    key: DataKey,
}

impl PskKey {
    /// The key `bytes` (32) under the name `id` (letters, digits, `-`, `_`, `.`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Format`] for a malformed id or a key that is not 32 bytes.
    pub fn new(id: &str, bytes: &[u8]) -> Result<PskKey, Error> {
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
            return Err(Error::Format(format!("psk id `{id}` is not letters, digits, `-`, `_` and `.`")));
        }

        Ok(PskKey {
            id: id.to_owned(),
            key: DataKey::from_bytes(bytes)?,
        })
    }

    /// The stanza for this key, without its body.
    fn stanza(&self) -> Stanza {
        Stanza {
            kind: PSK_KIND.to_owned(),
            params: vec![("id".to_owned(), self.id.clone())],
            ..Stanza::default()
        }
    }

    /// The associated data that binds a wrapped key to the stanza's mechanism.
    fn aad(stanza: &Stanza) -> Vec<u8> {
        [PSK_AAD, stanza.mechanism().as_bytes()].concat()
    }
}

impl Recipient for PskKey {
    fn wrap(&self, key: &DataKey) -> Result<Stanza, Error> {
        let mut stanza = self.stanza();
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let aad = PskKey::aad(&stanza);
        let ct = XChaCha20Poly1305::new(&(*self.key.as_bytes()).into())
            .encrypt(
                &nonce,
                Payload {
                    msg: key.as_bytes(),
                    aad: &aad,
                },
            )
            .map_err(|_| Error::Provider("psk: wrapping failed".into()))?;
        stanza.body = [nonce.as_slice(), &ct].concat();
        Ok(stanza)
    }
}

impl Identity for PskKey {
    fn unwrap(&self, stanza: &Stanza) -> Result<Option<DataKey>, Error> {
        if stanza.kind != PSK_KIND || stanza.param("id") != Some(self.id.as_str()) {
            return Ok(None);
        }

        if stanza.params.len() != 1 {
            return Err(Error::Format(format!("@seal {}: psk takes only `id`", stanza.mechanism())));
        }

        if stanza.body.len() < NONCE_LEN {
            return Err(Error::Format("psk: wrapped key is too short".into()));
        }

        let (nonce, ct) = stanza.body.split_at(NONCE_LEN);
        let plain = XChaCha20Poly1305::new(&(*self.key.as_bytes()).into())
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg: ct,
                    aad: &PskKey::aad(stanza),
                },
            )
            .map_err(|_| {
                Error::Provider(format!(
                    "@seal {}: the key does not unwrap it (another key, or changed parameters)",
                    stanza.mechanism()
                ))
            })?;
        DataKey::from_bytes(&plain).map(Some)
    }
}
