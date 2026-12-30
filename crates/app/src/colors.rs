//! Couleurs qui aident à se repérer : types des champs, clés, objets de l'arbre.

use crate::prelude::*;
use crate::state::Settings;

fn pick(light: u32, dark: u32, cx: &App) -> Hsla {
    gpui::rgb(if cx.theme().is_dark() { dark } else { light }).into()
}

/// Famille de types qui partage une couleur.
pub struct Family {
    pub id: &'static str,
    name: (&'static str, &'static str),
    light: u32,
    dark: u32,
}

impl Family {
    pub fn label(&self) -> &'static str {
        tr(self.name.0, self.name.1)
    }
    pub fn default(&self, cx: &App) -> Hsla {
        pick(self.light, self.dark, cx)
    }
    pub fn color(&self, cx: &App) -> Hsla {
        core(cx).set.type_colors.get(self.id).and_then(|c| hex(c)).unwrap_or_else(|| self.default(cx))
    }
}

pub const FAMILIES: [Family; 8] = [
    Family { id: "number", name: ("Nombres", "Numbers"), light: 0x1d4ed8, dark: 0x7db2ff },
    Family { id: "text", name: ("Textes et énumérations", "Text and enums"), light: 0x15803d, dark: 0x86d993 },
    Family { id: "date", name: ("Dates et heures", "Dates and times"), light: 0x9333ea, dark: 0xcfa6ff },
    Family { id: "bool", name: ("Vrai ou faux", "True or false"), light: 0xdb2777, dark: 0xf79ac5 },
    Family { id: "id", name: ("Identifiants (UUID, ObjectId)", "Identifiers (UUID, ObjectId)"), light: 0x0e7490, dark: 0x67d6e8 },
    Family { id: "json", name: ("JSON, XML, tableaux et documents", "JSON, XML, arrays and documents"), light: 0xc2410c, dark: 0xfba66b },
    Family { id: "binary", name: ("Binaires", "Binary"), light: 0x57534e, dark: 0xbdb5ad },
    Family { id: "other", name: ("Autres types", "Other types"), light: 0x475569, dark: 0xa3b1c6 },
];

fn family(k: Kind) -> &'static Family {
    let id = match k {
        Kind::Int | Kind::Float | Kind::Decimal => "number",
        Kind::Text | Kind::Enum => "text",
        Kind::Date | Kind::Time | Kind::DateTime => "date",
        Kind::Bool => "bool",
        Kind::Uuid | Kind::ObjectId => "id",
        Kind::Json | Kind::Xml | Kind::Array | Kind::Document => "json",
        Kind::Binary | Kind::Bit => "binary",
        Kind::Other => "other",
    };
    FAMILIES.iter().find(|f| f.id == id).unwrap()
}

/// Couleur d'un type de champ, sauf si le réglage est éteint.
pub fn type_color(k: Kind, cx: &App) -> Option<Hsla> {
    core(cx).set.color_types.then(|| family(k).color(cx))
}

/// Change la couleur d'une famille ; `None` rétablit celle d'origine.
pub fn set_family(id: &str, c: Option<Hsla>, s: &mut Settings) {
    match c {
        Some(c) => {
            let c: gpui::Rgba = c.into();
            let b = |x: f32| (x.clamp(0., 1.) * 255.).round() as u8;
            s.type_colors.insert(id.into(), format!("#{:02x}{:02x}{:02x}", b(c.r), b(c.g), b(c.b)));
        }
        None => drop(s.type_colors.remove(id)),
    }
}

pub fn primary_key(cx: &App) -> Hsla {
    pick(0xb45309, 0xfbbf24, cx)
}
pub fn foreign_key(cx: &App) -> Hsla {
    pick(0x0369a1, 0x5cc3f5, cx)
}

/// Serveur connecté.
pub fn online(cx: &App) -> Hsla {
    pick(0x2563eb, 0x6ea8ff, cx)
}
/// Base ou schéma ouvert.
pub fn opened(cx: &App) -> Hsla {
    pick(0x16a34a, 0x4ade80, cx)
}
pub fn query(cx: &App) -> Hsla {
    pick(0xe11d48, 0xfb7f97, cx)
}
pub fn favorite(cx: &App) -> Hsla {
    pick(0xca8a04, 0xfacc15, cx)
}

pub fn object(k: ObjectKind, cx: &App) -> Hsla {
    use ObjectKind as K;
    let (l, d) = match k {
        K::Table | K::Collection => (0x0284c7, 0x4cc4f7),
        K::View => (0xd97706, 0xfbb24c),
        K::MatView => (0xdc4a26, 0xfb8a68),
        K::Function => (0x4f46e5, 0xa5a8ff),
        K::Procedure => (0x9333ea, 0xcfa6ff),
        K::Trigger => (0xca8a04, 0xfacc15),
        K::Sequence => (0x0d9488, 0x4fd9c8),
        K::Extension => (0x65a30d, 0xa9dd4f),
        K::Event => (0xdb2777, 0xf79ac5),
        K::Synonym => (0x0e7490, 0x67d6e8),
        K::LinkedServer => (0x475569, 0xa3b1c6),
        K::Bucket => (0x92643a, 0xd9b38c),
    };
    pick(l, d, cx)
}
