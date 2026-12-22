# Ops Toolbox

A small native app for macOS and Linux for everyday DevOps chores, written in Rust with [Slint](https://slint.dev). No Electron, no web view.

## Features

**AWS profiles**
- Lists the profiles in `~/.aws/config` with their login status, and logs in again from the app.
- Sets the profile used by new terminals through an env file.
- Adds (SSO or access key), renames and deletes profiles. Both AWS files are backed up to `*.ops-bak` before any change.

**Kubernetes**
- Shows the contexts in your kubeconfig, flags EKS and production ones, and sets the default context.
- Only the `current-context` line is rewritten; the rest of the file is left byte for byte.

**Tunnels** (port forwards live on the Kubernetes page, SSM tunnels on the AWS page)
- `kubectl port-forward` to a service or pod.
- AWS SSM port forwarding to an RDS database (or any host) through an EC2 bastion.
- Namespaces, services, pods, instances and databases are scanned for you (read-only) and picked from lists.

**Cloudflare (read-only)**
- Dashboard for the last 24 hours, 7 days or 30 days: Worker requests and errors, domain traffic, R2 storage.
- Worker logs with errors, exceptions and stack traces, filtered by Worker or text; secrets, emails and addresses are masked. Logs reach back 7 days at most.
- A Worker lists its latest deployments. A domain shows how long its certificates still have, and what the security rules blocked or challenged, with the most targeted paths.
- One tab per service (domains, Workers, Pages, D1, R2, KV, Queues, Durable Objects, Tunnels), each with charts that compare its resources. A Worker shows what it is bound to (names only, never secret values), a resource shows which Workers use it, and domains show their response codes.
- The overview shows the Workers plan and how much of its included amounts is used. The figures are summed from analytics, so they are estimates, not the bill.
- A database also lists its heaviest queries; a Worker shows its CPU time and why requests failed.
- Click a resource for its details (for a domain, also its DNS records) and its own charts. A tab is fetched when you open it; Refresh fetches again.

**Agents (MCP)**
- `ops-toolbox-mcp` lets coding agents read what the app reads, to find out why something fails. It changes nothing. See [Use it from a coding agent](#use-it-from-a-coding-agent).

**Languages:** English (default) and Vietnamese, switched from the sidebar.

**Theme:** follows the system, or light or dark, switched with the icon button next to the language.

## Install

Download from [Releases](https://github.com/tamnt1707/evup-ops-toolbox/releases); there is no installer. Versions follow [Semantic Versioning](https://semver.org).

| File | System |
|---|---|
| `…-macos-arm64.zip` | Mac with Apple Silicon |
| `…-macos-x64.zip` | Intel Mac |
| `…-linux-x64.tar.gz` | Linux x86-64 |
| `…-linux-arm64.tar.gz` | Linux ARM64 |

`SHA256SUMS` in the release lists the checksums. The commands below use version 0.1.0; change it to the one you want.

### macOS

On an Intel Mac, replace `arm64` with `x64`.

```bash
cd ~/Downloads
curl -LO https://github.com/tamnt1707/evup-ops-toolbox/releases/download/v0.1.0/ops-toolbox-0.1.0-macos-arm64.zip
unzip ops-toolbox-0.1.0-macos-arm64.zip
cp -R "ops-toolbox-0.1.0-macos-arm64/Ops Toolbox.app" /Applications/
```

The app is not notarized, so macOS blocks it until the quarantine flag is removed:

```bash
xattr -dr com.apple.quarantine "/Applications/Ops Toolbox.app"
open "/Applications/Ops Toolbox.app"
```

### Linux

Built on Ubuntu 22.04, so it needs that or newer. On an ARM machine, replace `x64` with `arm64`.

```bash
curl -LO https://github.com/tamnt1707/evup-ops-toolbox/releases/download/v0.1.0/ops-toolbox-0.1.0-linux-x64.tar.gz
tar -xzf ops-toolbox-0.1.0-linux-x64.tar.gz
install -Dm755 ops-toolbox-0.1.0-linux-x64/ops-toolbox ~/.local/bin/ops-toolbox
~/.local/bin/ops-toolbox
```

If it does not start because a library is missing (Ubuntu/Debian names):

```bash
sudo apt install libfontconfig1 libxkbcommon0 libxkbcommon-x11-0 libwayland-client0
```

The Cloudflare token is kept in `~/.config/ops-toolbox/cloudflare-token` (readable only by you) instead of a keychain.

### Update and remove

To update, download the new version and copy it over the old one; settings in `~/.config/ops-toolbox/` are kept. To remove, delete the app (or the binary) and that folder. On macOS a saved Cloudflare token stays in the Keychain: use **Remove token** in the app first.

## Requirements

The app runs the tools already on your computer, so install the ones for the features you use:

| Feature | Needs |
|---|---|
| AWS profiles | [AWS CLI v2](https://docs.aws.amazon.com/cli/latest/userguide/getting-started-install.html) |
| SSM tunnels | AWS CLI v2 and [`session-manager-plugin`](https://docs.aws.amazon.com/systems-manager/latest/userguide/session-manager-working-with-install-plugin.html) (macOS: `brew install --cask session-manager-plugin`) |
| Kubernetes and port forwards | `kubectl` |
| Cloudflare | nothing with an API token; otherwise `wrangler` or `cf` |

Building from source also needs a recent stable Rust toolchain; on Linux, `libfontconfig1-dev`, `libxkbcommon-dev` and `libwayland-dev` as well.

## Build and run

Run from source:

```bash
cargo run -p ops-gui
```

Build `target/bundle/Ops Toolbox.app` (unsigned):

```bash
cargo xtask bundle
```

## Use the selected AWS profile in your terminal

Add this line to `~/.zshrc`:

```sh
source "$HOME/.config/ops-toolbox/env"
```

The app writes `AWS_PROFILE` to that file. Terminals that are already open keep their old value.

## Use it from a coding agent

The app ships an [MCP](https://modelcontextprotocol.io) server over stdio. Connect Cloudflare in the app first; the server uses the same login and files.

```sh
claude mcp add --scope user ops-toolbox -- "/Applications/Ops Toolbox.app/Contents/MacOS/ops-toolbox-mcp"
```

On Linux, point the agent at the `ops-toolbox-mcp` file from the archive.

| Tool | What it reads |
|---|---|
| `cloudflare_overview`, `cloudflare_list`, `cloudflare_resource` | Plan use, resources, charts, health, bindings, heavy D1 queries, DNS, response codes |
| `cloudflare_worker_logs` | Errors, exceptions and stack traces of the last 1 to 168 hours |
| `aws_profiles`, `aws_check_profile` | Profile names and whether one is logged in |
| `kube_contexts`, `tunnels` | Contexts, and saved tunnels with their local port |

- Every tool only reads. Nothing can be changed, deployed or deleted, and no token or AWS key is returned.
- What the tools return goes to the agent's model provider. That includes logs: only a fixed set of fields is kept, and tokens, emails, IP addresses and URL queries are masked, but a Worker that logs personal data in free text can still expose it.
- Logs need the `cf` login or an API token; Cloudflare refuses them to Wrangler's login.

## Cloudflare token

Create a **Custom Token** at <https://dash.cloudflare.com/profile/api-tokens> with *Read* permissions only:

| Scope   | Permissions |
|---------|-------------|
| Account | Account Settings, Account Analytics, Billing, Workers Scripts, Cloudflare Pages, D1, Workers R2 Storage, Workers KV Storage, Queues, Cloudflare Tunnel, Workers Observability (logs) |
| Zone    | Zone, DNS, Analytics, SSL and Certificates |

Paste it into the Cloudflare page. It is stored in the macOS Keychain, never in a file. Do not use the Global API Key. A missing permission only affects the part of the page that needs it.

### Or use a command line login

Instead of a token you can connect with [Wrangler](https://developers.cloudflare.com/workers/wrangler/) or the newer [Cloudflare CLI (`cf`)](https://developers.cloudflare.com/cf/). The tool must be installed (`npm install --global wrangler` or `npm install --global cf`; the app offers to run that for you). An existing login is reused; otherwise your browser opens.

| | Token | Wrangler | cf |
|---|---|---|---|
| Resource lists | yes | what the login allows | yes, except Tunnels |
| Charts | yes | what the login allows | yes, through `cf analytics sql` |

These logins can also write to your account. The app only reads with them.

## What the app touches

| Path | Access |
|------|--------|
| `~/.aws/config`, `~/.aws/credentials` | read; written only when you add, rename or delete a profile |
| kubeconfig (`$KUBECONFIG` or `~/.kube/config`) | read; `current-context` written when you set a default |
| `~/.config/ops-toolbox/` | env file, saved tunnels, UI language, theme |
| Keychain | the Cloudflare token |
| `wrangler` / `cf` | only when you connect with them: `list` commands, `auth` token/status/login |

Secrets in `~/.aws/credentials` are never stored or displayed by the app.

## Project layout

```
crates/core        shared errors, command runner, atomic writes, i18n
crates/aws         profiles, login, resource scans, profile editing
crates/k8s         kubeconfig and resource scans
crates/tunnel      tunnel definitions and process management
crates/cloudflare  read-only Cloudflare API client
crates/app         UI-independent application logic
crates/gui         Slint bindings and the binary
crates/mcp         MCP server for coding agents (read-only)
ui/                Slint views
lang/              translations (English is the source text)
xtask/             app bundling
```

## Development

```bash
cargo test --workspace
```

Tests use temporary directories, fake `aws`/`kubectl` scripts and a local fake HTTP server; they never touch your real configuration.

UI strings are written in English. Wrap Slint strings in `@tr(...)` and add the Vietnamese text to `lang/vi/LC_MESSAGES/ops-gui.po`; in Rust use `tr!("English", "Tiếng Việt")`.

## Releasing

GitHub Actions only builds releases, so run the tests locally first:

```bash
cargo test --workspace
```

Then set `version` in the workspace `Cargo.toml`, move the `Unreleased` entries of [CHANGELOG.md](CHANGELOG.md) under `## [<version>] - <date>`, commit, then push the tag `v<version>`. CI builds and publishes the release with that section as its notes, and fails if it is missing; a version with a suffix (`1.2.0-rc.1`) is marked as a pre-release.

## License

[Apache License 2.0](LICENSE). See [NOTICE](NOTICE).

The user interface is built with [Slint](https://slint.dev), used under its Royalty-free license:

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev)
