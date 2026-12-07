# Security Policy

## Local WebUI Binding

By default, `miniprinters serve` binds to `127.0.0.1:3000` (localhost only). The WebUI does not implement user authentication; if you bind to a non-loopback interface (e.g. `--host 0.0.0.0`), restrict access to trusted networks or place it behind an authenticating reverse proxy.

## Reporting a Vulnerability

If you discover a security issue, please report it privately via GitHub Security Advisories (or by contacting the maintainer directly) rather than opening a public issue. Include steps to reproduce and the affected version/commit.
