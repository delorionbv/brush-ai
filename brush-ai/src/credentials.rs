//! Credential abstraction with redacted formatting and origin-bound session storage.

use std::collections::HashMap;
use std::fmt;
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use crate::error::ConfigError;

/// An in-memory secret string whose `Debug` and `Display` implementations never
/// reveal its contents.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    /// Wraps a raw secret value.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Exposes the underlying secret value for authorized transmission only.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Returns `true` if the secret is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Configured credential source for an AI profile.
///
/// Raw secrets are never serialized into TOML.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CredentialSource {
    /// Read credential from the named environment variable.
    Env {
        /// Environment variable name (e.g., `OPENAI_API_KEY`).
        name: String,
    },
    /// Reference an OS keyring entry (service + account).
    Keyring {
        /// Keyring service name.
        service: String,
        /// Keyring account name.
        account: String,
    },
    /// Session-only masked credential stored only in process memory.
    Session,
    /// Unauthenticated local endpoint (e.g., Ollama on loopback).
    #[default]
    None,
}

impl CredentialSource {
    /// Returns a human-readable summary of the credential source without any secret value.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Env { name } => format!("env:{name}"),
            Self::Keyring { service, account } => format!("keyring:{service}/{account}"),
            Self::Session => String::from("session (in-memory only)"),
            Self::None => String::from("none"),
        }
    }
}

/// Key binding a stored session/test credential to both profile name and normalized endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CredentialBinding {
    profile: String,
    normalized_base_url: String,
}

/// Trait for resolving and managing credentials without leaking raw secrets into config files.
pub trait CredentialStore: Send + Sync {
    /// Resolves the credential for `(profile, normalized_base_url, source)`.
    fn resolve(
        &self,
        profile: &str,
        normalized_base_url: &str,
        source: &CredentialSource,
    ) -> Result<Option<SecretString>, ConfigError>;

    /// Stores an in-memory or keyring credential bound to `(profile, normalized_base_url)`.
    fn store(
        &self,
        profile: &str,
        normalized_base_url: &str,
        source: &CredentialSource,
        secret: SecretString,
    ) -> Result<(), ConfigError>;

    /// Removes any stored credential for `(profile, normalized_base_url)`.
    fn delete(&self, profile: &str, normalized_base_url: &str, source: &CredentialSource);
}

/// In-memory credential store for tests and session-only credentials.
#[derive(Default)]
pub struct MemoryCredentialStore {
    entries: RwLock<HashMap<CredentialBinding, SecretString>>,
}

impl MemoryCredentialStore {
    /// Creates an empty in-memory credential store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl CredentialStore for MemoryCredentialStore {
    fn resolve(
        &self,
        profile: &str,
        normalized_base_url: &str,
        source: &CredentialSource,
    ) -> Result<Option<SecretString>, ConfigError> {
        match source {
            CredentialSource::None => Ok(None),
            CredentialSource::Env { name } => {
                let val = std::env::var(name).map_err(|_| {
                    ConfigError::Credential(format!("environment variable '{name}' is not set"))
                })?;
                if val.is_empty() {
                    return Err(ConfigError::Credential(format!(
                        "environment variable '{name}' is empty"
                    )));
                }
                Ok(Some(SecretString::new(val)))
            }
            CredentialSource::Session | CredentialSource::Keyring { .. } => {
                let key = CredentialBinding {
                    profile: profile.to_owned(),
                    normalized_base_url: normalized_base_url.to_owned(),
                };
                let guard = self
                    .entries
                    .read()
                    .map_err(|_| ConfigError::Credential(String::from("store lock poisoned")))?;
                guard.get(&key).cloned().map(Some).ok_or_else(|| {
                    ConfigError::Credential(format!(
                        "no credential bound for profile '{profile}' at '{normalized_base_url}'"
                    ))
                })
            }
        }
    }

    fn store(
        &self,
        profile: &str,
        normalized_base_url: &str,
        _source: &CredentialSource,
        secret: SecretString,
    ) -> Result<(), ConfigError> {
        let key = CredentialBinding {
            profile: profile.to_owned(),
            normalized_base_url: normalized_base_url.to_owned(),
        };
        self.entries
            .write()
            .map_err(|_| ConfigError::Credential(String::from("store lock poisoned")))?
            .insert(key, secret);
        Ok(())
    }

    fn delete(&self, profile: &str, normalized_base_url: &str, _source: &CredentialSource) {
        if let Ok(mut guard) = self.entries.write() {
            guard.remove(&CredentialBinding {
                profile: profile.to_owned(),
                normalized_base_url: normalized_base_url.to_owned(),
            });
        }
    }
}

/// Default credential store supporting `None`, `Env`, and in-memory `Session` credentials,
/// with an optional fallback error if `Keyring` is requested without an OS keyring adapter.
pub struct DefaultCredentialStore {
    session: MemoryCredentialStore,
}

impl Default for DefaultCredentialStore {
    fn default() -> Self {
        Self::new()
    }
}

impl DefaultCredentialStore {
    /// Creates a new default credential store.
    #[must_use]
    pub fn new() -> Self {
        Self {
            session: MemoryCredentialStore::new(),
        }
    }
}

impl CredentialStore for DefaultCredentialStore {
    fn resolve(
        &self,
        profile: &str,
        normalized_base_url: &str,
        source: &CredentialSource,
    ) -> Result<Option<SecretString>, ConfigError> {
        match source {
            CredentialSource::Keyring { service, account } => {
                Err(ConfigError::Credential(format!(
                    "OS keyring adapter is not available for {service}/{account}; use env or session credential"
                )))
            }
            _ => self.session.resolve(profile, normalized_base_url, source),
        }
    }

    fn store(
        &self,
        profile: &str,
        normalized_base_url: &str,
        source: &CredentialSource,
        secret: SecretString,
    ) -> Result<(), ConfigError> {
        match source {
            CredentialSource::Session => {
                self.session
                    .store(profile, normalized_base_url, source, secret)
            }
            CredentialSource::Keyring { service, account } => Err(ConfigError::Credential(
                format!("OS keyring adapter is not available for {service}/{account}"),
            )),
            CredentialSource::Env { .. } | CredentialSource::None => Ok(()),
        }
    }

    fn delete(&self, profile: &str, normalized_base_url: &str, source: &CredentialSource) {
        self.session.delete(profile, normalized_base_url, source);
    }
}
