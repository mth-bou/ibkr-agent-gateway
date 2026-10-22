# Tasks: R054 provider qualification preparation

## Delivered locally

- [X] P001 Reproduce and fix issuer-vs-discovery-document metadata and incorrect issuer `jwks_uri`.
- [X] P002 Reproduce and fix absolute path-aware OAuth challenges; preserve root metadata alias and ignore untrusted request-host headers.
- [X] P003 Reproduce and fix unauthenticated discovery attempting JWKS before a 401; preserve denial audit and audit-failure refusal.
- [X] P004 Reproduce silent default-config selection and fix explicit `--config` in all stdio profiles.
- [X] P005 Supply native Continue YAML/JSON-import and public-client Cursor OAuth templates with executable contracts.
- [X] P006 Exercise real stdio and production HTTP listener using the independent official MCP Rust SDK, with RS256 and schema/scope checks.
- [X] P007 Add an optional bounded HTTPS/OAuth deployment diagnostic with no provider calls or external qualification claims.
- [X] P008 Independently review diagnostic security/proof; reproduce and fix malformed-token-only negative testing and incorrect remote version attribution.
- [X] P009 Pass formatting, strict Clippy, default tests, full instrumented suite >=90% global coverage, docs/book, audit and package gates.
- [X] P010 Reconcile final documentation and record measured evidence in [validation.md](validation.md).

## Pending actual client sessions

- [ ] P011 Actual OpenAI MCP connector session against configured HTTPS/OAuth test infrastructure.
- [ ] P012 Actual Anthropic MCP connector session against configured HTTPS/OAuth test infrastructure.
- [ ] P013 Actual Cursor application session over local stdio; record any remote mode separately.
- [ ] P014 Actual Continue application session over local stdio; verify client support before claiming a remote interactive OAuth mode.
- [ ] P015 Record exact versions/transport/time/correlated results and denial evidence; only then close R054.

The crate preserves embedded SDK, local CLI/stdio, secured remote HTTP/OAuth and
optional sidecar read usage. Consumers choose their topology and issuer. A
permanent maintainer-operated service is not required; remote qualification can
use temporary or explicitly authorized operator infrastructure. Preparation
makes no OpenAI calls. P011–P015 remain unverified; local protocol completion
must not check these boxes or R054. See [spec.md](spec.md), [plan.md](plan.md) and
[provider compatibility](../../docs/provider-compatibility.md).
