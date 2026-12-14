# Contributing

- Open an issue before a large change, so the approach can be agreed first.
- Keep changes small, and add a test for any change in behaviour.
- Run these before opening a pull request:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check   # requires cargo-deny
```

- The SSH integration tests run only when `DOCKSSH_TEST_SSH=user@host:port` and
  `DOCKSSH_TEST_KEY=/path/to/key` point at a host you control.
- Every subcommand needs at least one `Examples:` line in its help. The test
  `help_examples_parse` checks that each example still parses.
- Report security problems privately, as described in [SECURITY.md](SECURITY.md).
