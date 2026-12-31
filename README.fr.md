# Strata

Strata est un moteur de base de données relationnelle écrit de zéro en Rust (un mini PostgreSQL). Le moteur de stockage, le parseur SQL, le planificateur, l'exécuteur, le WAL et MVCC sont implémentés dans ce dépôt. PostgreSQL et SQLite sont utilisés uniquement comme oracles de référence dans les tests.

> Statut : jalon 1 en cours (fondations stockage). La portée supportée est documentée honnêtement.

## Ce qui fonctionne (Jalon 1)

- Pages disque fixes de 8 Ko avec sommes de contrôle
- Couche d'E/S à injection de fautes (`faultfs`) : écritures déchirées, fsync partiel, erreurs injectées
- Buffer pool avec éviction clock et comptage de pins
- Pages heap à slots et stockage heap sur fichier
- Tests de lecture/écriture et persistance

## Démarrage rapide

```bash
cargo test -p faultfs -p storage
```

Voir [README.md](README.md) pour la roadmap complète.