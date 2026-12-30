# Exigences et code

Chemins : `core/` = `crates/core/src/`, `app/` = `crates/app/src/`. Les tests nommés sont dans `crates/core/tests/` et tournent contre les vrais moteurs, sauf mention contraire.

| Code | Lot | Où | Vérification automatique |
| --- | --- | --- | --- |
| CNX-01 | 1 | `core/config.rs`, `app/conn.rs` | unitaires de `config` |
| CNX-02 | 1 | `core/driver/` | `services::tls` |
| CNX-03 | 1 | `core/ssh.rs` | `services::tunnel_ssh` : mot de passe, clé, agent |
| CNX-04 | 1 | `core/driver/mssql.rs` | `drivers` pour le compte SQL ; `auth::compte_windows` dans la CI Windows |
| CNX-05, 06 | 1 | `core/config.rs`, `app/conn.rs` | `drivers::transactions_et_lecture_seule` |
| CNX-07, 08 | 2 | `core/config.rs`, `app/tools/local.rs` | unitaires de `config` |
| CNX-09 | 4 | `core/kerberos.rs`, `core/entra.rs`, `core/driver/` | `auth::kerberos` et `auth::ldap` contre un vrai annuaire, sauvegardes comprises, sous Linux et (Kerberos) sous Windows ; `services::code_appareil_entra` contre un faux serveur Entra ; `auth::entra_microsoft` demande un code au vrai service. `auth::entra_exige_tls` : le jeton ne part jamais en clair. Essai avec un vrai compte Entra ID hors périmètre de cette version : Azure n'est pas utilisé pour l'instant. À faire avant tout usage avec Azure. Kerberos n'existe pas pour MySQL Community, il n'est pas proposé |
| ARB-01 à 04 | 1, 2 | `app/tree.rs`, `app/palette.rs`, `core/search.rs` | unitaires de `search` |
| ARB-05 | 3 | `core/search.rs`, `app/tools/search.rs` | `data::recherche_profil_suivi` |
| ONG-01 à 04 | 1, 2 | `app/workspace.rs` | à la main |
| REQ-01 à 03, 13 | 1, 2 | `core/lexer.rs`, `core/complete.rs`, `core/functions.rs`, `app/query.rs` | unitaires, `data::completion_de_la_base` |
| REQ-04, 05, 08 | 1 | `core/session.rs`, `app/query.rs` | `drivers::annulation`, `messages_et_resultats_multiples`, `transactions_et_lecture_seule` |
| REQ-06, 10 | 1, 2 | `core/store.rs`, `app/tools/local.rs` | unitaires de `store` |
| REQ-07, 09 | 1, 2 | `core/lexer.rs`, `core/session.rs` | `drivers::parametres_et_erreurs` |
| REQ-11 | 2 | `core/result.rs`, `app/query.rs` | unitaires de `result` |
| REQ-12 | 2 | `core/plan.rs` | `data::plans` |
| REQ-14 | 3 | `core/console.rs`, `app/tools/console.rs` | `services::console_par_moteur` |
| AST-01 à 08 | 1, 2 | `core/builder.rs`, `app/builder.rs` | `data::assistant_execute` |
| AST-09, 10 | 1, 2 | `core/pipeline.rs`, `app/pipeline.rs` | `data::assistant_execute` |
| AST-11 | 5 | `core/ai.rs`, `app/tools/ai.rs` | `services::ollama_reel` avec un vrai modèle local ; `services::intelligence_artificielle` pour ce qui est envoyé |
| DON-01 à 05, 07 à 10 | 1, 2 | `core/grid.rs`, `core/filter.rs`, `app/grid.rs`, `app/data.rs`, `app/links.rs` | `data::grille_lire_corriger_annuler`, unitaires de `filter` (condition libre et filtres de colonne, dans les deux sens) |
| DON-06 | 1 | `app/docs.rs` | à la main |
| DON-11 | 3 | `core/profile.rs` | `data::recherche_profil_suivi` |
| STR-01 à 04 | 1, 3 | `core/design.rs`, `app/structure.rs` | unitaires, `tools::aligner_une_base` |
| STR-05, 08 | 3, 5 | `core/model.rs`, `app/tools/model.rs` | unitaires de `model` |
| STR-06 | 3 | `core/users.rs`, `app/tools/admin.rs` | `data::utilisateurs` |
| STR-07 | 5 | `core/dictionary.rs` | unitaires |
| OUT-01 à 03 | 1, 3 | `core/export.rs`, `core/import.rs`, `app/tools/import.rs` | `data::export_puis_import` |
| OUT-04 | 3 | `core/script.rs` | `data::fichier_sql_volumineux` |
| OUT-05 | 4 | `core/transfer.rs` | `tools::transfert_entre_moteurs` |
| OUT-06, 07 | 4 | `core/sync.rs`, `app/tools/compare.rs` | `tools::aligner_une_base` |
| OUT-08 | 4 | `core/backup.rs` | `tools::sauvegarde_et_restauration` |
| OUT-09 | 4 | `core/scheduler.rs`, `app/tools/tasks.rs` | `services::taches_planifiees`, avec un serveur de courriel local |
| OUT-10 | 5 | `core/datagen.rs`, `app/tools/gen.rs` | `tools::donnees_de_test_et_masquage` |
| OUT-11 | 5 | `core/monitor.rs`, `app/tools/admin.rs` | `data::recherche_profil_suivi` |
| OUT-12 | 5 | `core/debugger.rs`, `app/tools/debugger.rs` | `services::deboguer` |
| PER-01 à 09 | 1 | `app/bench.rs` | `rustquery --bench`, bloquant avant publication |
| SEC-01 | 1 | `core/secrets.rs` | `secrets::coffre_du_systeme`, sur le vrai coffre dans la CI Windows |
| SEC-02, 03, 04 | 1 | `core/safety.rs`, `core/session.rs`, `core/grid.rs` | unitaires de `safety`, `drivers::transactions_et_lecture_seule` |
| SEC-05 | 1 | `core/ai.rs` | `services::intelligence_artificielle` |
| ERG-01 à 05 | 1 | `core/lib.rs`, `core/error.rs`, `app/cmd.rs`, `app/settings.rs`, `app/colors.rs` | à la main |

Tous les écrans sont en plus ouverts un par un par `rustquery --tour` (`app/tour.rs`), dans la CI Windows contre SQL Server, avec un enregistrement et une ouverture de fichier par les fenêtres du système.
