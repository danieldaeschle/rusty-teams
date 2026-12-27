---
status: accepted
date: 2026-12-27
superseded-by:
---

# ADR 0104: Optional reverse-proxy host for the local MCP server

## Context

Users running Rusty Teams on an always-on machine want to reach its local MCP server through their own reverse proxy (such as Cloudflare Tunnel, Tailscale Serve, Caddy, or nginx) over a public hostname ([#690](https://github.com/danieldaeschle/rusty-teams/issues/690)). Today the server rejects any `Host` or `Origin` other than `127.0.0.1:<port>` and `localhost:<port>`.

## Decision

Add an optional **Proxy host** setting (`allowed_host: Option<String>`) in **Settings > MCP and CLI**, off (`None`) by default.

- **Exact hostname, no wildcards:** Only one normalized hostname (no `*`, path, query, userinfo, or whitespace) is accepted.
- **MCP only:** The host counts for `/mcp`. The route of the `teams` command, which can also quit the app or change its settings, answers only on this computer.
- **`https` only:** An `Origin` without encryption is refused.
- **Not scriptable:** The setting cannot be read or changed through the `teams` CLI or MCP tools.
- **Loopback & token stay required:** The server continues to bind `127.0.0.1` and require the bearer token on every request; `Host` and `Origin` checks still reject all other hosts and origins to protect against browser-based DNS rebinding and CSRF.

## Consequences

- Reverse proxies on the same host can forward traffic with the configured public `Host` header without exposing the server on `0.0.0.0`.
- Whoever holds the bearer token can use every right that is on in the settings from outside, not only read. The settings page says so.
