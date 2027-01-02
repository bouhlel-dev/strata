# Strata SQL Reference (supported subset)

This document lists what the current parser/executor actually accepts. Anything not
listed here is unsupported.

## Statements

- `CREATE TABLE [IF NOT EXISTS] name (col TYPE [NOT NULL] [PRIMARY KEY], ...)`
  - Types: `INT`/`INTEGER`, `BIGINT`, `FLOAT`/`DOUBLE`, `BOOL`/`BOOLEAN`, `TEXT`/`VARCHAR`, `TIMESTAMP`.
  - `PRIMARY KEY` is recorded in the catalog; uniqueness/index enforcement is not implemented.
- `DROP TABLE [IF EXISTS] name`
- `INSERT INTO name [(col, ...)] VALUES (expr, ...), (expr, ...);`
  - `expr` here is a literal (integer, float, string, bool, null).
  - `NOT NULL` is checked on insert; column count must match.
- `SELECT ... [ORDER BY ...] [LIMIT n]`
- `DELETE FROM name [WHERE expr]`
- `UPDATE name SET col = expr, ... [WHERE expr]`
- `BEGIN` / `START`, `COMMIT`, `ROLLBACK [TO [SAVEPOINT] name]`,
  `SAVEPOINT name`, `RELEASE [SAVEPOINT] name`
  - `ROLLBACK TO [SAVEPOINT] name` restores row changes made after the savepoint
    via WAL page-image compensation; `RELEASE` removes the savepoint and later ones.

## SELECT details

- `WITH name AS (SELECT ...) [, ...] SELECT ...` (non-recursive CTEs)
- Projection: `*`, expressions with optional `[AS] alias`
- `FROM` items: table `[[AS] alias]` or `(SELECT ...) [AS] alias`, chained with
  `INNER`/`LEFT [OUTER]`/`RIGHT [OUTER]`/`FULL [OUTER]`/`CROSS JOIN ... [ON expr]`
- `WHERE`, `GROUP BY`, `HAVING`, `ORDER BY [ASC|DESC]`, `LIMIT`
- Set operations: `UNION [ALL|DISTINCT]`, `INTERSECT [ALL|DISTINCT]`, `EXCEPT [ALL|DISTINCT]`
- Expressions: identifiers and `table.column`, integer/float/string/bool/null literals,
  unary `NOT`/`-`, binary `=`, `<>`/`!=`, `<`, `<=`, `>`, `>=`, `AND`, `OR`, `+`, `-`, `*`, `/`,
  postfix `IS [NOT] NULL`, `[NOT] IN (...)`, `[NOT] BETWEEN a AND b`, `[NOT] LIKE pattern`
  (`%` and `_` wildcards), parentheses, and function calls: `LOWER`/`UPPER` in row
  expressions; `COUNT`, `SUM`, `AVG`, `MIN`, `MAX` in grouped/`HAVING` expressions.

## Not supported yet

Recursive CTEs, correlated subqueries, `CASE`, window functions, `DISTINCT` in
projection, `OFFSET`, `RETURNING`, `ALTER TABLE`, foreign keys/unique constraints/check
constraints, triggers, views, schemas, index creation, and `EXPLAIN`.

See [design.md](design.md) for storage, MVCC, and WAL details.
