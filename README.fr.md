# Strata

Strata est un moteur de base de données relationnelle écrit de zéro en Rust (un mini PostgreSQL). Le moteur de stockage, le parseur SQL, l'exécuteur, le WAL et MVCC sont implémentés dans ce dépôt. PostgreSQL et SQLite sont utilisés uniquement comme oracles de référence dans les tests.

> Statut : jalons 1 à 5b et une partie du jalon 6 implémentés. La portée réellement supportée est documentée dans [README.md](README.md), [docs/design.md](docs/design.md) et [docs/sql-reference.md](docs/sql-reference.md).

## Ce qui fonctionne

- Couche d'E/S à injection de fautes (`faultfs`) : écritures déchirées, fsync partiel, erreurs injectées
- Pages disque fixes de 8 Ko à slots avec sommes de contrôle CRC32C et LSN
- Buffer pool avec éviction clock et comptage de pins
- Fichiers heap avec images de page avant/après pour le WAL
- B+tree avec tests de propriétés (non encore branché à l'exécuteur SQL)
- WAL avec récupération ARIES-lite (REDO des gagnants, UNDO des perdants) et harnais de crash
- Versions de lignes MVCC (`xmin`/`xmax`), `BEGIN`/`COMMIT`/`ROLLBACK`, visibilité et DML journalisé
- SQL : `CREATE/DROP TABLE`, `INSERT`, `SELECT` (jointures, `GROUP BY`, `HAVING`, `ORDER BY`,
  `LIMIT`, CTE non récursives, sous-requêtes, `UNION`/`INTERSECT`/`EXCEPT`), `DELETE`, `UPDATE`

## Limites connues

Pas d'annulation au niveau des lignes pour les savepoints, pas de détection de conflits
d'écriture sur snapshot, pas de table de statut persistante des transactions, pas de
sous-requêtes corrélées ni de fonctions de fenêtrage, pas d'optimiseur/EXPLAIN, pas de
protocole pgwire, ni de réplication, sauvegardes, PITR ou console.

## Démarrage rapide

```bash
cargo test -p faultfs -p storage -p btree -p wal -p txn -p sql -p catalog -p executor
```

Voir [README.md](README.md) pour la roadmap complète.
