//! Objets d'une base, décrits de la même façon pour tous les moteurs.

use crate::Kind;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    Table,
    View,
    MatView,
    Function,
    Procedure,
    Trigger,
    Sequence,
    Extension,
    Event,
    Synonym,
    LinkedServer,
    Collection,
    Bucket,
}

impl ObjectKind {
    pub fn plural(self) -> &'static str {
        use crate::tr;
        match self {
            Self::Table => "Tables",
            Self::View => tr("Vues", "Views"),
            Self::MatView => tr("Vues matérialisées", "Materialized views"),
            Self::Function => tr("Fonctions", "Functions"),
            Self::Procedure => tr("Procédures", "Procedures"),
            Self::Trigger => tr("Déclencheurs", "Triggers"),
            Self::Sequence => tr("Séquences", "Sequences"),
            Self::Extension => "Extensions",
            Self::Event => tr("Événements", "Events"),
            Self::Synonym => tr("Synonymes", "Synonyms"),
            Self::LinkedServer => tr("Serveurs liés", "Linked servers"),
            Self::Collection => "Collections",
            Self::Bucket => "GridFS",
        }
    }
    /// Mot-clé SQL utilisé par CREATE, ALTER et DROP.
    pub fn sql(self) -> &'static str {
        match self {
            Self::Table => "TABLE",
            Self::View => "VIEW",
            Self::MatView => "MATERIALIZED VIEW",
            Self::Function => "FUNCTION",
            Self::Procedure => "PROCEDURE",
            Self::Trigger => "TRIGGER",
            Self::Sequence => "SEQUENCE",
            Self::Extension => "EXTENSION",
            Self::Event => "EVENT",
            Self::Synonym => "SYNONYM",
            Self::LinkedServer => "SERVER",
            Self::Collection | Self::Bucket => "COLLECTION",
        }
    }
    /// S'ouvre comme une grille de données.
    pub fn has_rows(self) -> bool {
        matches!(self, Self::Table | Self::View | Self::MatView | Self::Collection)
    }
    pub fn is_code(self) -> bool {
        matches!(self, Self::View | Self::MatView | Self::Function | Self::Procedure | Self::Trigger | Self::Event)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DbObject {
    pub kind: ObjectKind,
    #[serde(default)]
    pub schema: String,
    pub name: String,
    /// Signature d'une fonction, table d'un déclencheur, version d'une extension…
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub comment: String,
}

impl DbObject {
    pub fn new(kind: ObjectKind, schema: impl Into<String>, name: impl Into<String>) -> Self {
        DbObject { kind, schema: schema.into(), name: name.into(), detail: String::new(), comment: String::new() }
    }
}

/// Désigne une table ou une collection.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct TableRef {
    pub db: String,
    pub schema: String,
    pub name: String,
}

impl TableRef {
    pub fn new(db: impl Into<String>, schema: impl Into<String>, name: impl Into<String>) -> Self {
        TableRef { db: db.into(), schema: schema.into(), name: name.into() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ColumnDef {
    pub name: String,
    pub type_name: String,
    pub kind: Kind,
    pub nullable: bool,
    pub default: Option<String>,
    pub auto_increment: bool,
    /// Expression d'une colonne calculée.
    pub generated: Option<String>,
    pub comment: String,
    /// Valeurs d'une énumération.
    pub values: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct IndexDef {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
    /// Méthode ou précision : btree, gin, clustered…
    pub method: String,
    /// Définition complète donnée par le serveur, pour les cas non modélisés (expression, filtre).
    pub definition: Option<String>,
    /// L'index porte une contrainte UNIQUE.
    pub constraint: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ForeignKey {
    pub name: String,
    pub columns: Vec<String>,
    pub ref_schema: String,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
    pub on_delete: String,
    pub on_update: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CheckDef {
    pub name: String,
    pub expr: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TriggerDef {
    pub name: String,
    pub ddl: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TableDef {
    pub schema: String,
    pub name: String,
    pub columns: Vec<ColumnDef>,
    pub pk_name: String,
    pub primary_key: Vec<String>,
    pub indexes: Vec<IndexDef>,
    pub foreign_keys: Vec<ForeignKey>,
    pub checks: Vec<CheckDef>,
    pub triggers: Vec<TriggerDef>,
    pub comment: String,
    /// Vue : lecture seule dans la grille.
    pub view: bool,
}

impl TableDef {
    pub fn column(&self, name: &str) -> Option<&ColumnDef> {
        self.columns.iter().find(|c| c.name.eq_ignore_ascii_case(name))
    }
    /// Colonnes qui identifient une ligne : clé primaire, sinon index unique sans NULL (DON-03).
    pub fn row_key(&self) -> Option<Vec<String>> {
        if self.view {
            return None;
        }
        if !self.primary_key.is_empty() {
            return Some(self.primary_key.clone());
        }
        self.indexes
            .iter()
            .find(|i| i.unique && !i.columns.is_empty() && i.definition.as_deref().is_none_or(|d| !d.to_ascii_uppercase().contains(" WHERE ")) && i.columns.iter().all(|c| self.column(c).is_some_and(|c| !c.nullable)))
            .map(|i| i.columns.clone())
    }
}
