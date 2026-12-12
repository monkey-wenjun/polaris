# Contributing

Small project, no ceremony. A few things that keep it maintainable:

## Ground rules

* **One binary, no runtime deps.** Polaris is a single `polaris` executable
  plus plain files. Do not add a database, a queue, or a background daemon.
* **Files are the interface.** `library.toml` is the source of truth. A
  feature that cannot be described there, and replayed with `polaris menu
  render`, is probably in the wrong place.
* **CLI first.** Anything the service can do must be reachable from the
  command line with stable arguments, `--json` where useful, meaningful exit
  codes, and errors on stderr. No GUI-only paths.
* **ASCII menu text.** The iPXE console font has no CJK glyphs. `doctor`
  warns; do not add entries that need a fallback font.

## Before sending a patch

```bash
cargo fmt --all
cargo build --release
cargo test --release
```

If you touched the graphical menu:

```bash
rustup target add x86_64-unknown-uefi
cargo build --release --manifest-path boot/Cargo.toml --target x86_64-unknown-uefi
```

If you touched the menu renderer, include the rendered block from

```bash
polaris menu show
```

in the PR description — the layout is the product, and small spacing changes
are easier to review as text.

## Commit style

`area: what changed` — for example `menu: right-align the size column`,
`iso: support Joliet-only images`, `serve: answer Range requests`.
