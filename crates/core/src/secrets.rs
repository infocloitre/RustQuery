//! Coffre du système : Gestionnaire d'identification sous Windows (SEC-01).
//! Si le coffre est indisponible, les secrets restent en mémoire, jamais sur disque.

use crate::Result;
use std::collections::HashMap;
use std::sync::Mutex;

const SERVICE: &str = "RustQuery";

pub struct Vault {
    memory: Mutex<HashMap<String, String>>,
    system: bool,
}

impl Vault {
    pub fn system() -> Self {
        let system = keyring::Entry::store_status().is_ok();
        Vault { memory: Default::default(), system }
    }
    /// Coffre en mémoire seulement : tests et mode hors coffre.
    pub fn memory() -> Self {
        Vault { memory: Default::default(), system: false }
    }
    /// Faux si le coffre du système est absent : les secrets seront oubliés à la fermeture.
    pub fn persistent(&self) -> bool {
        self.system
    }
    pub fn get(&self, key: &str) -> Option<String> {
        if let Some(v) = self.memory.lock().unwrap().get(key) {
            return Some(v.clone());
        }
        if !self.system {
            return None;
        }
        let v = keyring::Entry::new(SERVICE, key).ok()?.get_password().ok()?;
        self.memory.lock().unwrap().insert(key.into(), v.clone());
        Some(v)
    }
    /// Garde un secret ; `persist` à faux le limite à la session.
    pub fn set(&self, key: &str, value: &str, persist: bool) -> Result<()> {
        if value.is_empty() {
            self.delete(key);
            return Ok(());
        }
        self.memory.lock().unwrap().insert(key.into(), value.into());
        if self.system {
            if let Ok(e) = keyring::Entry::new(SERVICE, key) {
                if persist {
                    e.set_password(value).map_err(|e| crate::Error::new(crate::ErrKind::Io, e.to_string()))?;
                } else {
                    let _ = e.delete_credential();
                }
            }
        }
        Ok(())
    }
    pub fn delete(&self, key: &str) {
        self.memory.lock().unwrap().remove(key);
        if self.system {
            if let Ok(e) = keyring::Entry::new(SERVICE, key) {
                let _ = e.delete_credential();
            }
        }
    }
}
