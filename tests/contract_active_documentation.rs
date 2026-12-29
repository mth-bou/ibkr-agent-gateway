//! Keep shipped guides and the source-checkout resume path navigable.
use std::path::Path;

#[test]
fn embedded_sdk_guides_use_the_same_silent_account_example() {
    let example = include_str!("../examples/embed_gateway.rs").trim();
    assert!(example.contains("gateway.list_accounts().await?"));
    for output in ["print!", "println!", "dbg!"] {
        assert!(
            !example.contains(output),
            "avoid logging broker data in the SDK example"
        );
    }
    for guide in [
        include_str!("../README.md"),
        include_str!("../docs/public-api.md"),
        include_str!("../docs/developer-guide.md"),
    ] {
        assert!(
            guide.contains(example),
            "embedded SDK example differs from its guide"
        );
    }
}

#[test]
fn shipped_guide_links_resolve() -> Result<(), Box<dyn std::error::Error>> {
    for document in [
        "docs/developer-guide.md",
        "docs/public-api.md",
        "docs/testing.md",
        "docs/production-readiness.md",
        "docs/broker-qualification.md",
        "docs/package-operations.md",
        "docs/scopes.md",
        "docs/paper-orders.md",
        "docs/paper-to-live.md",
        "docs/live-runbook.md",
        "docs/sidecar-relay.md",
        "docs/provider-compatibility.md",
        "docs/order-preview.md",
        "docs/bracket-orders.md",
        "docs/tools.md",
        "docs/remote-mcp-oauth.md",
        "docs/mcp-local.md",
    ] {
        check_links(document)?;
    }
    Ok(())
}

#[test]
fn roadmap_links_resolve_in_the_checkout() -> Result<(), Box<dyn std::error::Error>> {
    // Cargo packages ship docs but exclude specs and repository administration
    // files. Their navigation is checked only in a full source checkout.
    if !Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("specs/000-project-roadmap/plan.md")
        .is_file()
    {
        return Ok(());
    }
    for document in [
        "README.md",
        "CHANGELOG.md",
        "specs/000-project-roadmap/plan.md",
        "specs/000-project-roadmap/spec.md",
        "specs/000-project-roadmap/tasks.md",
        "specs/000-project-roadmap/quickstart.md",
        "specs/000-project-roadmap/contracts/feature-roadmap.md",
        "specs/010-correctness-readiness/spec.md",
        "specs/010-correctness-readiness/plan.md",
        "specs/010-correctness-readiness/tasks.md",
        "specs/011-sidecar-network-daemon/spec.md",
        "specs/011-sidecar-network-daemon/plan.md",
        "specs/011-sidecar-network-daemon/tasks.md",
        "specs/011-sidecar-network-daemon/validation.md",
        "specs/010-correctness-readiness/validation.md",
        "specs/012-provider-qualification/spec.md",
        "specs/012-provider-qualification/plan.md",
        "specs/012-provider-qualification/tasks.md",
        "specs/012-provider-qualification/validation.md",
        "specs/013-broker-paper-qualification/spec.md",
        "specs/013-broker-paper-qualification/plan.md",
        "specs/013-broker-paper-qualification/tasks.md",
        "specs/013-broker-paper-qualification/validation.md",
        "specs/014-package-operations/spec.md",
        "specs/014-package-operations/plan.md",
        "specs/014-package-operations/tasks.md",
        "specs/014-package-operations/validation.md",
        "specs/000-project-roadmap/contracts/provider-compatibility.md",
    ] {
        check_links(document)?;
    }
    Ok(())
}

fn check_links(document: &str) -> Result<(), Box<dyn std::error::Error>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(document);
    let content = std::fs::read_to_string(&path)?;
    let parent = path.parent().ok_or("documentation path has no parent")?;
    for link in content.split("](").skip(1) {
        let target = link.split(')').next().ok_or("missing link target")?;
        let target = target.split('#').next().ok_or("missing link path")?;
        if target.is_empty() || target.contains("://") || target.starts_with("mailto:") {
            continue;
        }
        if !parent.join(target).exists() {
            return Err(format!("{document}: broken local link {target}").into());
        }
    }
    Ok(())
}

#[test]
fn all_workflows_require_node_24_for_javascript_actions() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = Path::new(".github/workflows");
    if !dir.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if !matches!(
            path.extension().and_then(|ext| ext.to_str()),
            Some("yml" | "yaml")
        ) {
            continue;
        }
        let workflow = config::Config::builder()
            .add_source(config::File::from(path.clone()))
            .build()?;
        assert_eq!(
            workflow
                .get_bool("env.FORCE_JAVASCRIPT_ACTIONS_TO_NODE24")
                .ok(),
            Some(true),
            "{} must enforce Node 24, including when called as a reusable workflow",
            path.display()
        );
    }
    Ok(())
}

#[test]
fn ci_collects_all_test_binary_failures() -> Result<(), Box<dyn std::error::Error>> {
    let workflow = Path::new(".github/workflows/ci.yml");
    if !workflow.exists() {
        return Ok(());
    }
    let contents = std::fs::read_to_string(workflow)?;
    let commands = contents.lines().filter_map(|line| {
        let line = line.trim();
        line.strip_prefix("run: ")
            .unwrap_or(line)
            .strip_prefix("cargo test ")
    });
    let mut suites = 0;
    for command in commands {
        suites += 1;
        assert!(
            command
                .split_whitespace()
                .any(|arg| arg == "--no-fail-fast"),
            "CI would stop at the first failing test binary: {command}"
        );
    }
    assert!(suites >= 3, "expected internal, default and packaged tests");
    Ok(())
}

#[test]
fn coverage_exports_work_without_a_warm_cache() -> Result<(), Box<dyn std::error::Error>> {
    if !Path::new(".github/workflows").exists() {
        return Ok(());
    }
    for file in [".github/workflows/ci.yml", "docs/testing.md"] {
        let contents = std::fs::read_to_string(file)?;
        let (setup, command) = contents
            .split_once("cargo llvm-cov --locked")
            .ok_or("coverage missing")?;
        assert!(setup.contains("mkdir -p target/coverage"));
        assert!(command.contains("--output-path target/coverage/lcov.info --fail-under-lines 90"));
    }
    Ok(())
}

#[test]
fn publication_depends_on_reusable_validation_workflows() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = Path::new(".github/workflows");
    if !dir.exists() {
        return Ok(());
    }
    let release = std::fs::read_to_string(dir.join("release.yml"))?;
    let (checks, publish) = release
        .split_once("  publish-crates-io:")
        .ok_or("missing publish job")?;
    let docs = std::fs::read_to_string(dir.join("docs-build.yml"))?;
    assert!(!docs.contains("pages: write") && !docs.contains("id-token: write"));
    assert!(docs.contains("mdbook build") && docs.contains("default: false"));
    for name in ["ci", "security", "docs-build"] {
        assert!(checks.contains(&format!("uses: ./.github/workflows/{name}.yml")));
        assert!(
            std::fs::read_to_string(dir.join(format!("{name}.yml")))?.contains("  workflow_call:")
        );
    }
    assert!(
        publish
            .trim_start()
            .starts_with("needs: [checks, security, documentation]")
    );
    assert!(publish.contains("cargo publish --locked --dry-run"));
    Ok(())
}
