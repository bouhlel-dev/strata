# Strata

Strata は、Rust でゼロから実装するリレーショナルデータベースエンジン（ミニ PostgreSQL）です。ストレージエンジン、SQL パーサー、エグゼキューター、WAL、MVCC はこのリポジトリで実装しています。PostgreSQL と SQLite はテスト用の参照オラクルとしてのみ使用します。

> 状態: マイルストーン 1〜5b および 6 の一部を実装済み。実際に対応する範囲は [README.md](README.md)、[docs/design.md](docs/design.md)、[docs/sql-reference.md](docs/sql-reference.md) に正直に記載しています。

## 現在動作するもの

- フォールト注入ファイル層（`faultfs`）：torn write、部分 fsync、エラー注入
- 8KB 固定サイズのスロット式ディスクページ（CRC32C チェックサム・LSN 付き）
- clock 退避と pin カウント付きバッファプール
- WAL 用のページ before/after イメージを返すヒープファイル
- プロパティテスト付き B+tree（SQL エグゼキューターには未接続）
- ARIES-lite リカバリ（勝者 REDO／敗者 UNDO）とクラッシュハーネス
- MVCC 行バージョン（`xmin`/`xmax`）、`BEGIN`/`COMMIT`/`ROLLBACK`、可視性判定、WAL 記録付き DML
- SQL: `CREATE/DROP TABLE`, `INSERT`, `SELECT`（結合、`GROUP BY`、`HAVING`、`ORDER BY`、`LIMIT`、非再帰 CTE、サブクエリ、`UNION`/`INTERSECT`/`EXCEPT`）、`DELETE`, `UPDATE`

## 既知の制限

セーブポイントの行単位ロールバック、スナップショット書き込み競合検出、永続トランザクション状態表は未実装です。相関サブクエリ、ウィンドウ関数、オプティマイザ／EXPLAIN、pgwire、レプリケーション／バックアップ／PITR、コンソールも未実装です。

## クイックスタート

```bash
cargo test -p faultfs -p storage -p btree -p wal -p txn -p sql -p catalog -p executor
```

完全なロードマップは [README.md](README.md) を参照してください。
