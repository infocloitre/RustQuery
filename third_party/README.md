# Code tiers modifié

`tiberius-ng` 0.14.0 (MIT ou Apache-2.0, https://crates.io/crates/tiberius-ng), avec une seule modification dans
`src/client/connection.rs`, fonction `cancel_request` : après un signal « Attention », SQL Server peut clore la réponse
annulée puis accuser réception dans un message séparé. La version publiée abandonne alors avec
« Never got a DONE token acknowledging the Attention signal » et la connexion n'est plus utilisable.
À retirer dès qu'une version publiée corrige ce point.
