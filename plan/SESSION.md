# Session

```text
task: B8
goal: Separate chief in the stream list and color started lines

steps:
  [ ] add chief divider and started palette color

now: add chief divider and started palette color
blocked: nothing
run: cargo test --workspace --lib --tests B8
resume: edit app/src/tui.rs render_streams and Palette started
```
