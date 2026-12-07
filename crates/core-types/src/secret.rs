//! Zeroizing wrapper for sensitive strings (passwords, passphrases, private key PEM).

use std::fmt;
use zeroize::{Zeroize, ZeroizeOnDrop};

/// A sensitive string, wiped from memory on drop. `Debug` always prints `[REDACTED]`.
/// It deliberately implements neither `Display` nor `Serialize`.
#[derive(Clone, Default, Zeroize, ZeroizeOnDrop)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Borrow the plaintext. Never log or `Debug`-format the returned value.
    pub fn expose_secret(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<String> for SecretString {
    fn from(v: String) -> Self {
        Self(v)
    }
}

impl From<&str> for SecretString {
    fn from(v: &str) -> Self {
        Self(v.to_owned())
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Zeroizing secret response payload for Expect login automation rules.
///
/// `Debug` prints `[REDACTED]`, and memory is wiped on drop via `ZeroizeOnDrop`.
#[derive(Clone, Default, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct ExpectResponse(String);

impl ExpectResponse {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Borrow the plaintext response. Never log or `Debug`-format the returned value.
    pub fn expose_secret(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<String> for ExpectResponse {
    fn from(v: String) -> Self {
        Self(v)
    }
}

impl From<&str> for ExpectResponse {
    fn from(v: &str) -> Self {
        Self(v.to_owned())
    }
}

impl From<SecretString> for ExpectResponse {
    fn from(v: SecretString) -> Self {
        Self(v.expose_secret().to_owned())
    }
}

impl fmt::Debug for ExpectResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeroize::Zeroize;

    #[test]
    fn debug_redacts_secret_everywhere() {
        let s = SecretString::new("hunter2-super-secret");
        assert_eq!(format!("{s:?}"), "[REDACTED]");
        assert!(!format!("{s:#?}").contains("hunter2"));

        #[derive(Debug)]
        #[allow(dead_code)]
        struct Login {
            user: String,
            password: SecretString,
        }

        let login = Login {
            user: "alice".to_owned(),
            password: s.clone(),
        };
        let compact = format!("{login:?}");
        let pretty = format!("{login:#?}");
        assert!(compact.contains("[REDACTED]") && !compact.contains("hunter2"));
        assert!(pretty.contains("[REDACTED]") && !pretty.contains("hunter2"));

        let opt = Some(s.clone());
        assert!(!format!("{opt:?}").contains("hunter2"));

        assert_eq!(s.expose_secret(), "hunter2-super-secret");
        assert!(SecretString::default().is_empty());

        let mut z = SecretString::from("abc");
        z.zeroize();
        assert!(z.is_empty());

        let mut resp = ExpectResponse::new("otp-999111");
        assert_eq!(format!("{resp:?}"), "[REDACTED]");
        assert!(!format!("{resp:#?}").contains("otp-999111"));
        assert_eq!(resp.expose_secret(), "otp-999111");
        resp.zeroize();
        assert!(resp.is_empty());
    }
}
