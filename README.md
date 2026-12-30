# RustQuery

Client de bases de données pour Windows, libre et écrit entièrement en Rust, interface comprise ([GPUI](https://crates.io/crates/gpui)).

Moteurs : PostgreSQL 13+, MySQL 8.0+, SQL Server 2019+, MongoDB 4.4+.

## Ce qu'il fait

- **Connexions** : TLS, tunnel SSH, compte Windows, Kerberos, LDAP, Microsoft Entra ID (jamais essayé avec un vrai compte), groupes, environnements ; lecture seule par défaut en production.
- **Requêtes** : complétion (tables, champs et jointures de toute la base, fonctions SQL ou opérateurs MongoDB du moteur, `Ctrl+Espace` à la demande), erreurs pendant la frappe, paramètres `:nom`, plan d'exécution en arbre, historique, console.
- **Assistant** : construire une requête, un `find` ou un pipeline MongoDB sans écrire de code.
- **Données** : grille modifiable, avec le SQL affiché avant chaque écriture ; filtres de colonne et condition libre liés, à enregistrer comme requête ; passage d'une clé aux lignes liées ; documents en grille, arbre ou JSON.
- **Structure** : tables, vues, procédures, utilisateurs, diagrammes, dictionnaire de données, modèles.
- **Échanges** : import et export CSV, JSON, SQL, Excel, XML et Parquet ; transfert entre moteurs ; comparaison de structure et de données ; sauvegardes et tâches planifiées.
- **Administration** : surveillance des sessions, données de test, masquage, débogueur PL/pgSQL.
- **IA**, éteinte par défaut : Ollama local ou service distant ; seule la structure est envoyée, jamais les données sans votre accord.

L'interface existe en français et en anglais, en clair et en sombre. Aucune mesure d'usage n'est envoyée.

## Installer

Prendre l'archive Windows 64 bits dans les versions publiées, la décompresser, lancer `rustquery.exe`.
Les mots de passe vont dans le coffre de Windows ; le reste dans `%LOCALAPPDATA%\RustQuery`.

Pour un partage en équipe : *Outils → Projet à suivre dans Git* écrit connexions (sans mot de passe), requêtes et modèles dans un dossier versionnable.

## Compiler

Rust stable, et sous Windows les outils de compilation C++ de Visual Studio, CMake et NASM (ou la variable `AWS_LC_SYS_PREBUILT_NASM=1` à la place de NASM).

```
cargo build --release
```

- `target/release/rustquery.exe` : l'application
- `target/release/rustquery-cli.exe` : le même cœur en ligne de commande

L'application se lance aussi sous Linux (X11). Cela sert au développement et n'est pas une cible.

## Tester

```
docker compose -f tests/docker/compose.yml up -d --build --wait
bash tests/docker/tls-ssh.sh /tmp/rq-net
RQ_NET=/tmp/rq-net cargo test -p rustquery-core -- --test-threads 1
cargo run --release -p rustquery -- --bench
```

Kerberos et LDAP ont leurs propres serveurs : voir `tests/docker/auth/compose.yml`.

La dernière commande mesure les cibles de performance dans la vraie fenêtre et échoue si l'une est dépassée.

## Organisation

| Dossier | Contenu |
| --- | --- |
| `crates/core` | Pilotes, SQL, comparaison, sauvegarde, planificateur… Sans interface |
| `crates/cli` | Ligne de commande |
| `crates/app` | Interface GPUI |
| `third_party` | Pilotes SQL Server, PostgreSQL et MySQL, avec [nos corrections](third_party/README.md) |

[Chaque exigence du cahier des charges et son code](docs/exigences.md)

## Licence

[Apache-2.0](LICENSE). Les pilotes de `third_party` gardent leurs licences d'origine.
