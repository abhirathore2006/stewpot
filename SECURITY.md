# Security policy

Stewpot runs model-directed code on your machine, so we treat security reports as the
highest priority.

## Reporting a vulnerability

Please report privately through GitHub's **Report a vulnerability** button on this
repository's Security tab. Do not open a public issue.

Include what you found, how to reproduce it, and the impact you expect. We aim to
acknowledge within 3 working days and to agree a disclosure date with you.

## Scope

In scope: escaping the policy pipeline or the deny list, sandbox escapes, authentication
or scope bypasses in any transport, reading another owner's sessions, secret leakage to
clients or models, and log tampering that goes undetected.

The accepted limits listed in [docs/threat-model.md](docs/threat-model.md#known-holes-and-limits)
are known, but reports that show they are worse than described are welcome.

## Supported versions

Stewpot is pre-1.0. Only the latest `main` receives fixes.
