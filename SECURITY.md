# Security Policy

## Supported versions

Factory is a prototype without numbered releases. Security fixes go to the
`main` branch, and only its latest commit is supported. Please update before
reporting: `factory-daemon --version` prints the commit yours was built from.

## Reporting a vulnerability

**Please do not open a public issue for security problems.**

Report privately through one of these channels:

1. **GitHub private vulnerability reporting** (preferred):
   [Report a vulnerability](https://github.com/ingo-eichhorst/factory/security/advisories/new)
2. **Email**: git@ingo-eichhorst.de with the subject line `[Factory security]`

Include as much of the following as you can:

- A description of the issue and its impact
- The output of `factory-daemon --version`, and your operating system
- Reproduction steps or a proof of concept
- The daemon's log lines around it. Remove tokens and private content first.
- Whether the issue is already public

## What to expect

- **Acknowledgement** within 3 business days.
- **Triage and severity assessment** within 7 days.
- **Fix timeline** communicated once the issue is understood.
- **Credit** in the advisory if you would like it. Tell us how you want to be
  named.

Please give us a reasonable window to ship a fix before you publish anything.
We will coordinate the timing with you. Once a fix is on `main`, we publish the
issue as a GitHub Security Advisory.

## Scope

In scope:

- The daemon and its HTTP interface: the login, its cookie, the check where a
  request comes from, the WebSockets, and the routes that take an agent's token
- The control socket, and the rights of the files under `.factory/`
- The `openshell` sandbox: a way for a run to get out of the policy its agent
  declares, or to reach a credential the policy withholds
- Published pages: a way out of their sandbox, or to the network
- Secrets, tokens or passwords that end up in a journal, a log or a backup
- Encrypted backups, and the scripts in `scripts/`

Out of scope:

- An agent **without** the `openshell` sandbox doing something its role does not
  allow. It runs with the rights of the account that runs Factory and can use the
  control socket like a person. Roles keep an agent that follows its
  instructions inside its job; they are not a security boundary.
- Attacks that need a program already running under that account
- Vulnerabilities in the coding agents, herdr or OpenShell themselves. Please
  report those to their projects, unless Factory's use of them is the problem.
- Social engineering and physical access
- Findings of automated scanners without a demonstrated impact

## Secure by default

A new instance listens on this machine only. Without a password, no browser gets
in that asks for it under another name. To reach it from another device, set a
password with `factory login set-password` and put https in front of it. The
README describes what the login protects against, and what it does not.

Thank you for helping to keep Factory's users safe.
