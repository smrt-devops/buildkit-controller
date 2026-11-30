# Security policy

## Supported versions

Only the latest release receives security fixes.

## Reporting a vulnerability

Do not open a public issue. Email security@smrt-devops.net with the affected version, steps to reproduce, the impact, and a proof of concept if you have one. We reply within 48 hours and send a status update within 7 days. When the fix ships, we publish an advisory and credit you unless you ask us not to.

## The security model

The [security model](docs/explanation/security-model.md) describes the trust boundaries, what the controller protects, and what the operator is responsible for, such as pool access rules, who may write the cache, and the CA Secret. Read it before you report, so you know which behavior is by design.

## What protects releases

The `gate` job in `release.yml` requires the tag commit to be on `main` and its checks to pass. It runs inside the workflow it protects, so a `v*` tag on a branch commit whose `release.yml` lacks the gate would get the same signing identity. The control that stops this is the repository's tag ruleset, which restricts creating `v*` tags to administrators.

Verifiers should not rely on the gate alone. Check the signature against a tag push of this workflow (`--certificate-github-workflow-trigger push` and `--certificate-github-workflow-ref refs/tags/<tag>` for cosign, `--signer-workflow` and `--source-ref` for `gh attestation verify`) and check that the source commit is on `main`. [Verify a release](docs/install/install.md#verify-a-release) has the commands.
