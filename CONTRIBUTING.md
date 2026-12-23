# Contributing to TauriCord

Thanks for helping make TauriCord faster and more reliable.

## Ground rules

- **Never modify Discord.** No injected scripts, no patched bundles,
  no unofficial APIs, no self-bot functionality, no token handling.
  Optimizations happen in the shell, the WebView configuration, the
  cache profile, and the TCPR transport — not inside Discord.
- **No custom cryptography.** TCPR uses the Noise protocol via the
  `snow` crate. Changes to the handshake or framing need a spec
  update in `docs/tcpr-spec.md` and tests.
- **Secure defaults.** The proxy server must stay safe to deploy
  as-is: no default secret, destination allowlist on, bounded
  resources.
- **Measured claims only.** Performance changes come with numbers
  (see `docs/benchmarking.md`), not adjectives.

## Development

```bash
cargo test --release            # portable crates, any platform
cargo build --release -p tauricord-desktop   # needs WebView dev libs
```

Linux desktop dependencies and full instructions are in
`docs/installation.md`.

## Pull requests

- Keep changes focused; explain the *why* in the PR description.
- Add or update tests for protocol, transport, and proxy behavior.
- Run `cargo fmt` and `cargo clippy` on the crates you touched.
- Update the README/docs when behavior or configuration changes.
