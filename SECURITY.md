# Security Policy

HomeCode is a local-first coding agent intended for supervised use. We take security reports seriously, especially issues that can escape the Linux Bash sandbox, bypass the local-first privacy policy, expose credentials or local data, or execute untrusted repository content unexpectedly.

## Reporting a vulnerability

Please report vulnerabilities privately through GitHub Security Advisories for this repository:

https://github.com/AlexanderKyng/homecode/security/advisories/new

Do not open a public issue, discussion, or pull request for an undisclosed vulnerability.

Include as much detail as you can:

- affected version or commit;
- operating system and relevant environment details;
- clear reproduction steps or a proof of concept;
- expected and actual behaviour;
- impact assessment, including whether user interaction is required;
- any suggested mitigation.

Please avoid including real secrets, credentials, or private repository contents in the report. Use synthetic examples where possible.

## Supported versions

Security fixes are applied to the `master` branch and the latest published release. Older versions are not guaranteed to receive backports.

## Security model and scope

HomeCode's default posture is:

- loopback-only inference endpoints (`localhost`, `127.0.0.0/8`, `::1`);
- Bash confined by Bubblewrap, namespaces, seccomp, resource limits, and an ephemeral workspace overlay on Linux;
- outbound network tools, remote providers, MCP servers, and companion processes disabled unless explicitly enabled in trusted user configuration;
- untrusted repository configuration prevented from changing providers, permissions, privacy settings, executable integrations, or interpolating host environment and files.

Reports about bypasses of these boundaries are in scope. Issues in third-party dependencies should also be reported upstream and noted here if they affect HomeCode users. Reports about intentionally enabling remote providers or external integrations are generally configuration choices rather than vulnerabilities.

## Response

We aim to acknowledge reports promptly and coordinate disclosure after a fix is available. This is a community project maintained on a best-effort basis, so no fixed response timeline is guaranteed.
