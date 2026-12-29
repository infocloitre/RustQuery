//! Coffre du système : Gestionnaire d'identification sous Windows (SEC-01).
//! Si le coffre est indisponible, les secrets restent en mémoire, jamais sur disque.

use crate::Result;
use std::collections::HashMap;
use std::sync::Mutex;

const SERVICE: &str = "RustQuery";

/// Windows limite une entrée à 2 560 octets en UTF-16 : un jeton Entra ID est plus long, donc découpé.
const PART: usize = 1000;
/// Début d'une entrée découpée, suivi du nombre de morceaux.
const SPLIT: &str = "\u{1}rq:";

fn entry(key: &str) -> Option<keyring::Entry> {
    keyring::Entry::new(SERVICE, key).ok()
}

fn read(key: &str) -> Option<String> {
    let v = entry(key)?.get_password().ok()?;
    match v.strip_prefix(SPLIT).and_then(|n| n.parse::<usize>().ok()) {
        Some(n) => (0..n).map(|i| entry(&format!("{key}#{i}"))?.get_password().ok()).collect(),
        None => Some(v),
    }
}

fn erase(key: &str) {
    let Some(e) = entry(key) else { return };
    if let Some(n) = e.get_password().ok().and_then(|v| v.strip_prefix(SPLIT)?.parse::<usize>().ok()) {
        (0..n).filter_map(|i| entry(&format!("{key}#{i}"))).for_each(|e| drop(e.delete_credential()));
    }
    let _ = e.delete_credential();
}

fn write(key: &str, value: &str) -> Result<()> {
    let put = |k: &str, v: &str| keyring::Entry::new(SERVICE, k).and_then(|e| e.set_password(v)).map_err(|e| crate::Error::new(crate::ErrKind::Io, e.to_string()));
    erase(key);
    let c: Vec<char> = value.chars().collect();
    if c.len() <= PART {
        return put(key, value);
    }
    let parts = c.chunks(PART);
    put(key, &format!("{SPLIT}{}", parts.len()))?;
    for (i, p) in parts.enumerate() {
        put(&format!("{key}#{i}"), &p.iter().collect::<String>())?;
    }
    Ok(())
}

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
        let v = read(key)?;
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
            if persist {
                write(key, value)?;
            } else {
                erase(key);
            }
        }
        Ok(())
    }
    pub fn delete(&self, key: &str) {
        self.memory.lock().unwrap().remove(key);
        if self.system {
            erase(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Écrit dans le vrai coffre s'il existe : toujours le cas sous Windows.
    #[test]
    fn coffre_du_systeme() {
        let v = Vault::system();
        assert!(v.persistent() || !cfg!(windows), "coffre Windows absent");
        if !v.persistent() {
            return;
        }
        let k = format!("essai-{}", std::process::id());
        for s in ["Été €uro 🔑".to_string(), "jeton".repeat(700), "court".into()] {
            v.set(&k, &s, true).unwrap();
            // Une autre instance n'a rien en mémoire : la valeur vient du coffre.
            assert_eq!(Vault::system().get(&k).as_deref(), Some(s.as_str()));
        }
        v.set(&k, "session", false).unwrap();
        assert_eq!(v.get(&k).as_deref(), Some("session"));
        assert_eq!(Vault::system().get(&k), None);
        v.delete(&k);
        assert_eq!(v.get(&k), None);
    }
}
