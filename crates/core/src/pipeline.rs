//! Pipeline d'agrégation MongoDB, étape par étape, avec aperçu (AST-10).

use crate::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stage {
    /// `$match`, `$group`…
    pub op: String,
    /// Corps de l'étape, en syntaxe mongosh.
    pub body: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Pipeline {
    pub collection: String,
    pub stages: Vec<Stage>,
}

/// Étapes proposées : nom, corps de départ, explication en français et en anglais.
pub const STAGES: &[(&str, &str, &str, &str)] = &[
    ("$match", "{ champ: \"valeur\" }", "Garder certains documents", "Keep some documents"),
    ("$group", "{ _id: \"$champ\", total: { $sum: 1 } }", "Regrouper et calculer", "Group and compute"),
    ("$project", "{ champ: 1, _id: 0 }", "Choisir les champs", "Pick fields"),
    ("$sort", "{ champ: -1 }", "Trier", "Sort"),
    ("$limit", "10", "Limiter le nombre de documents", "Limit the number of documents"),
    ("$skip", "10", "Ignorer les premiers documents", "Skip the first documents"),
    ("$lookup", "{ from: \"autre\", localField: \"autre_id\", foreignField: \"_id\", as: \"autres\" }", "Joindre une autre collection", "Join another collection"),
    ("$unwind", "\"$liste\"", "Un document par élément d'une liste", "One document per list item"),
    ("$addFields", "{ total: { $multiply: [\"$prix\", \"$quantite\"] } }", "Ajouter des champs calculés", "Add computed fields"),
    ("$count", "\"nombre\"", "Compter", "Count"),
    ("$sortByCount", "\"$champ\"", "Compter par valeur, du plus au moins fréquent", "Count by value, most frequent first"),
    ("$facet", "{ a: [{ $count: \"n\" }], b: [{ $limit: 5 }] }", "Plusieurs pipelines en parallèle", "Several pipelines side by side"),
    ("$bucket", "{ groupBy: \"$prix\", boundaries: [0, 100, 1000], default: \"autre\" }", "Répartir en tranches", "Split into ranges"),
    ("$replaceRoot", "{ newRoot: \"$sous_document\" }", "Remplacer le document", "Replace the document"),
    ("$sample", "{ size: 100 }", "Échantillon au hasard", "Random sample"),
    ("$unset", "[\"champ\"]", "Retirer des champs", "Remove fields"),
    ("$set", "{ champ: \"valeur\" }", "Fixer des champs", "Set fields"),
    ("$out", "\"nouvelle_collection\"", "Écrire dans une collection", "Write to a collection"),
    ("$merge", "{ into: \"collection\" }", "Fusionner dans une collection", "Merge into a collection"),
];

impl Stage {
    pub fn new(op: &str) -> Stage {
        Stage { op: op.into(), body: STAGES.iter().find(|s| s.0 == op).map(|s| s.1).unwrap_or("{}").into(), enabled: true }
    }
    pub fn problem(&self) -> Option<Error> {
        mongo_lang::parse_pipeline(&format!("[{{ {}: {} }}]", self.op, self.body)).err()
    }
    pub fn writes(&self) -> bool {
        matches!(self.op.as_str(), "$out" | "$merge")
    }
}

impl Pipeline {
    fn list(&self, upto: usize) -> Vec<&Stage> {
        self.stages.iter().take(upto).filter(|s| s.enabled).collect()
    }
    /// Commande complète, prête pour l'éditeur.
    pub fn text(&self) -> String {
        let v: Vec<String> = self.list(usize::MAX).iter().map(|s| format!("  {{ {}: {} }}", s.op, s.body.trim().replace('\n', "\n  "))).collect();
        format!("db.getCollection({}).aggregate([\n{}\n])", serde_json::Value::String(self.collection.clone()), v.join(",\n"))
    }
    /// Commande d'aperçu après les `upto` premières étapes. Rien n'est écrit : `$out` et `$merge` sont ignorées.
    pub fn preview(&self, upto: usize, n: u32) -> Result<String> {
        let mut v = vec![];
        for (i, s) in self.stages.iter().take(upto).enumerate().filter(|s| s.1.enabled && !s.1.writes()) {
            if let Some(e) = s.problem() {
                return Err(Error { message: format!("{} {} ({}) : {}", tr("Étape", "Stage"), i + 1, s.op, e.message), ..e });
            }
            v.push(format!("{{ {}: {} }}", s.op, s.body));
        }
        v.push(format!("{{ $limit: {n} }}"));
        Ok(format!("db.getCollection({}).aggregate([{}])", serde_json::Value::String(self.collection.clone()), v.join(", ")))
    }
    /// Rouvre une commande `aggregate` écrite à la main.
    pub fn parse(src: &str) -> Result<Pipeline> {
        match mongo_lang::parse(src, &Default::default())? {
            mongo_lang::Op::Cursor { cmd, .. } if cmd.get_str("aggregate").is_ok() => {
                let stages = cmd.get_array("pipeline").into_iter().flatten().filter_map(|b| b.as_document()).filter_map(|d| d.iter().next().map(|(k, v)| Stage { op: k.clone(), body: builder::shell(v), enabled: true })).collect();
                Ok(Pipeline { collection: cmd.get_str("aggregate").unwrap_or("").into(), stages })
            }
            _ => Err(Error::unsupported(tr("Seule une commande aggregate s'ouvre dans l'éditeur de pipeline", "Only an aggregate command opens in the pipeline editor"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aller_retour() {
        let p = Pipeline::parse("db.commandes.aggregate([{ $match: { ville: 'Brest' } }, { $group: { _id: '$client', n: { $sum: 1 } } }, { $out: 'x' }])").unwrap();
        assert_eq!(p.stages.len(), 3);
        assert_eq!(Pipeline::parse(&p.text()).unwrap(), p);
        let v = p.preview(3, 20).unwrap();
        assert!(!v.contains("$out") && v.contains("$limit: 20"), "{v}");
        assert!(STAGES.iter().all(|s| Stage::new(s.0).problem().is_none()));
    }
}
