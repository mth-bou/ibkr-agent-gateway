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

- [X] P016 Accept standard Bearer scheme casing and SP separation; verify RS256 authorization and invalid-token denials.
- [X] P017 Pass audit credentials through explicit client secret references; exercise profiles with a filtered child environment.
- [X] P018 Record actual Cursor CLI discovery of the five health tools; full tool-call qualification remains P013.

## Pending actual client sessions

- [ ] P011 Actual OpenAI MCP connector session against configured HTTPS/OAuth test infrastructure.
- [ ] P012 Actual Anthropic MCP connector session against configured HTTPS/OAuth test infrastructure.
- [ ] P013 Actual Cursor health call and scope-denial session over stdio; CLI discovery is recorded in [evidence](evidence/cursor-cli-discovery.json). Qualify IDE and remote modes separately.
- [ ] P014 Actual Continue application session over local stdio; verify client support before claiming a remote interactive OAuth mode.
- [ ] P015 Record exact versions/transport/time/correlated results and denial evidence; only then close R054.

P011–P015 remain unverified. Local stdio qualification requires no OAuth;
remote qualification requires an accessible HTTPS/OAuth test service.
Local protocol tests do not complete these tasks or R054. See [spec.md](spec.md), [plan.md](plan.md) and
[provider compatibility](../../docs/provider-compatibility.md).
