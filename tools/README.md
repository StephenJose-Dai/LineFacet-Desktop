# 桌面端文案多语言生成脚本

`gen_i18n_rs.py` 扫描 `app/src` 下的 Rust 字符串字面量，用 OpenCC（`s2t`）生成繁体词表、
简→繁逐字兜底表和英文骨架到 `app/src/i18n/`（`tw.tsv` / `tw_chars.tsv` / `en.tsv`，由 i18n.rs 用 `include_str!` 内嵌）。
含 `{`/`}` 的 format! 模板会被跳过（需在代码里把中文片段拆成 `tr("...")` 再由脚本收录）。英文为人工翻译，脚本保留已填值。

```bash
pip install opencc-python-reimplemented --break-system-packages
python3 -I tools/gen_i18n_rs.py app/src app/src/i18n
```
