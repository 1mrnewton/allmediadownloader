# allmedia-extractors

Site extractors for [`allmedia-extract`](../allmedia-extract). Each one is
written from scratch; how a site works is recorded in
[`docs/extractors/<site>.md`](../../docs/extractors).

| Site | Extractor | Notes |
|---|---|---|
| TikTok | `tiktok` | Videos and short links. Photo posts and profiles not yet. |

```rust
use allmedia_extractors::registry;

let registry = registry(); // every site here, plus the generic fallback
```

Offline tests run with `cargo test`. Tests against the live sites are
ignored by default:

```sh
cargo test -p allmedia-extractors -- --ignored
```
