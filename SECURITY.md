# Security policy

## Supported versions

The latest published release and the current `main` branch receive security
fixes. Older archives are not supported once a newer release exists.

## Reporting a vulnerability

Do not open a public issue. Use GitHub's private vulnerability reporting:

<https://github.com/TheNinoDev/Baka/security/advisories/new>

Include the BAKA version, the affected component, the impact, and the smallest
reproduction you can share. If the report involves a malicious script, describe
the behaviour instead of executing it on your host; BAKA's sandbox is the only
place a sample may run.

We aim to acknowledge a report within seven days and to publish an advisory with
the fix. Please give us time to ship a patch before disclosing it publicly.

## Scope

In scope: the parser, engine, sandbox, HTTP API, fetch client, desktop window,
Android package and release archives. Sandbox escape, host file or network access,
denial of service against the API, and supply-chain issues in a published archive
are priorities.

Out of scope: the correctness of a deobfuscation result; report that through the
obfuscation issue template. Also out of scope are vulnerabilities in a script
that BAKA analysed, and findings that require running untrusted code outside the
sandbox.
