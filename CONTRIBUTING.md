# Contributing to ibkr-agent-gateway

Keep local defaults conservative, preserve scoped access and protect broker
data. Review the [safety model](docs/production-readiness.md) before changing
an order workflow. Report vulnerabilities privately through [SECURITY.md](SECURITY.md).

## Project layout

The CLI and Rust library share one Cargo package. Start with the
[architecture guide](docs/developer-guide.md) and [public API](docs/public-api.md).

## Dev environment

Use the Rust toolchain pinned in `rust-toolchain.toml`, including rustfmt and
Clippy. The package builds bundled SQLite with a native compiler. Follow
[install and run](docs/developer-guide.md#install-and-run) to check the embedded
demo without broker credentials.

## Quality gates

Follow [Testing](docs/testing.md) for the complete commands, prerequisites and
reports. Run formatting, strict Clippy, both test suites, global line coverage,
documentation checks and dependency audit before opening a PR. The coverage
floor is 90% across the workspace with `unstable-internal-test-support`.
Keep every source path in scope.

The workspace forbids unsafe code. Use typed errors and explicit control flow.
Keep `unwrap()`, `expect()`, `panic!()`, `todo!()` and `dbg!()` out of production code.

## Testing expectations

Add a regression test for each behavior fix. Use synthetic data only.

| Change | Evidence to include |
|--------|---------------------|
| Client Portal adapter | HTTP contract with fixtures or a mock server |
| MCP tool | Schema, scope and capability filtering, direct calls and audit |
| Order workflow | Approvals, idempotency, risk and applicable live gates, including refusals |
| Persistence or concurrency | Restart, contention and failure cases using isolated databases |
| Security boundary | Redaction or replay regression with synthetic markers |

## Commits

Use a separate signed [Conventional Commit](https://www.conventionalcommits.org/)
for each correction. Keep the summary lowercase and in the present tense.

```text
fix(orders): bind the approval to its preview
```

Explain the reason in the body when useful. Wrap at 80 columns. Link related
issues with `Fixes #123` or `Refs #456`. Omit AI attribution trailers.

## Pull requests

1. Branch from `master`. Keep unrelated changes separate and rebase to
   preserve linear history. Verify commit signatures after rebasing.
2. Update [the changelog](CHANGELOG.md) under `[Unreleased]` for user-visible,
   scope or public API changes. Update affected guides and examples.
3. Complete the [PR template](.github/pull_request_template.md) with the test
   plan, safety checklist and related issues. Distinguish local checks from
   remote CI, broker sessions, provider sessions and deployment tests.
4. Check the CI, security and applicable documentation workflows before merge.

## Release workflow

Maintainers prepare each version through a release PR.

1. Update `Cargo.toml`, refresh `Cargo.lock` with `cargo check` and move the
   release notes under `## [X.Y.Z] - YYYY-MM-DD` with the comparison link.
2. Verify the package with `cargo publish --dry-run --locked`. Commit as
   `chore(release): vX.Y.Z` and merge the reviewed change into `master`.
3. Fetch `origin/master`. Create an annotated `vX.Y.Z` tag on the verified
   release commit and push that tag. Use a new version for corrections.
4. The [release workflow](.github/workflows/release.yml) runs CI, security
   and documentation checks. It checks ancestry, version and release notes,
   performs a dry run and publishes to crates.io. The `crates-io` environment
   may require approval. GitHub Release creation follows publication.
5. Verify the crate and GitHub release independently.

## Documentation

Keep usage and operational instructions in [docs](docs/README.md) and API
contracts in public rustdoc. Separate dated results from general instructions.
Preserve shipped specifications under `specs/` as historical records. Add a
new numbered specification when a design changes.

## License

Contributors confirm the right to submit their changes under the project's
[MIT License](LICENSE).
