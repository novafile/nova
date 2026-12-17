//! The `argon2id` key provider: the data key wrapped under a key derived from a
//! passphrase, with the cost and salt in the stanza:
//! `@seal argon2id(m=65536,t=3,p=4,salt=…) <body>`.

use crate::{DataKey, Error, Identity, NONCE_LEN, Recipient, Stanza};
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng, Payload, rand_core::RngCore as _};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};

/// The stanza kind of keys wrapped under a passphrase.
pub const ARGON2ID_KIND: &str = "argon2id";

/// Prefix of the associated data of a wrapped key, followed by the stanza's mechanism.
const ARGON2ID_AAD: &[u8] = b"nova-seal-argon2id/1\0";

/// The cost of new stanzas: 64 MiB, 3 passes, 4 lanes (RFC 9106, section 4, second choice).
const DEFAULT_COST: Cost = Cost { m: 65_536, t: 3, p: 4 };

/// The least cost a reader accepts, so a header cannot downgrade it (OWASP minimum).
const MIN_COST: Cost = Cost { m: 19_456, t: 2, p: 1 };

/// The most a reader spends, so a hostile header cannot exhaust memory or time:
/// 256 MiB, 8 passes, 8 lanes. `unwrap_key` tries at most two such stanzas.
const MAX_COST: Cost = Cost { m: 262_144, t: 8, p: 8 };

/// Length of a new salt; readers accept 16 to 64 bytes.
const SALT_LEN: usize = 16;

/// Argon2id costs: memory in KiB, passes, lanes.
#[derive(Clone, Copy)]
struct Cost {
    /// Memory in KiB.
    m: u32,
    /// Passes.
    t: u32,
    /// Lanes.
    p: u32,
}

/// A passphrase: both wraps (with a fresh salt) and unwraps `argon2id` stanzas.
pub struct PassphraseKey {
    /// The passphrase, as given.
    passphrase: String,
}

impl PassphraseKey {
    /// The passphrase `passphrase`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Format`] for an empty passphrase.
    pub fn new(passphrase: &str) -> Result<PassphraseKey, Error> {
        if passphrase.is_empty() {
            return Err(Error::Format("the passphrase is empty".into()));
        }

        Ok(PassphraseKey {
            passphrase: passphrase.to_owned(),
        })
    }

    /// The key derived from the passphrase for `stanza`'s parameters, checked against
    /// the limits.
    fn derive(&self, stanza: &Stanza) -> Result<DataKey, Error> {
        let bad = |why: &str| Error::Format(format!("@seal {}: {why}", stanza.mechanism()));
        let mut names: Vec<&str> = stanza.params.iter().map(|(k, _)| k.as_str()).collect();
        names.sort_unstable();
        if names != ["m", "p", "salt", "t"] {
            return Err(bad("argon2id takes exactly m, t, p and salt"));
        }

        let number = |name: &str, min: u32, max: u32| -> Result<u32, Error> {
            let n: u32 = stanza
                .param(name)
                .unwrap_or_default()
                .parse()
                .map_err(|_| bad(&format!("`{name}` is not a number")))?;
            if n < min || n > max {
                return Err(bad(&format!("`{name}` must be between {min} and {max}")));
            }

            Ok(n)
        };
        let (m, t, p) = (
            number("m", MIN_COST.m, MAX_COST.m)?,
            number("t", MIN_COST.t, MAX_COST.t)?,
            number("p", MIN_COST.p, MAX_COST.p)?,
        );
        let salt = base64::engine::general_purpose::STANDARD
            .decode(stanza.param("salt").unwrap_or_default())
            .map_err(|_| bad("`salt` is not base64"))?;
        if !(SALT_LEN..=64).contains(&salt.len()) {
            return Err(bad("`salt` must have 16 to 64 bytes"));
        }

        let params = argon2::Params::new(m, t, p, Some(32)).map_err(|e| bad(&e.to_string()))?;
        let mut key = [0u8; 32];
        argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
            .hash_password_into(self.passphrase.as_bytes(), &salt, &mut key)
            .map_err(|e| bad(&e.to_string()))?;
        DataKey::from_bytes(&key)
    }

    /// The associated data that binds a wrapped key to the stanza's mechanism.
    fn aad(stanza: &Stanza) -> Vec<u8> {
        [ARGON2ID_AAD, stanza.mechanism().as_bytes()].concat()
    }
}

impl Recipient for PassphraseKey {
    fn wrap(&self, key: &DataKey) -> Result<Stanza, Error> {
        let mut salt = [0u8; SALT_LEN];
        OsRng.fill_bytes(&mut salt);
        let Cost { m, t, p } = DEFAULT_COST;
        let mut stanza = Stanza {
            kind: ARGON2ID_KIND.to_owned(),
            params: vec![
                ("m".to_owned(), m.to_string()),
                ("t".to_owned(), t.to_string()),
                ("p".to_owned(), p.to_string()),
                ("salt".to_owned(), base64::engine::general_purpose::STANDARD.encode(salt)),
            ],
            ..Stanza::default()
        };
        let kek = self.derive(&stanza)?;
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let ct = XChaCha20Poly1305::new(&(*kek.as_bytes()).into())
            .encrypt(
                &nonce,
                Payload {
                    msg: key.as_bytes(),
                    aad: &PassphraseKey::aad(&stanza),
                },
            )
            .map_err(|_| Error::Provider("argon2id: wrapping failed".into()))?;
        stanza.body = [nonce.as_slice(), &ct].concat();
        Ok(stanza)
    }
}

impl Identity for PassphraseKey {
    fn unwrap(&self, stanza: &Stanza) -> Result<Option<DataKey>, Error> {
        if stanza.kind != ARGON2ID_KIND {
            return Ok(None);
        }

        if stanza.body.len() < NONCE_LEN {
            return Err(Error::Format("argon2id: wrapped key is too short".into()));
        }

        let kek = self.derive(stanza)?;
        let (nonce, ct) = stanza.body.split_at(NONCE_LEN);
        let plain = XChaCha20Poly1305::new(&(*kek.as_bytes()).into())
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg: ct,
                    aad: &PassphraseKey::aad(stanza),
                },
            )
            .map_err(|_| Error::Provider(format!("@seal {}: the passphrase does not unwrap it", stanza.mechanism())))?;
        DataKey::from_bytes(&plain).map(Some)
    }
}
