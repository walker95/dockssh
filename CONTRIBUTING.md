# Contributing

## Workflow

- Work in a feature branch. Keep changes small and tested.
- Run before opening a pull request:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check   # requires cargo-deny
```

- Builds should run on the build node, not on a laptop, to keep local disk use low.
- Every new subcommand needs at least one `Examples:` line in its help. The test
  `help_examples_parse` checks that each example still parses.
- Behaviour changes need a test. Security-relevant changes also need an entry in
  the security tests described in PROJECT.md.

## Scope

Read [PROJECT.md](PROJECT.md) before proposing features. Non-goals are listed there.
