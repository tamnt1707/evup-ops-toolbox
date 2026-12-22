# Changelog

All notable changes to this project are written here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.5.0] - 2026-12-22

### Added

- An MCP server, `ops-toolbox-mcp`, so coding agents can read what the app reads: Cloudflare (including Worker logs and stack traces, with secrets masked), AWS profiles, Kubernetes contexts and tunnels. It changes nothing.
- Cloudflare Workers: the databases, namespaces, buckets, Durable Objects and Workers each one is bound to, and the names of its variables and secrets (never their values).
- Cloudflare D1, KV, R2, Queues and Durable Objects: which Workers use a resource.
- Cloudflare domains: response codes (2xx to 5xx) and server errors per day, for all domains and for each one.

## [0.4.0] - 2026-12-18

### Added

- A theme button next to the language: follow the system, light or dark, shown as an icon.

### Changed

- Select boxes follow the look of the app instead of the system style, in light and dark.
- The language is picked from a list.

## [0.3.0] - 2026-12-18

### Added

- Cloudflare: every service tab compares its resources (size, rows, requests, CPU time, errors), with charts that fit the data: curves over time, rings for shares, a stacked line for request outcomes.
- Cloudflare D1: the queries that read the most rows, with calls, rows per call and duration.
- Cloudflare Workers: median and p99 CPU time, and why requests did not succeed.

### Fixed

- The Cloudflare connect form no longer says `cf` cannot list tunnels, and names the Billing permission the plan card needs.
- Durable Objects errors read through Wrangler or an API token no longer count clients that disconnected.

## [0.2.0] - 2026-12-18

### Added

- Cloudflare: click a resource on any tab to see its details and its own 7-day charts.
- Cloudflare: a Durable Objects tab.
- Cloudflare: the overview shows the Workers plan and how much of its included amounts is used.

### Fixed

- Cloudflare figures read through the `cf` login were too high, D1 by more than ten times, because samples were weighted twice. This affects 0.1.0.
- Cloudflare tunnels are now listed with the `cf` login.
- D1 databases no longer show "0 tables".

## [0.1.0] - 2026-12-18

First release.

### Added

- AWS profiles: status checks, add, rename and delete, default profile.
- EKS and Kubernetes: scan clusters, set the default context.
- Port-forward tunnels through `kubectl` and AWS SSM.
- Cloudflare (read-only) with an API token, Wrangler or `cf`, with charts.
- English and Vietnamese interface.
- Builds for macOS and Linux, x86_64 and arm64.
