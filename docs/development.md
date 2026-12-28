# 開発

```sh
pnpm --dir web install && pnpm --dir web test && pnpm --dir web build    # cargo の前に必要
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
swift test --package-path app
kusara validate    # 初回だけ cargo install kusara --version 0.5.1 --locked
cargo audit    # 初回だけ cargo install cargo-audit --locked
```

PR を作ると、GitHub Actions で同じ検査が動く。hanabotti は、検査が 1 つも無い PR を自動ではマージしない。

- `Test`: 画面、Rust、[docs/architecture/](architecture/README.md) の文書のつながり。すべての PR で、Linux で動く
- `App`: Swift。macOS でしか動かず、実行時間が Linux の 10 倍に数えられるので、`app/` を変えた PR だけで動く

`cargo audit` は、PR と関係のない脆弱性の公表でマージが止まるので、手元だけで動かす。`kusara touched <変えたファイル>` で、そのファイルを説明している文書が分かる。`kusara stale` は、説明が変わらない直しでも古いと出るので、CI では失敗にしない。

Rust、pnpm、kusara の版は `.github/workflows/test.yml` に固定してある。手元の版を上げたら、そこも直す。

## 作りの記録

いまの作りを図で説明した資料は [hanabotti の作り](architecture/README.md)。作り方を決めたときの記録は [docs/2026-12-22-concierge-design.md](2026-12-22-concierge-design.md)。連絡の一覧は [docs/2026-12-22-hanabotti-design.md](2026-12-22-hanabotti-design.md)。
