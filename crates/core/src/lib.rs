//! Cœur de RustQuery. Seul ce module parle aux bases et connaît les mots de
//! passe ; l'interface et la ligne de commande passent par lui.

/// Un programme lancé par l'application n'ouvre pas de console (`CREATE_NO_WINDOW`).
#[cfg(windows)]
pub const NO_CONSOLE: u32 = 0x0800_0000;

pub mod ai;
pub mod backup;
pub mod builder;
pub mod catalog;
pub mod complete;
pub mod config;
pub mod console;
pub mod datagen;
pub mod debugger;
pub mod design;
pub mod dialect;
pub mod dictionary;
pub mod driver;
pub mod entra;
pub mod error;
pub mod export;
pub mod filter;
pub mod functions;
pub mod grid;
pub mod import;
#[cfg(any(windows, feature = "kerberos"))]
mod kerberos;
pub mod lexer;
pub mod model;
pub mod mongo_lang;
pub mod monitor;
pub mod pipeline;
pub mod plan;
pub mod profile;
pub mod project;
pub mod result;
pub mod safety;
pub mod scheduler;
pub mod script;
pub mod search;
pub mod secrets;
pub mod session;
pub mod ssh;
pub mod store;
pub mod sync;
pub mod transfer;
pub mod users;
pub mod value;

pub use catalog::*;
pub use config::{Connection, Secrets};
pub use driver::{Caps, Param, Query};
pub use error::{ErrKind, Error, Result};
pub use session::Session;
pub use tokio_util::sync::CancellationToken;
pub use value::{Cell, Column, Kind, Row};

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

static ENGLISH: AtomicBool = AtomicBool::new(false);

/// Langue des textes produits par le cœur (ERG-01).
pub fn set_english(on: bool) {
    ENGLISH.store(on, Ordering::Relaxed);
}
pub fn english() -> bool {
    ENGLISH.load(Ordering::Relaxed)
}
pub fn tr(fr: &'static str, en: &'static str) -> &'static str {
    if english() {
        en
    } else {
        fr
    }
}

/// À appeler une fois au démarrage : fournisseur TLS et capture des messages serveur.
pub fn init() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    driver::capture_messages();
}

/// Moteur d'exécution des tâches de fond, partagé par l'interface.
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Builder::new_multi_thread().enable_all().thread_name("rustquery").build().expect("runtime"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    #[default]
    Postgres,
    MySql,
    SqlServer,
    Mongo,
}

impl Engine {
    pub const ALL: [Engine; 4] = [Engine::Postgres, Engine::MySql, Engine::SqlServer, Engine::Mongo];
    pub fn label(self) -> &'static str {
        match self {
            Engine::Postgres => "PostgreSQL",
            Engine::MySql => "MySQL",
            Engine::SqlServer => "SQL Server",
            Engine::Mongo => "MongoDB",
        }
    }
    pub fn default_port(self) -> u16 {
        match self {
            Engine::Postgres => 5432,
            Engine::MySql => 3306,
            Engine::SqlServer => 1433,
            Engine::Mongo => 27017,
        }
    }
    pub fn is_sql(self) -> bool {
        self != Engine::Mongo
    }
    /// Le moteur a un niveau « schéma » entre la base et la table.
    pub fn has_schemas(self) -> bool {
        matches!(self, Engine::Postgres | Engine::SqlServer)
    }
    pub fn default_schema(self) -> &'static str {
        match self {
            Engine::Postgres => "public",
            Engine::SqlServer => "dbo",
            _ => "",
        }
    }
}
