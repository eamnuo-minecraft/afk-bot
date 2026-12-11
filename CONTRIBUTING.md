# Contributing to afk-bot

This workspace maintains a network-only Minecraft AFK client. Changes should support account management, authentication, connection lifecycle, or required protocol handling.

## Development

Use stable Rust with edition 2024 support. Python 3 and a JDK are needed only when regenerating protocol data:

```sh
python tools/fetch_vanilla.py 26.3
python tools/gen_packet_ids.py 26.3
```

Check protocol behavior against the matching vanilla implementation. Never commit Mojang source or jars under `vanilla/`. Preserve framing, encryption, compression, required responses, and bounded handling of discarded gameplay payloads.

## Validation

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
cargo build --release -p rapidbot-afk --locked
```

Test Windows GUI changes on Windows. Add focused regression coverage for changed behavior. Local TCP/HTTP tests must not need real credentials. Report live-server and Microsoft sign-in checks separately from automated tests.

Run `graphify update .` after code changes, as described in AGENTS.md.

## Reporting bugs

Include the Minecraft/server versions, steps to reproduce, and relevant logs with tokens and account secrets removed. Follow the [Code of Conduct](CODE_OF_CONDUCT.md), and test only on servers where you have permission.

Contributions are accepted under the project's [MIT licence](LICENSE).
