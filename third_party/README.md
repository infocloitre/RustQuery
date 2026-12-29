# Code tiers modifié

`tiberius-ng` 0.14.0 (MIT ou Apache-2.0, https://crates.io/crates/tiberius-ng), avec une seule modification dans
`src/client/connection.rs`, fonction `cancel_request` : après un signal « Attention », SQL Server peut clore la réponse
annulée puis accuser réception dans un message séparé. La version publiée abandonne alors avec
« Never got a DONE token acknowledging the Attention signal » et la connexion n'est plus utilisable.
À retirer dès qu'une version publiée corrige ce point.

`sqlx-mysql` 0.9.1 (MIT ou Apache-2.0), une ligne modifiée dans `src/protocol/connect/auth_switch.rs` : la version
publiée exige 21 octets dans la demande de mot de passe en clair, alors que les greffons LDAP n'en envoient qu'un.

`sqlx-postgres` 0.9.1 (MIT ou Apache-2.0), avec l'authentification GSSAPI et SSPI en plus : messages 7, 8 et 9 dans
`src/message/authentication.rs` et `src/connection/establish.rs`, option `PgConnectOptions::gss`. L'échange Kerberos
lui-même est dans `crates/core/src/kerberos.rs`.
