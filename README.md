# Deck

A single-company Slack replacement demonstration project, written in Rust.

Deck is an experimental internal chat and collaboration system designed for one company (roughly 100–1,000 people, with headroom to grow). It aims to cover the day-to-day features that matter inside a single organization—channels, DMs, threads, reactions, search, file sharing, and a usable interface—while remaining self-hosted and free of per-seat pricing.

**Key design points**
- Single-company model (not multi-tenant SaaS).
- Every user automatically belongs to the core company-wide channel/team and can also belong to any number of additional teams or channels.
- Attractive, modern UI rather than bare terminal-style text.
- Built primarily in Rust.
- Demonstration of agent-assisted development (local LLM + agent harness with a human in the design and feedback loop).

> **Important:** This is a demonstration / experimental project. See the [Disclaimer](DISCLAIMER.md).

## Status

Early. Research and architecture phase. No production-ready binary yet.

## Rule for demonstration projects

Any project intended for a public repository must be fully self-contained and free of personal, local, or environment-specific information.

- The committed code, configuration files, examples, and documentation must **not** contain:
  - Passwords, API keys, tokens, or secrets of any kind
  - Personal information (names, emails, usernames tied to a real person, etc.)
  - Network addresses of any kind (LAN IPs, public IPs, Tailscale IPs, hostnames, etc.)
  - Local file paths, directory structures, or machine-specific paths
  - Any other data unique to a particular computer, network, or person

- All such information must be supplied at runtime or setup time and stored only on the machine that is actually running the software (via a local config file, environment variables, a setup wizard, or a database created on first run and never committed).

- The repository must include a clear setup mechanism so a new user can provide their own values without modifying the committed source.

This rule applies to every demonstration, proof-of-concept, or teaching project that will be made public.

## License

This project is licensed under the [Creative Commons Attribution-NonCommercial-ShareAlike 4.0 International License](LICENSE.md) (CC BY-NC-SA 4.0).

## Disclaimer

See [DISCLAIMER.md](DISCLAIMER.md) for important information about use of this software.
