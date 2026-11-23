# Development workflow

After every code change, run the development build and launch the updated app so the user can inspect the actual result. Keep the app running for the user to review; do not stop after compilation or provide screenshots/demo output in place of launching it. Use the normal app with the user's configured clusters, and use demo mode only when the user explicitly requests it.

This workflow applies to every AI agent, coding harness, and tool working in this repository. It is required after each change, regardless of which agent or harness made the change. Do not ask the user whether to launch the app.

# UI design standard

All UI work must follow [docs/design.md](docs/design.md): use the shared controls in `src/ui/mod.rs`
(`Button`, `text_field`, `number_field`, `select`, `checkbox`) and the `size`, `space` and `radius`
scales; do not hand-size or restyle controls in a page. `cargo test --lib` (run in CI) enforces
this through `src/ui/design_rules.rs`. This applies to every AI agent and tool working in this repository.
