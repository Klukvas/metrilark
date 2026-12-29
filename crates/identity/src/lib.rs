//! Pure dashboard identity primitives (ADR-0003). Storage and HTTP depend on this crate.
mod banned;
mod device;
mod email;
pub mod google;
mod keys;
mod password;
mod rate;
mod token;
pub use banned::BannedPasswords;
pub use device::{DeviceError, DeviceLabel, DeviceLabels};
pub use email::{EmailError, EmailForms, email_display};
pub use keys::{KeyError, PreviousMasterKey, SessionKeys, suppression_mac};
pub use password::{
    PasswordEngine, PasswordError, PasswordPepper, PasswordVerification, StoredPassword,
};
pub use rate::{AuthRateLimiter, RateLimit};
pub use secrecy::{ExposeSecret, SecretString};
pub use token::{RawToken, SessionDigest, TokenDigest, TokenError};
