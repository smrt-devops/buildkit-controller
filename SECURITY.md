# Security policy

## Supported versions

Only the latest release receives security fixes.

## Reporting a vulnerability

Do not open a public issue. Email security@smrt-devops.net with the affected version, steps to reproduce, the impact, and a proof of concept if you have one. We reply within 48 hours and send a status update within 7 days. When the fix ships, we publish an advisory and credit you unless you ask us not to.

## The security model

The [security model](docs/explanation/security-model.md) describes the trust boundaries, what the controller protects, and what the operator is responsible for, such as pool access rules, who may write the cache, and the CA Secret. Read it before you report, so you know which behavior is by design.
