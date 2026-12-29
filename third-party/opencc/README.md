# OpenCC

`src/core/text/encoding/zh_table.rs` is based on `STCharacters.txt` and
`TSCharacters.txt` from [OpenCC](https://github.com/BYVoid/OpenCC), licensed
under the Apache License 2.0. The single-character mappings were filtered,
corrected and supplemented to match `LCMapStringEx` (`zh-CN`); identity pairs
are omitted. Taiwan search variants are handled separately.

On Windows, `cargo test --locked --lib chinese_table_matches_windows` compares
both directions one Unicode scalar at a time, including absent keys. A change
in Windows locale data should be reviewed before updating the tables.
